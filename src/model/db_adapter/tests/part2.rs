use super::*;
use super::super::*;

#[cfg(test)]
fn pin_slice<'a>(src: &'a str, start: &str, end: &str) -> &'a str {
    src.split_once(start).unwrap_or_else(|| panic!("missing start `{start}`")).1
        .split_once(end).unwrap_or_else(|| panic!("missing end `{end}`")).0
}

/// ADR-073 D13 反查（D/3）：面板级的两类处置渲成一串 `;\n` 收尾的语句——不在册的面板清它的出边与
/// `room_panel_relate` 入边、只改号的房间改列；要反查的那一类（`recalc`）不在这里。两个渲染器一个带句尾分号
#[test]
fn panel_level_statements_clear_unregistered_panels_and_renumber_rooms_only() {
    use crate::room::resident::{PanelBounds, PanelDelta, PanelMove, RoomRenumber};
    let delta = PanelDelta {
        removed: vec![refno_from_e3d(RefNo::new(24383, 777))],
        renumbered: vec![RoomRenumber {
            room: "24383_501".into(),
            old_num: "R1".into(),
            new_num: "R1X".into(),
            panels: vec![refno_from_e3d(PANEL_R1)],
        }],
        recalc: vec![PanelMove {
            panel: refno_from_e3d(PANEL_R2),
            old: None,
            new: Some(PanelBounds([[0.0; 3], [1.0; 3]])),
        }],
        geometry_changed: 1,
    };
    let sql = render_panel_delta_statements(&delta);
    assert_eq!(
        sql,
        "DELETE pe:24383_777->room_relate;\n\
         DELETE pe:24383_777<-room_panel_relate;\n\
         UPDATE (SELECT VALUE id FROM pe:24383_500->room_relate WHERE room_num = 'R1') SET room_num = 'R1X';\n\
         UPDATE (SELECT VALUE id FROM pe:24383_500<-room_panel_relate WHERE room_num = 'R1') SET room_num = 'R1X';\n"
    );
    assert!(!sql.contains("24383_600"), "要反查的面板不在面板级语句里");
    assert!(render_panel_delta_statements(&PanelDelta::default()).is_empty());
}

/// ADR-073 D13 反查（D/3），`mem://` 真测：**定向**重算只碰命中的根。A、B 都在 R1 里落库；面板搬家后只点名 A
/// 不在册的 777 的出边与 `room_panel_relate` 入边随最后一笔一起清掉。再点名 B，B 也收敛——两次定向 == 一次整库。
#[tokio::test]
async fn a_targeted_recompute_rewrites_only_the_named_roots_and_runs_the_panel_statements_last()
{
    use crate::room::resident::PanelDelta;
    let dir = tempfile::tempdir().unwrap();
    let before_move = room_calculator_with(dir.path(), 0., None);
    let db = surreal_mem().await;
    let store = room_store(vec![
        root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)]),
        root_commit(ROOM_ROOT_B, vec![room_record(ROOM_ROOT_B, 300., 400.)]),
    ]);
    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A, ROOM_ROOT_B],
        Some(&before_move),
    )
    .await.expect("seed A and B inside R1");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string(), "pe:24383_500->pe:24383_20".to_string(),]
    );
    db.query(
        "INSERT RELATION INTO room_relate [{ id: room_relate:stale_777, in: pe:⟨24383_777⟩, out: pe:⟨24383_10⟩, room_num: 'R9', inside_count: 8, center_dist: 0.0 }];\n\
         INSERT RELATION INTO room_panel_relate [{ id: room_panel_relate:778_777, in: pe:⟨24383_778⟩, out: pe:⟨24383_777⟩, room_num: 'R9' }];",
    )
    .await.expect("seed the stale edges of an unregistered panel").check().expect("seed statements");
    assert_eq!(room_edges(&db).await.len(), 3);
    assert_eq!(count(&db, "room_panel_relate").await, 1, "逐根路径只对构件本身是面板的写 room_panel_relate；这里只有种进去的 778→777");
    let after_move = room_calculator_with(dir.path(), 2000., None);
    let delta = PanelDelta { removed: vec![refno_from_e3d(RefNo::new(24383, 777))],..PanelDelta::default() };
    let panel_statements = render_panel_delta_statements(&delta);
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after_move,
        None,
        RootScope::Targeted { roots: &[ROOM_ROOT_A], panel_statements: &panel_statements, },
    )
    .await.expect("targeted recompute of A");
    assert_eq!(report.covered_roots, vec![ROOM_ROOT_A], "{report:?}");
    assert_eq!(
        (
            report.roots,
            report.projected_roots,
            report.durable_roots,
            report.recomputed,
            report.room_edges,
            report.failed.len(),
            report.panel_statements,
            report.commits,
            report.acks_refreshed
        ),
        (1, 1, 0, 1, 0, 0, 2, 1, 1),
        "{report:?}"
    );
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_20".to_string()], "A 的旧边删了、777 的旧边随 prelude 清了、B 的边一字不动");
    assert_eq!(count(&db, "room_panel_relate").await, 0, "778→777 那条拓扑边随 prelude 清掉");
    let ack = |root: RefNo| {
        store
            .publication_ack(ProjectionScope::Current, root)
            .expect("ACK stays")
            .room_generation
    };
    assert_eq!(ack(ROOM_ROOT_A).as_deref(), Some(after_move.resident_generation()));
    assert_eq!(ack(ROOM_ROOT_B).as_deref(), Some(before_move.resident_generation()), "没点名的根 ACK 不动");
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after_move,
        None,
        RootScope::Targeted { roots: &[ROOM_ROOT_B], panel_statements: "", },
    )
    .await.expect("targeted recompute of B");
    assert_eq!(report.covered_roots, vec![ROOM_ROOT_B]);
    assert_eq!(report.panel_statements, 0);
    assert!(room_edges(&db).await.is_empty(), "两次定向 == 一次整库");
}

/// F2（2026-09-19）：要反查的面板（`PanelDelta::recalc`）**自己的** `room_panel_relate` 由面板级语句补，不靠面板
#[test]
fn recalc_panel_topology_statements_follow_the_calculators_registered_view() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator_with(dir.path(), 0., None);
    let unregistered = refno_from_e3d(RefNo::new(24383, 777));
    let sql = render_recalc_panel_topology_statements(
        &rooms,
        [refno_from_e3d(PANEL_R2), unregistered, refno_from_e3d(PANEL_R1), refno_from_e3d(PANEL_R2),],
    );
    let statements: Vec<&str> = sql.split(";\n").filter(|s| !s.is_empty()).collect();
    assert_eq!(statements.len(), 6, "清理原成员身份、R1 和 R2 各删插一次、777 只清拓扑: {sql}");
    assert!(sql.ends_with(";\n"), "{sql}");
    let r1 = refno_from_e3d(PANEL_R1).to_pe_key();
    let r2 = refno_from_e3d(PANEL_R2).to_pe_key();
    assert_eq!(statements[0], format!("DELETE {r1}<-room_relate, {r2}<-room_relate"));
    let statements = &statements[1..];
    assert_eq!(statements[0], format!("DELETE {r1}<-room_panel_relate"), "按面板 refno 序、先删");
    assert!(
        statements[1].starts_with("INSERT RELATION INTO room_panel_relate [")
            && statements[1].contains(&format!("out: {r1}"))
            && statements[1].contains("room_num: 'R1'"),
        "{}",
        statements[1]
    );
    assert_eq!(statements[2], format!("DELETE {r2}<-room_panel_relate"));
    assert!(statements[3].contains(&format!("out: {r2}")) && statements[3].contains("room_num: 'R2'"), "{}", statements[3]);
    assert_eq!(statements[4], format!("DELETE {}<-room_panel_relate", unregistered.to_pe_key()), "不在册的只删、不插");
    assert_eq!(sql.matches("INSERT RELATION").count(), 2, "同一块只渲一次");
    assert!(render_recalc_panel_topology_statements(&rooms, []).is_empty());
}

/// F2（2026-09-19），`mem://` 真测：R2 新在册（FRMW 改名进关键字的形状——它的根不重生成、盒里的成员 A 才是命中
/// 的根）。库上先种一条指向 R2 的陈旧拓扑边（旧房间 999 → R2）与一条别的面板的现行边（501 → R1）；只点名 A、
/// 面板级语句带 R2 的拓扑边 → 999 → R2 删掉、601 → R2 写上、501 → R1 一字不动、A 的成员边照常重写；再跑一次幂等。
/// 此前定向路一条 `room_panel_relate` 都不写：整库路 / 从零初始化都会写，「两张边 == 从零初始化」在第二张表上不成立。
#[tokio::test]
async fn a_targeted_recompute_writes_the_recalc_panels_own_topology_edge() {
    use crate::room::resident::{PanelBounds, PanelDelta, PanelMove};
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator_with(dir.path(), 0., None);
    let db = surreal_mem().await;
    let store = room_store(vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 700., 800.)])]);
    let r1 = refno_from_e3d(PANEL_R1).to_pe_key();
    let r2 = refno_from_e3d(PANEL_R2).to_pe_key();
    db.query(format!(
        "INSERT RELATION INTO room_relate [{{ id: room_relate:was_member, in: {r1}, out: {r2}, room_num: 'R1', inside_count: 0, center_dist: 1.0 }}];\n\
         INSERT RELATION INTO room_panel_relate [{{ id: room_panel_relate:stale_999_600, in: pe:⟨24383_999⟩, out: {r2}, room_num: 'OLD' }}];\n\
         INSERT RELATION INTO room_panel_relate [{{ id: room_panel_relate:live_501_500, in: pe:⟨24383_501⟩, out: {r1}, room_num: 'R1' }}];"
    ))
    .await.expect("seed topology edges").check().expect("seed statements");
    assert_eq!(count(&db, "room_panel_relate").await, 2);
    let delta = PanelDelta {
        recalc: vec![PanelMove {
            panel: refno_from_e3d(PANEL_R2),
            old: None,
            new: Some(PanelBounds([[500., 0., 0.], [1500., 1000., 1000.]])),
        }],
        ..PanelDelta::default()
    };
    let mut panel_statements = render_panel_delta_statements(&delta);
    assert!(panel_statements.is_empty(), "recalc 不在两类面板级语句里");
    panel_statements.push_str(&render_recalc_panel_topology_statements(
        &rooms,
        delta.recalc.iter().map(|entry| entry.panel),
    ));
    async fn topology(db: &Surreal<Any>) -> Vec<String> {
        #[derive(serde::Deserialize)]
        struct Edge {
            i: String,
            o: String,
            room_num: String,
        }
        let mut response = db
            .query("SELECT <string>in AS i, <string>out AS o, room_num FROM room_panel_relate;")
            .await.expect("topology edges").check().expect("topology statement");
        let mut edges = response
            .take::<Vec<Edge>>(0)
            .expect("topology rows")
            .into_iter()
            .map(|edge| format!("{}->{} {}", edge.i, edge.o, edge.room_num))
            .collect::<Vec<_>>();
        edges.sort();
        edges
    }
    for pass in 1..=2 {
        let report = recompute_dbnum_room_edges(
            PersistTarget::new(&db, PersistMedium::Mem),
            &store,
            BATCH_DBNUM,
            &rooms,
            None,
            RootScope::Targeted { roots: &[ROOM_ROOT_A], panel_statements: &panel_statements, },
        )
        .await.expect("targeted recompute of A");
        assert_eq!((report.recomputed, report.panel_statements, report.commits), (1, 3, 1), "第 {pass} 遍: {report:?}");
        assert_eq!(
            room_edges(&db).await,
            vec!["pe:24383_500->pe:24383_10".to_string(), "pe:24383_600->pe:24383_10".to_string(),],
            "第 {pass} 遍：A 在 R1 / R2 重叠段，R2 恢复面板身份后不能仍是 R1 的成员"
        );
        assert_eq!(
            topology(&db).await,
            vec!["pe:24383_501->pe:24383_500 R1".to_string(), "pe:24383_601->pe:24383_600 R2".to_string(),],
            "第 {pass} 遍：999 → R2 删掉、601 → R2 写上、501 → R1 不动"
        );
    }
}

#[tokio::test]
async fn a_panel_role_change_preserves_protected_and_unrelated_memberships() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator_with(dir.path(), 0., Some(BARE_PANEL_R3));
    let db = surreal_mem().await;
    db.query(
        "INSERT RELATION INTO room_relate [
            { id: room_relate:stale, in: pe:⟨24383_500⟩, out: pe:⟨24383_600⟩ },
            { id: room_relate:protected, in: pe:⟨24383_700⟩, out: pe:⟨24383_600⟩ },
            { id: room_relate:ordinary, in: pe:⟨24383_500⟩, out: pe:⟨24383_777⟩ }
         ];"
    ).await.unwrap().check().unwrap();
    let statements = render_recalc_panel_topology_statements(
        &rooms,
        [refno_from_e3d(PANEL_R2), refno_from_e3d(RefNo::new(24383, 777))],
    );
    for _ in 0..2 {
        db.query(&statements).await.unwrap().check().unwrap();
        assert_eq!(room_edges(&db).await, [
            "pe:24383_500->pe:24383_777",
            "pe:24383_700->pe:24383_600",
        ]);
    }
}

/// L1-P（2026-09-19），`mem://` 端到端：面板保护期不带盒、旧盒 `None`——「离开的成员」从库上按面板取。R1 收着 A1（边在库上）；
/// R1 恢复几何时挪到 x 2000–3000（`PanelMove { old: None, new: 新盒 }`，与「`.mesh` 读不出 → 重启 → 恢复并挪位」同形）：
/// 新盒里没人（树的答案空），成员那一路从 `pe:R1->room_relate` 取到 A1 → 只重算 A1 → 陈旧边删掉，与整库同一终态。
#[tokio::test]
async fn a_panel_that_regains_geometry_elsewhere_drops_its_stale_members_through_the_durable_edges()
 {
    use crate::room::reverse::{self, ReverseLookup};
    use crate::room::resident::{PanelBounds, PanelDelta, PanelMove};
    use std::collections::BTreeSet;
    let dir = tempfile::tempdir().unwrap();
    let before = room_calculator_with(dir.path(), 0., None);
    let db = surreal_mem().await;
    let store = room_store(vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)])]);
    persist_roots_batched(PersistTarget::new(&db, PersistMedium::Mem), &store, BATCH_DBNUM, &[ROOM_ROOT_A], Some(&before))
    .await.expect("seed A1 inside R1");
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()]);

    // R1 恢复几何、挪到 x 2000–3000：旧盒 None（保护期不带盒 / 重启后无从知道）。
    let after = room_calculator_with(dir.path(), 2000., None);
    let delta = PanelDelta {
        recalc: vec![PanelMove {
            panel: refno_from_e3d(PANEL_R1),
            old: None,
            new: Some(PanelBounds([[2000., 0., 0.], [3000., 1000., 1000.]])),
        }],
        geometry_changed: 1,
        ..PanelDelta::default()
    };
    assert_eq!(delta.query_boxes().len(), 1, "只有新盒");
    assert_eq!(delta.leaving_panels(), vec![refno_from_e3d(PANEL_R1)]);
    let ReverseLookup::Resolved(boxes_only) = reverse::resolve(
        &db,
        &store,
        BATCH_DBNUM,
        &delta.query_boxes(),
        BTreeSet::new(),
        BTreeSet::new(),
        &[ROOM_ROOT_A],
    )
    .await
    .expect("reverse lookup") else {
        panic!("树就绪与否不在这一半判")
    };
    assert!(boxes_only.roots.is_empty(), "{boxes_only:?}");
    let members = reverse::durable_panel_members(&db, &delta.leaving_panels()).await.expect("members of R1");
    assert_eq!(members, BTreeSet::from([packed_refno(ROOM_ROOT_A)]));
    let ReverseLookup::Resolved(affected) = reverse::resolve(
        &db,
        &store,
        BATCH_DBNUM,
        &delta.query_boxes(),
        BTreeSet::new(),
        members,
        &[ROOM_ROOT_A],
    )
    .await
    .expect("reverse lookup") else {
        panic!("树就绪与否不在这一半判")
    };
    assert_eq!(affected.roots, vec![ROOM_ROOT_A]);
    assert_eq!((affected.tree_hits, affected.member_hits), (0, 1), "新盒里没人，A1 只靠成员那一路进来");
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after,
        None,
        RootScope::Targeted { roots: &affected.roots, panel_statements: "", },
    )
    .await.expect("targeted recompute on the regained panel");
    assert_eq!(report.covered_roots, vec![ROOM_ROOT_A]);
    assert!(room_edges(&db).await.is_empty(), "A1 不在 R1 的新位置里：陈旧边删掉，不靠旧盒");
    recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after,
        Some(&[ROOM_ROOT_A]),
        RootScope::All,
    )
    .await.expect("whole-library recompute");
    assert!(room_edges(&db).await.is_empty(), "定向 == 整库");
}

/// ADR-073 D13 U3 b 档，`mem://` 两库端到端：面板 R1 在 A 库（7999）的任务里搬家。A 的反查（树的答案模拟：旧盒里
#[tokio::test]
async fn a_panel_move_parks_the_other_librarys_hits_and_its_next_task_recomputes_only_those_roots()
 {
    use crate::room::recompute::{RoomRecomputeScope, scope_for_task};
    use crate::room::reverse::{ self, ReverseLookup, RoomRoots, fold_parked, park_foreign_hits, };
    use crate::room::resident::{PanelBounds, PanelDelta, PanelMove};
    use std::collections::{BTreeMap, BTreeSet};
    const LIB_B: u32 = RefNo::new(24382, 1).dbno();
    let b1 = RefNo::new(24382, 10);
    let b2 = RefNo::new(24382, 20);
    let record_in_b = |root: RefNo, min: f32, max: f32| ProjectedGeometry {
        dbnum: LIB_B,
        ancestors: vec![packed_refno(root), packed_refno(RefNo::new(24382, 1))],
        ..room_record(root, min, max)
    };
    let dir = tempfile::tempdir().unwrap();
    let before_move = room_calculator_with(dir.path(), 0., None);
    let db = surreal_mem().await;
    let store = room_store(vec![
        root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)]),
        root_commit(b1, vec![record_in_b(b1, 300., 400.)]),
        root_commit(b2, vec![record_in_b(b2, 1200., 1300.)]),
    ]);
    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&before_move),
    )
    .await.expect("seed A1 inside R1");
    persist_roots_batched(PersistTarget::new(&db, PersistMedium::Mem), &store, LIB_B, &[b1, b2], Some(&before_move))
    .await.expect("seed B1 inside R1, B2 inside R2");
    assert_eq!(
        room_edges(&db).await,
        vec![
            "pe:24383_500->pe:24382_10".to_string(),
            "pe:24383_500->pe:24383_10".to_string(),
            "pe:24383_600->pe:24382_20".to_string(),
        ]
    );
    let ack = |root: RefNo| {
        store
            .publication_ack(ProjectionScope::Current, root)
            .expect("ACK stays")
            .room_generation
    };

    // R1 搬到 x 2000–3000：常驻 g1 → g2。
    let after_move = room_calculator_with(dir.path(), 2000., None);
    let g1 = before_move.resident_generation().to_string();
    let g2 = after_move.resident_generation().to_string();
    assert_ne!(g1, g2);
    let delta = PanelDelta {
        recalc: vec![PanelMove {
            panel: refno_from_e3d(PANEL_R1),
            old: Some(PanelBounds([[0., 0., 0.], [1000., 1000., 1000.]])),
            new: Some(PanelBounds([[2000., 0., 0.], [3000., 1000., 1000.]])),
        }],
        geometry_changed: 1,
        ..PanelDelta::default()
    };
    let tree_hits = BTreeSet::from([packed_refno(ROOM_ROOT_A), packed_refno(b1)]);
    let members = reverse::durable_panel_members(&db, &delta.leaving_panels()).await.expect("members of R1");
    assert_eq!(members, tree_hits, "库上 R1 名下的成员 == 旧盒里的人");
    let ReverseLookup::Resolved(affected) = reverse::resolve(
        &db,
        &store,
        BATCH_DBNUM,
        &delta.query_boxes(),
        tree_hits,
        members,
        &[ROOM_ROOT_A],
    )
    .await
    .expect("reverse lookup") else {
        panic!("树就绪与否不在这一半判")
    };
    assert_eq!(affected.roots, vec![ROOM_ROOT_A]);
    assert_eq!(affected.member_hits, 2);
    assert_eq!(
        affected.foreign,
        BTreeMap::from([(
            LIB_B,
            BTreeMap::from([(packed_refno(b1), vec![packed_refno(b1), packed_refno(RefNo::new(24382, 1))])])
        )]),
        "B1 是 B 库的：存元素带祖先链、不折根"
    );
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after_move,
        None,
        RootScope::Targeted { roots: &affected.roots, panel_statements: "", },
    )
    .await.expect("A's targeted recompute");
    assert_eq!(report.covered_roots, vec![ROOM_ROOT_A]);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24382_10".to_string(), "pe:24383_600->pe:24382_20".to_string(),],
        "A1 的边删了；B1 的边此刻陈旧却还在——A 的任务只碰 A 的根"
    );
    // 结论 Targeted → 停放给 B（执行体在 `run_targeted_room_recompute` 的那一臂里做）。
    let lines = park_foreign_hits(BATCH_DBNUM, &g1, &g2, &affected.foreign);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains(&format!("dbnum={LIB_B} 停放 1 个元素")), "{lines:?}");
    let parked = reverse::pending(LIB_B);
    assert_eq!(parked.len(), 1);
    assert_eq!(
        (parked[0].from_generation.as_str(), parked[0].to_generation.as_str(), parked[0].parked_by),
        (g1.as_str(), g2.as_str(), BATCH_DBNUM)
    );
    assert_eq!(
        scope_for_task(Some(&g1), Some(&g2), &[], &parked, &[]),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: parked.clone(),
            stale_roots: Vec::new(),
            generation: g2.clone(),
        }
    );
    let (roots, unresolved) = fold_parked(&parked, &[b1, b2]);
    assert_eq!((roots.as_slice(), unresolved.as_slice()), ([b1].as_slice(), [].as_slice()));
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        LIB_B,
        &after_move,
        None,
        RootScope::Targeted { roots: &roots, panel_statements: "", },
    )
    .await.expect("B's targeted recompute from the parked chain");
    assert_eq!(report.covered_roots, vec![b1]);
    assert_eq!(room_edges(&db).await, vec!["pe:24383_600->pe:24382_20".to_string()], "B1 的陈旧边删了；B2 一字不动");
    assert_eq!(ack(b1).as_deref(), Some(g2.as_str()));
    assert_eq!(ack(b2).as_deref(), Some(g1.as_str()), "没点名的根 ACK 不动");
    // 成功 → 只清消费过的那一段（执行体在 `run_room_recompute` 按结论做；快照 = 接进准入链的 `parked`，L3）。
    assert_eq!(reverse::clear_consumed(LIB_B, &parked), (1, 0));
    assert!(reverse::pending(LIB_B).is_empty());
    recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        LIB_B,
        &after_move,
        Some(&[b1, b2]),
        RootScope::All,
    )
    .await.expect("whole-library recompute of B");
    assert_eq!(room_edges(&db).await, vec!["pe:24383_600->pe:24382_20".to_string()], "定向（停放链）== 整库");
    assert_eq!(scope_for_task(Some(&g1), Some(&g2), &[], &[], &[]), RoomRecomputeScope::WholeLibrary);
    reverse::park(
        LIB_B,
        RoomRoots {
            from_generation: "g0".into(),
            to_generation: g1.clone(),
            elements: BTreeMap::from([(packed_refno(b2), vec![packed_refno(b2)])]),
            parked_by: BATCH_DBNUM,
            parked_at: std::time::Instant::now(),
        },
    );
    assert_eq!(
        scope_for_task(Some(&g1), Some(&g2), &[], &reverse::pending(LIB_B), &[]),
        RoomRecomputeScope::WholeLibrary
    );
    reverse::clear(LIB_B);
}

/// H1 / M1（2026-09-19，ADR-073 D13 追记）`mem://` 端到端：定向路的计算器是**本任务开工冻的那台**，scope、边、盖的代号
/// 夹具：A1 在 R1@0 里、A2 在 R1@2000 里、A3 在 R1@4000 里；g1 / g2 / g3 = R1 在三处的三代。库上 g1（三根都按 g1 算过）。
/// 任务 T1：对齐 g1 → g2（P = R1 0–1000 → 2000–3000，记进账本）、冻 g2；中途 ensure 把常驻换到 g3
/// （Q = R1 2000–3000 → 4000–5000，也记进账本）。
#[tokio::test]
async fn a_mid_task_generation_swap_keeps_the_targeted_recompute_on_the_task_calculator() {
    use crate::room::recompute::{ PanelSwap, RoomRecomputeScope, library_alignment_owed, scope_for_task, };
    use crate::room::reverse::{self, ReverseLookup};
    use crate::room::resident::{PanelBounds, PanelDelta, PanelMove};
    use std::collections::BTreeSet;
    let a1 = ROOM_ROOT_A;
    let a2 = RefNo::new(24383, 30);
    let a3 = RefNo::new(24383, 40);
    let library_roots = [a1, a2, a3];
    let dir = tempfile::tempdir().unwrap();
    let calc_g1 = room_calculator_with(dir.path(), 0., None);
    let calc_g2 = room_calculator_with(dir.path(), 2000., None);
    let calc_g3 = room_calculator_with(dir.path(), 4000., None);
    let g1 = calc_g1.resident_generation().to_string();
    let g2 = calc_g2.resident_generation().to_string();
    let g3 = calc_g3.resident_generation().to_string();
    assert!(g1 != g2 && g2 != g3 && g1 != g3, "三代代号两两不同");
    let db = surreal_mem().await;
    let store = room_store(vec![
        root_commit(a1, vec![room_record(a1, 100., 200.)]),
        root_commit(a2, vec![room_record(a2, 2100., 2200.)]),
        root_commit(a3, vec![room_record(a3, 4100., 4200.)]),
    ]);
    persist_roots_batched(PersistTarget::new(&db, PersistMedium::Mem), &store, BATCH_DBNUM, &library_roots, Some(&calc_g1))
    .await.expect("seed the library at g1");
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()], "库上 g1：只有 A1 在 R1@0 里");
    let ack = |root: RefNo| {
        store
            .publication_ack(ProjectionScope::Current, root)
            .expect("ACK stays")
            .room_generation
    };

    // T1 开工前对齐：g1 → g2，面板 P 动了——这一段进账本（`ResidentRooms::install` 记的，这里直接造）。
    let p = PanelDelta {
        recalc: vec![PanelMove {
            panel: refno_from_e3d(PANEL_R1),
            old: Some(PanelBounds([[0., 0., 0.], [1000., 1000., 1000.]])),
            new: Some(PanelBounds([[2000., 0., 0.], [3000., 1000., 1000.]])),
        }],
        geometry_changed: 1,
        ..PanelDelta::default()
    };
    let own = PanelSwap { from_generation: g1.clone(), to_generation: g2.clone(), panels: p.clone(), };
    let scope = scope_for_task(Some(&g1), Some(&g2), &[own.clone()], &[], &[]);
    assert_eq!(
        scope,
        RoomRecomputeScope::Targeted {
            swaps: vec![own.clone()],
            parked: Vec::new(),
            stale_roots: Vec::new(),
            generation: g2.clone(),
        }
    );
    assert_eq!(scope.targeted_generation(), Some(g2.as_str()));
    assert_eq!(
        scope_for_task(Some(&g1), Some(&g3), &[own.clone()], &[], &[]),
        RoomRecomputeScope::WholeLibrary,
        "账本只有 g1 → g2 却冻了 g3：接不到冻的那一代"
    );
    // 收尾那一步的同一道门（`run_targeted_room_recompute` 入口）：终点 g2 ≠ 中途换上的 g3，定不了。
    assert_ne!(scope.targeted_generation(), Some(calc_g3.resident_generation()), "此刻常驻（g3）不是准入链的终点，收尾不许拿它算");
    let q = PanelDelta {
        recalc: vec![PanelMove {
            panel: refno_from_e3d(PANEL_R1),
            old: Some(PanelBounds([[2000., 0., 0.], [3000., 1000., 1000.]])),
            new: Some(PanelBounds([[4000., 0., 0.], [5000., 1000., 1000.]])),
        }],
        geometry_changed: 1,
        ..PanelDelta::default()
    };
    let ensure = PanelSwap { from_generation: g2.clone(), to_generation: g3.clone(), panels: q.clone(), };
    let ledger = [own.clone(), ensure.clone()];
    assert_eq!(
        scope_for_task(Some(&g1), Some(&g3), &ledger, &[], &[]),
        RoomRecomputeScope::Targeted {
            swaps: vec![own.clone(), ensure.clone()],
            parked: Vec::new(),
            stale_roots: Vec::new(),
            generation: g3.clone(),
        },
        "账本里两段接起来：库上 g1 → 冻的 g3，两段都反查、按 g3 算"
    );
    let tree_hits = BTreeSet::from([packed_refno(a1), packed_refno(a2)]);
    let members = reverse::durable_panel_members(&db, &p.leaving_panels()).await.expect("members of R1");
    assert_eq!(members, BTreeSet::from([packed_refno(a1)]));
    let ReverseLookup::Resolved(affected) = reverse::resolve(
        &db,
        &store,
        BATCH_DBNUM,
        &p.query_boxes(),
        tree_hits,
        members,
        &library_roots,
    )
    .await
    .expect("reverse lookup") else {
        panic!("树就绪与否不在这一半判")
    };
    assert_eq!(affected.roots, vec![a1, a2]);
    assert!(affected.unresolved.is_empty());
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &calc_g2,
        None,
        RootScope::Targeted { roots: &affected.roots, panel_statements: "", },
    )
    .await.expect("T1's targeted recompute on the task calculator");
    assert_eq!(report.covered_roots, vec![a1, a2]);
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_30".to_string()], "按 g2：A1 离开 R1、A2 进来；A3 没点名，一字不动");
    assert_eq!(ack(a1).as_deref(), Some(g2.as_str()));
    assert_eq!(ack(a2).as_deref(), Some(g2.as_str()));
    assert_eq!(ack(a3).as_deref(), Some(g1.as_str()), "没点名的根 ACK 不动");
    let stamped = calc_g2.resident_generation();
    assert_eq!(stamped, g2);
    assert!(library_alignment_owed(Some(stamped), Some(&g3)).is_some(), "盖的是边真正用的那一代，③ 才看得见 g2 → g3 还欠着");
    assert!(library_alignment_owed(Some(&g3), Some(&g3)).is_none(), "反例：按此刻常驻盖 g3，③ 就哑了——A3 的边永远补不上（这正是 H1）");
    assert_eq!(scope_for_task(Some(&g2), Some(&g3), &[], &[], &[]), RoomRecomputeScope::WholeLibrary, "账本空：整库兜底");
    let scope = scope_for_task(Some(&g2), Some(&g3), &ledger, &[], &[]);
    assert_eq!(
        scope,
        RoomRecomputeScope::Targeted {
            swaps: vec![ensure.clone()],
            parked: Vec::new(),
            stale_roots: Vec::new(),
            generation: g3.clone(),
        },
        "T2 自己没重建（Unchanged），沿 ensure 记的那一段定向"
    );
    let tree_hits = BTreeSet::from([packed_refno(a2), packed_refno(a3)]);
    let members = reverse::durable_panel_members(&db, &q.leaving_panels()).await.expect("members of R1");
    assert_eq!(members, BTreeSet::from([packed_refno(a2)]));
    let ReverseLookup::Resolved(affected) = reverse::resolve(
        &db,
        &store,
        BATCH_DBNUM,
        &q.query_boxes(),
        tree_hits,
        members,
        &library_roots,
    )
    .await
    .expect("reverse lookup") else {
        panic!("树就绪与否不在这一半判")
    };
    assert_eq!(affected.roots, vec![a2, a3]);
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &calc_g3,
        None,
        RootScope::Targeted { roots: &affected.roots, panel_statements: "", },
    )
    .await.expect("T2's targeted recompute along the ledger segment");
    assert_eq!(report.covered_roots, vec![a2, a3]);
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_40".to_string()], "g2 → g3 那一段补上：A2 离开、A3 进来；A1 没点名、一字不动");
    assert_eq!(ack(a1).as_deref(), Some(g2.as_str()), "没点名的根 ACK 不动");
    assert_eq!(ack(a3).as_deref(), Some(g3.as_str()));
    assert!(library_alignment_owed(Some(&g3), Some(&g3)).is_none(), "定向算齐、盖 g3，③ 安静");
    recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &calc_g3,
        Some(&library_roots),
        RootScope::All,
    )
    .await.expect("whole-library recompute on g3");
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_40".to_string()], "两段定向（T1 按 g2、T2 沿账本按 g3）== 整库按 g3");
}

/// ADR-073 D13 追记 F3（2026-09-19），`mem://` 端到端：常驻代号是输入摘要、不单调。库上 g1（R1 @0–1000，A1 在里面）
/// → 中间一代 g2（R1 挪到 2000–3000；当作「进保护集」那种空段——不进账本）期间 `/model/ensure` 按 g2 生成了 A2
/// （2100–2200，按 g2 在 R1 里、写了边）与空根 A3 → 常驻回到 g1：库上 g1 == 常驻 g1，③ 不欠、账本没段，此前
/// `TaskRoomAdmission::into_request` 回 `None`，A2 的边却是 g2 算的（按 g1 它不在任何面板里），读侧第二层还替它说「就绪」。
/// （`align_room_acks_along_chain`）：链上任一代的对齐到链尾，链外的（正是这种证据）与没算房间的不动。
#[tokio::test]
async fn a_root_generated_in_a_transient_generation_is_repaired_when_the_resident_returns() {
    use crate::room::recompute::{
        AckedRoot, DurableAlignment, RoomRecomputeScope, acked_roots, TaskRoomAdmission,
        scope_for_task,
    };
    use crate::room::resident::RoomReferenceRefresh;
    use std::collections::BTreeSet;
    let a1 = ROOM_ROOT_A;
    let a2 = RefNo::new(24383, 30);
    let a3 = RefNo::new(24383, 40);
    let dir = tempfile::tempdir().unwrap();
    let calc_g1 = room_calculator_with(dir.path(), 0., None);
    let calc_g2 = room_calculator_with(dir.path(), 2000., None);
    let g1 = calc_g1.resident_generation().to_string();
    let g2 = calc_g2.resident_generation().to_string();
    assert_ne!(g1, g2);
    let db = surreal_mem().await;
    let store = room_store(vec![
        root_commit(a1, vec![room_record(a1, 100., 200.)]),
        root_commit(a2, vec![room_record(a2, 2100., 2200.)]),
        root_commit(a3, Vec::new()),
    ]);
    persist_roots_batched(PersistTarget::new(&db, PersistMedium::Mem), &store, BATCH_DBNUM, &[a1], Some(&calc_g1))
    .await.expect("seed A1 at g1");
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()]);
    let aligned = DurableAlignment {
        library: Some(g1.clone()),
        resident: g1.clone(),
        stray: Vec::new(),
        stray_written_here: Vec::new(),
    };
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
    assert_eq!(
        acked_roots(&store, BATCH_DBNUM),
        vec![AckedRoot { root: a1, room_generation: Some(g1.clone()), }]
    );
    assert!(
        TaskRoomAdmission::for_alignment(&aligned)
            .with_acks(acked_roots(&store, BATCH_DBNUM))
            .into_request(&[], Some(&unchanged)).is_none(),
        "库上 g1 == 常驻 g1、ACK 都是 g1：不欠"
    );
    persist_roots_batched(PersistTarget::new(&db, PersistMedium::Mem), &store, BATCH_DBNUM, &[a2, a3], Some(&calc_g2))
    .await.expect("ensure publishes at g2");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string(), "pe:24383_500->pe:24383_30".to_string(),],
        "A2 的边是 g2 算的——按 g1 它不在任何面板里"
    );
    let ack = |root: RefNo| {
        store
            .publication_ack(ProjectionScope::Current, root)
            .expect("ACK stays")
            .room_generation
    };
    assert_eq!(ack(a2).as_deref(), Some(g2.as_str()));
    assert_eq!(ack(a3).as_deref(), Some(g2.as_str()), "空根也有 ACK");
    let acked = acked_roots(&store, BATCH_DBNUM);
    assert_eq!(
        acked
            .iter()
            .map(|entry| (entry.root, entry.room_generation.clone()))
            .collect::<Vec<_>>(),
        vec![(a1, Some(g1.clone())), (a2, Some(g2.clone())), (a3, Some(g2.clone())),]
    );
    let scope = scope_for_task(Some(&g1), Some(&g1), &[], &[], &acked);
    assert_eq!(
        scope,
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: Vec::new(),
            stale_roots: vec![a2, a3],
            generation: g1.clone(),
        },
        "空段定向：只点名 ACK 不是 g1 的两根"
    );
    let request = TaskRoomAdmission::for_alignment(&aligned)
        .with_acks(acked.clone())
        .into_request(&[], Some(&unchanged)).expect("F3 alone triggers");
    assert_eq!(request.scope, scope);
    assert!(request.reason.contains("投影里 2 根的 ACK 房间代号不在准入链上"), "{}", request.reason);
    let RoomRecomputeScope::Targeted { stale_roots, .. } = &scope else {
        unreachable!()
    };
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &calc_g1,
        None,
        RootScope::Targeted { roots: stale_roots, panel_statements: "", },
    )
    .await.expect("empty-segment targeted recompute on g1");
    assert_eq!(report.covered_roots, vec![a2, a3]);
    assert_eq!(
        (report.recomputed, report.room_edges, report.acks_refreshed, report.failed.len()),
        (1, 0, 2, 0),
        "{report:?}"
    );
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()], "A2 按 g1 不在 R1 里：陈旧边删掉；A1 没点名，不动");
    assert_eq!(ack(a1).as_deref(), Some(g1.as_str()));
    assert_eq!(ack(a2).as_deref(), Some(g1.as_str()));
    assert_eq!(ack(a3).as_deref(), Some(g1.as_str()), "空根的 ACK 也对齐——否则每个任务都再点名一次、读侧一票否决它");
    assert!(
        TaskRoomAdmission::for_alignment(&aligned)
            .with_acks(acked_roots(&store, BATCH_DBNUM))
            .into_request(&[], Some(&unchanged)).is_none(),
        "算齐之后不欠"
    );
    recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &calc_g1,
        Some(&[a1, a2, a3]),
        RootScope::All,
    )
    .await.expect("whole library on g1");
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()], "空段定向 == 整库按 g1");
    let set_ack = |root: RefNo, membership: bool, generation: Option<&str>| {
        let mut ack = store.publication_ack(ProjectionScope::Current, root).expect("ACK");
        ack.room_membership = membership;
        ack.room_generation = generation.map(str::to_owned);
        assert!(store.record_publication_ack(ProjectionScope::Current, root, ack));
    };
    set_ack(a2, true, Some("gx"));
    set_ack(a3, false, None);
    let on_chain = BTreeSet::from([g1.clone(), g2.clone()]);
    assert_eq!(align_room_acks_along_chain(&store, BATCH_DBNUM, &on_chain, &g2), 1);
    assert_eq!(ack(a1).as_deref(), Some(g2.as_str()), "链上的 g1 对齐到链尾 g2");
    assert_eq!(ack(a2).as_deref(), Some("gx"), "链外的代号不动——那是下一个任务要点名的证据");
    assert_eq!(ack(a3), None, "没算房间的不动");
    assert_eq!(align_room_acks_along_chain(&store, BATCH_DBNUM, &on_chain, &g2), 0, "再来一遍没有可对齐的");
    assert_eq!(
        scope_for_task(Some(&g2), Some(&g2), &[], &[], &acked_roots(&store, BATCH_DBNUM)),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: Vec::new(),
            stale_roots: vec![a2, a3],
            generation: g2.clone(),
        }
    );
}

/// ADR-073 D13 追记 F3 落库（2026-09-19），`mem://` 端到端：F3 的证据（ACK 代号）是进程内的，重启即丢——库上 g1、
/// 现在：刷盘一组按 g2 写边、而库上盖章的是 g1 → 随那一组同一笔事务在水位行记 `model_room_stray_generations += [g2]`
#[tokio::test]
async fn a_stray_generation_survives_a_restart_on_the_watermark_row_and_rearms_the_recompute() {
    use crate::room::recompute::{DurableAlignment, RoomRecomputeScope, acked_roots, TaskRoomAdmission};
    use crate::room::resident::RoomReferenceRefresh;
    let a1 = ROOM_ROOT_A;
    let a2 = RefNo::new(24383, 30);
    let dir = tempfile::tempdir().unwrap();
    let calc_g1 = room_calculator_with(dir.path(), 0., None);
    let calc_g2 = room_calculator_with(dir.path(), 2000., None);
    let g1 = calc_g1.resident_generation().to_string();
    let g2 = calc_g2.resident_generation().to_string();
    let db = surreal_mem().await;
    async fn row(db: &Surreal<Any>) -> Option<(Option<String>, Vec<String>)> {
        room_alignment_row_on(db, BATCH_DBNUM)
            .await
            .expect("watermark row")
    }
    assert_eq!(row(&db).await, None);
    assert!(stray_room_generation_statement(&db, BATCH_DBNUM, &g2).await.is_empty());
    db.query(format!("UPSERT dbnum_watermark:{BATCH_DBNUM} SET dbnum={BATCH_DBNUM}, applied_sesno=1, model_sesno=1;"))
    .await.expect("seed watermark").check().expect("seed watermark statement");
    assert!(stray_room_generation_statement(&db, BATCH_DBNUM, &g2).await.is_empty(), "库上从没盖过：③ 欠着，整库一次就盖上，不必记");
    db.query(format!("UPDATE dbnum_watermark:{BATCH_DBNUM} SET model_room_generation = '{g1}';"))
    .await.expect("stamp g1").check().expect("stamp statement");
    assert!(stray_room_generation_statement(&db, BATCH_DBNUM, &g1).await.is_empty(), "与盖章同代（稳态）：一个字都不写");
    let statement = stray_room_generation_statement(&db, BATCH_DBNUM, &g2).await;
    assert!(
        statement.starts_with(&format!(
            "UPDATE dbnum_watermark:{BATCH_DBNUM} SET model_room_stray_generations = array::union("
        )) && statement.contains(&g2),
        "{statement}"
    );
    let store = room_store(vec![
        root_commit(a1, vec![room_record(a1, 100., 200.)]),
        root_commit(a2, vec![room_record(a2, 2100., 2200.)]),
    ]);
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[a1],
        Some(&calc_g1),
    )
    .await.expect("A1 at g1");
    assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    assert_eq!(row(&db).await, Some((Some(g1.clone()), Vec::new())));
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[a2],
        Some(&calc_g2),
    )
    .await.expect("A2 at g2");
    assert!(batched.failed.is_empty(), "那一句随本组同一笔事务，语句不合法整组就判失败——这里要它一字不错: {:?}", batched.failed);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string(), "pe:24383_500->pe:24383_30".to_string(),],
        "A2 的边是 g2 算的"
    );
    assert_eq!(row(&db).await, Some((Some(g1.clone()), vec![g2.clone()])));
    assert!(stray_room_generation_statement(&db, BATCH_DBNUM, &g2).await.is_empty(), "已含这一代：不再写");
    let fresh = ModelMemoryStore::default();
    assert!(acked_roots(&fresh, BATCH_DBNUM).is_empty());
    let (library, stray) = row(&db).await.expect("watermark row");
    let alignment = DurableAlignment {
        library,
        resident: g1.clone(),
        stray,
        stray_written_here: fresh.stray_generations_written(BATCH_DBNUM),
    };
    assert!(
        alignment
            .owed()
            .is_some_and(|reason| reason.contains("F3 落库")),
        "{alignment:?}"
    );
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
    let request = TaskRoomAdmission::for_alignment(&alignment)
        .with_acks(acked_roots(&fresh, BATCH_DBNUM))
        .into_request(&[], Some(&unchanged))
        .expect("the watermark cell rearms the recompute after a restart");
    assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary, "进程内没有 ACK 可点名：整库（多算不漏算）");
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &fresh,
        BATCH_DBNUM,
        &calc_g1,
        Some(&[a1, a2]),
        RootScope::All,
    )
    .await.expect("whole library on g1 after the restart");
    assert_eq!((report.projected_roots, report.durable_roots), (0, 2));
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()], "重启后那几根照样被补上");
    let source = include_str!("../../db_adapter.rs");
    let group = pin_slice(&source, "async fn persist_group(", "\n}\n");
    assert!(
        group.contains("let epilogue = if pieces.is_empty() { \"\" } else { epilogue };")
            && group.contains("pack_publication_transactions(&prelude, &pieces, epilogue, touches_geometry)"),
        "F3 落库那一句作 epilogue 随本组最后一笔提交；没有几何的组不带: {group}"
    );
    let batched = pin_slice(&source, "async fn persist_roots_batched_unacked_impl(", "\n}\n");
    let statement_at = batched
        .find("stray_room_generation_statement(db, dbnum, rooms.resident_generation())").expect("那一句在分组之前算一次");
    let first_group = batched.find("persist_group(db, &live, &stray_epilogue)").expect("合块那一路带着它");
    assert!(statement_at < first_group, "{batched}");
    assert_eq!(
        batched.matches("note_stray_generation_written(db, store, dbnum, rooms, &stray_epilogue)").count(),
        2,
        "合块 + 二分重试两处提交成功之后作废镜像、在投影上记下本进程写过这一代: {batched}"
    );
    assert!(
        source
            .split_once("async fn persist_shares_concurrently(")
            .expect("fan-out")
            .1
            .split_once("\n}\n")
            .expect("fan-out end").0.contains("note_stray_generation_written(db, store, dbnum, rooms, stray_epilogue)"),
        "多写者那一路同样"
    );
}

/// F3 落库收口（2026-09-19 晚，ADR-073 D13 收口总表第 11 行）的 `mem://` 复现：库上 g1；重启前那一世按 g2 刷了 A2（格里 `[g2]`）；
#[tokio::test]
async fn a_stray_generation_written_before_the_restart_forces_the_whole_library_even_when_another_generation_is_witnessed()
 {
    use crate::room::recompute::{
        DurableAlignment, RoomRecomputeScope, acked_roots, TaskRoomAdmission, scope_for_task,
    };
    use crate::room::resident::RoomReferenceRefresh;
    let a1 = ROOM_ROOT_A;
    let a2 = RefNo::new(24383, 30);
    let a3 = RefNo::new(24383, 40);
    let dir = tempfile::tempdir().unwrap();
    let calc_g1 = room_calculator_with(dir.path(), 0., None);
    let calc_g2 = room_calculator_with(dir.path(), 2000., None);
    let calc_g3 = room_calculator_with(dir.path(), 4000., None);
    let g1 = calc_g1.resident_generation().to_string();
    let g2 = calc_g2.resident_generation().to_string();
    let g3 = calc_g3.resident_generation().to_string();
    assert!(g1 != g2 && g2 != g3 && g1 != g3);
    let db = surreal_mem().await;
    db.query(format!(
        "UPSERT dbnum_watermark:{BATCH_DBNUM} SET dbnum={BATCH_DBNUM}, applied_sesno=1, model_sesno=1, model_room_generation='{g1}';"
    ))
    .await.expect("seed watermark").check().expect("seed watermark statement");
    let before = room_store(vec![
        root_commit(a1, vec![room_record(a1, 100., 200.)]),
        root_commit(a2, vec![room_record(a2, 2100., 2200.)]),
    ]);
    for (roots, calc) in [(&[a1][..], &calc_g1), (&[a2][..], &calc_g2)] {
        let batched = persist_roots_batched(
            PersistTarget::new(&db, PersistMedium::Mem),
            &before,
            BATCH_DBNUM,
            roots,
            Some(calc),
        )
        .await.expect("persist before the restart");
        assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    }
    assert_eq!(before.stray_generations_written(BATCH_DBNUM), vec![g2.clone()], "这一世写过 g2");
    assert_eq!(room_alignment_row_on(&db, BATCH_DBNUM).await.unwrap(), Some((Some(g1.clone()), vec![g2.clone()])));
    let after = room_store(vec![root_commit(a3, vec![room_record(a3, 4100., 4200.)])]);
    assert!(after.stray_generations_written(BATCH_DBNUM).is_empty());
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &after,
        BATCH_DBNUM,
        &[a3],
        Some(&calc_g3),
    )
    .await.expect("A3 at g3");
    assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    assert_eq!(after.stray_generations_written(BATCH_DBNUM), vec![g3.clone()]);
    let (library, stray) = room_alignment_row_on(&db, BATCH_DBNUM).await.unwrap().expect("watermark row");
    assert_eq!(library.as_deref(), Some(g1.as_str()));
    let mut remembered = stray.clone();
    remembered.sort();
    let mut expected = vec![g2.clone(), g3.clone()];
    expected.sort();
    assert_eq!(remembered, expected, "格里两代都在");
    assert_eq!(
        room_edges(&db).await,
        vec![
            "pe:24383_500->pe:24383_10".to_string(),
            "pe:24383_500->pe:24383_30".to_string(),
            "pe:24383_500->pe:24383_40".to_string(),
        ],
        "A2 的边是 g2 算的、A3 的边是 g3 算的"
    );
    let acked = acked_roots(&after, BATCH_DBNUM);
    assert_eq!(
        scope_for_task(Some(&g1), Some(&g1), &[], &[], &acked),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: Vec::new(),
            stale_roots: vec![a3],
            generation: g1.clone(),
        },
        "光看 ACK：空段定向只点得到 A3，A2 点不到"
    );
    let alignment = DurableAlignment {
        library,
        resident: g1.clone(),
        stray,
        stray_written_here: after.stray_generations_written(BATCH_DBNUM),
    };
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
    let request = TaskRoomAdmission::for_alignment(&alignment)
        .with_acks(acked.clone())
        .into_request(&[], Some(&unchanged)).expect("the cell owes");
    assert_eq!(request.scope, RoomRecomputeScope::WholeLibrary, "{}", request.reason);
    assert!(request.reason.contains("F3 落库") && request.reason.contains("也不是本进程这一世写的"), "{}", request.reason);
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &after,
        BATCH_DBNUM,
        &calc_g1,
        Some(&[a1, a2, a3]),
        RootScope::All,
    )
    .await.expect("whole library on g1");
    assert_eq!((report.projected_roots, report.durable_roots), (1, 2));
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()], "重启前按 g2 写的 A2 也被补上了");
    let store_source = include_str!("../../memory_store.rs");
    for function in [
        "pub(crate) fn restore_dbnum(",
        "pub(crate) fn clear_dbnum(",
        "pub fn invalidate_receipts_of_dbnum(",
    ] {
        let body = store_source
            .split_once(function)
            .unwrap_or_else(|| panic!("{function}"))
            .1
            .split_once("\n    }\n")
            .expect("function end").0;
        assert!(body.contains("stray_generations_written.remove(&dbnum)"), "{function} 作废本库 ACK 时一并忘掉这一世写过什么: {body}");
    }
    assert!(
        store_source
            .split_once("pub(crate) fn invalidate_all_receipts(")
            .expect("invalidate_all_receipts")
            .1
            .split_once("\n    }\n")
            .expect("function end").0.contains("stray_generations_written.clear()"),
        "全部作废同样"
    );
}

#[tokio::test]
async fn a_root_lands_its_room_edges_with_its_model_rows_before_the_next_root_starts() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let store = room_store(vec![
        root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)]),
        root_commit(ROOM_ROOT_B, vec![room_record(ROOM_ROOT_B, f32::NAN, 200.)]),
    ]);
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A, ROOM_ROOT_B],
        Some(&rooms),
    )
    .await.expect("persist");
    assert_eq!(batched.groups, 1, "两根同一组（≤ 512 根一组）");
    assert_eq!(batched.room_edges, 1);
    assert_eq!(
        batched
            .failed
            .iter()
            .map(|(root, _)| *root)
            .collect::<Vec<_>>(),
        vec![ROOM_ROOT_B]
    );
    assert!(batched.failed[0].1.contains("room membership"), "失败原因要说明是房间算不出来: {}", batched.failed[0].1);
    let rows = batched.rows.expect("rows");
    assert_eq!(rows.upserted, 1, "B 在写库之前就剔出去了，只渲 A 的行");
    assert_eq!(rows.commits, 1, "A 的几何、房间边与回执必须是一笔");
    assert_eq!(rows.receipts, 1);
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()], "A 在 R1 里；B 没算出来就一条边都没有");
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);
    assert_eq!(count_record(&db, "inst_relate", "24383_20").await, 0, "房间失败 = 该根失败：B 的模型行也不落");
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "ready");
    assert_eq!(publication_status_of(&store, ROOM_ROOT_B).await, "stale", "B 没盖章，窗口规划器眼里仍未发布");
}

#[tokio::test]
async fn a_failed_model_write_leaves_no_room_edge_behind() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let db = surreal_mem().await;
    seed_pe(&db).await;
    db.query(
        "DEFINE TABLE inst_relate SCHEMALESS; \
         DEFINE EVENT boom ON TABLE inst_relate WHEN $after.generic = 'BOOM' THEN { THROW 'boom' };",
    )
    .await.expect("define event").check().expect("define event statements");
    let mut doomed = room_record(ROOM_ROOT_A, 100., 200.);
    doomed.noun = "BOOM".into();
    let store = room_store(vec![
        root_commit(ROOM_ROOT_A, vec![doomed]),
        root_commit(ROOM_ROOT_B, vec![room_record(ROOM_ROOT_B, 300., 400.)]),
    ]);
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A, ROOM_ROOT_B],
        Some(&rooms),
    )
    .await.expect("persist");
    assert_eq!(
        batched
            .failed
            .iter()
            .map(|(root, _)| *root)
            .collect::<Vec<_>>(),
        vec![ROOM_ROOT_A],
        "根是赔付边界：A 失败不得连坐 B"
    );
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_20".to_string()], "A 的边随事务回滚，B 的边独立提交");
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 0);
    assert_eq!(count_record(&db, "inst_relate", "24383_20").await, 1);
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "stale");
    assert_eq!(publication_status_of(&store, ROOM_ROOT_B).await, "ready");
    let retried = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_B],
        Some(&rooms),
    )
    .await.expect("persist");
    assert!(retried.failed.is_empty(), "{:?}", retried.failed);
    assert_eq!(retried.room_edges, 1);
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_20".to_string()]);
    assert_eq!(count_record(&db, "inst_relate", "24383_20").await, 1);
    assert_eq!(publication_status_of(&store, ROOM_ROOT_B).await, "ready");
}

/// 这里故意不预建 `pe` / 属性行，等价于空 kv-mem 的读透发布目标。祖先根 A 先认领
#[tokio::test]
async fn a_failed_ancestor_cannot_steal_an_uncommitted_shared_record_from_a_nested_root() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let db = surreal_mem().await;
    let ancestor_root = RefNo::new(24383, 1);
    let nested_root = RefNo::new(24383, 30);
    db.query(
        "DEFINE TABLE inst_relate SCHEMALESS; \
         DEFINE EVENT boom ON TABLE inst_relate WHEN $after.generic = 'BOOM' THEN { THROW 'boom' };",
    )
    .await.expect("define event").check().expect("define event statements");
    let mut doomed = room_record(ROOM_ROOT_A, 100., 200.);
    doomed.noun = "BOOM".into();
    let shared = room_record(nested_root, 100., 200.);
    let store = room_store(vec![
        root_commit(ancestor_root, vec![doomed, shared.clone()]),
        ProjectionCommit { receipt: Some(test_receipt(nested_root, 1)),..ProjectionCommit::default() },
    ]);
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ancestor_root, nested_root],
        Some(&rooms),
    )
    .await.expect("persist");
    assert_eq!(
        batched
            .failed
            .iter()
            .map(|(root, _)| *root)
            .collect::<Vec<_>>(),
        vec![ancestor_root],
        "ancestor failure must not be charged to the nested root"
    );
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 0);
    assert_eq!(
        count_record(&db, "inst_relate", "24383_30").await,
        1,
        "nested root must publish the shared row after the ancestor transaction rolls back"
    );
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_30".to_string()],
        "the shared member's room edge must be published with the nested root"
    );
    assert_eq!(publication_status_of(&store, ancestor_root).await, "stale");
    assert_eq!(publication_status_of(&store, nested_root).await, "ready");
}

/// 1. A、B 都在 R1；2. A 移进 R1 ∩ R2 → A 两条边；3. A 移出所有房间 → A 只剩 DELETE、边清空；
#[tokio::test]
async fn updating_one_root_rewrites_its_own_room_edges_and_leaves_the_other_roots_alone() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let db = surreal_mem().await;
    seed_pe(&db).await;
    async fn persist(
        db: &Surreal<Any>,
        rooms: &crate::room::model::MemoryRoomCalculator,
        store: &ModelMemoryStore,
        roots: &[RefNo],
    ) -> BatchedPersist {
        let batched = persist_roots_batched(
            PersistTarget::new(db, PersistMedium::Mem),
            store,
            BATCH_DBNUM,
            roots,
            Some(rooms),
        )
        .await.expect("persist");
        assert!(batched.failed.is_empty(), "{:?}", batched.failed);
        batched
    }

    let store = room_store(vec![
        root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)]),
        root_commit(ROOM_ROOT_B, vec![room_record(ROOM_ROOT_B, 300., 400.)]),
    ]);
    let first = persist(&db, &rooms, &store, &[ROOM_ROOT_A, ROOM_ROOT_B]).await;
    assert_eq!(first.room_edges, 2);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string(), "pe:24383_500->pe:24383_20".to_string(),]
    );
    store.commit(ProjectionScope::Current, vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 600., 700.)])]);
    let moved = persist(&db, &rooms, &store, &[ROOM_ROOT_A]).await;
    assert_eq!(moved.room_edges, 2);
    assert_eq!(
        room_edges(&db).await,
        vec![
            "pe:24383_500->pe:24383_10".to_string(),
            "pe:24383_500->pe:24383_20".to_string(),
            "pe:24383_600->pe:24383_10".to_string(),
        ]
    );
    store.commit(ProjectionScope::Current, vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 5000., 5100.)])]);
    let outside = persist(&db, &rooms, &store, &[ROOM_ROOT_A]).await;
    assert_eq!(outside.room_edges, 0);
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_20".to_string()]);
    store.commit(ProjectionScope::Current, vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)])]);
    persist(&db, &rooms, &store, &[ROOM_ROOT_A]).await;
    assert_eq!(room_edges(&db).await.len(), 2);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec!["24383_10".into()],
            receipt: Some(test_receipt(ROOM_ROOT_A, 0)),
            ..ProjectionCommit::default()
        }],
    );
    let deleted = persist(&db, &rooms, &store, &[ROOM_ROOT_A]).await;
    assert_eq!(deleted.rows.expect("rows").removed, 1);
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_20".to_string()], "删几何的根清掉自己的边，别的根的边原样");
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 0);
}

#[tokio::test]
async fn without_a_room_calculator_the_root_still_lands_and_writes_no_edges() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let store = room_store(vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)])]);
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        None,
    )
    .await.expect("persist");
    assert!(batched.failed.is_empty());
    assert_eq!(batched.room_edges, 0);
    assert!(room_edges(&db).await.is_empty());
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);
}

#[test]
fn disabling_room_membership_freezes_no_calculator_without_error() {
    assert!(matches!(frozen_room_calculator_with(false), Ok(None)));
}

/// 这里用 mem 库走生产的房间开关、逐根持久化和 TaskEnd 收尾三段；重开后的第二次
#[tokio::test]
async fn room_off_keeps_model_settlement_and_an_explicit_rebuild_after_reenable_fills_rooms() {
    async fn model_sesno_of(db: &Surreal<Any>, dbnum: u32) -> i32 {
        let mut response = db
            .query(format!("SELECT VALUE model_sesno FROM dbnum_watermark:{dbnum};"))
            .await.expect("read model watermark").check().expect("model watermark statement");
        response
            .take::<Vec<i32>>(0)
            .expect("model watermark rows")
            .into_iter()
            .next()
            .unwrap_or_default()
    }

    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let db = surreal_mem().await;
    seed_pe(&db).await;
    db.query(format!(
        "UPSERT dbnum_watermark:{BATCH_DBNUM} SET dbnum={BATCH_DBNUM}, \
         applied_sesno=42, model_sesno=41;"
    ))
    .await.expect("seed watermarks").check().expect("seed watermark statement");
    let store = room_store(vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)])]);
    let disabled_rooms =
        frozen_room_calculator_with(false).expect("disabled membership is not a model error");
    assert!(disabled_rooms.is_none());
    let without_rooms = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        disabled_rooms.as_ref(),
    )
    .await.expect("persist model while room membership is disabled");
    assert!(without_rooms.failed.is_empty(), "{:?}", without_rooms.failed);
    assert_eq!(without_rooms.room_edges, 0);
    let model_tail = crate::runtime_exec::task_end::commit_task_end_on(
        &db,
        &aios_increment::task_end::TaskEnd {
            dbnum: BATCH_DBNUM,
            target_sesno: 42,
            data: None,
            target_time: None,
            model: Some(aios_increment::task_end::TaskModelOutcome {
                all_roots_ok: true,
                dead_roots: 0,
                catalogue_sessions: None,
                room_generation: Default::default(),
            }),
            model_base_sesno: Some(0),
        },
    )
    .await.expect("close model task while rooms are disabled");
    assert_eq!(model_tail.model_sesno, Some(42));
    assert_eq!(model_sesno_of(&db, BATCH_DBNUM).await, 42);
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);
    assert!(room_edges(&db).await.is_empty());
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "ready");
    let retried = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&rooms),
    )
    .await.expect("explicitly rebuild root after re-enable");
    assert!(retried.failed.is_empty(), "{:?}", retried.failed);
    assert_eq!(retried.room_edges, 1);
    assert_eq!(model_sesno_of(&db, BATCH_DBNUM).await, 42);
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()]);
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "ready");
}

/// 源码钉（ADR-073 D1 / D2 / W2，d-932）：房间归属在写库**之前**、按根算（[`room_stage`]，输入只有
/// （`SUL_DB` / `query_room_insts` / `cal_room_refnos`）；两个生产调用方都在任务开工时冻一次
#[test]
fn room_membership_is_computed_per_root_before_the_write_and_rides_the_same_transaction() {
    let source = include_str!("../../db_adapter.rs");
    let production = source
        .split(concat!("#[cfg(test)]\n", "mod tests"))
        .next().expect("production half");
    let batched = pin_slice(&production, "async fn persist_roots_batched_unacked_impl(", "struct GroupOutcome");
    let stage_at = batched.find("room_stage(group, rooms)").expect("写库前先过房间关卡");
    let failed_at = batched.find("out.push_failure(root, PersistFailureKind::Blocked, error)").expect("算不出来的根记失败");
    let group_call_at = batched.find("match persist_group(").expect("过了关卡的根才逐根进事务");
    assert!(stage_at < failed_at && failed_at < group_call_at, "顺序：逐根算房间 → 算不出来的根剔出组 → 组事务");
    let group = pin_slice(&production, "async fn persist_group(", "\npub async fn ensure_root_cached(");
    let aux_helper = pin_slice(&production, "pub(crate) fn render_root_auxiliary_sql(", "async fn persist_group(");
    assert!(aux_helper.contains("sql.push_str(room_statements)"), "辅助渲染保留房间边优先拼接: {aux_helper}");
    let render_at = group.find("render_record_chunks(&live.claimed, mode, &mut tube_slots)").expect("几何段按条数切块渲染");
    assert!(group.contains("&live.room_statements,"), "组渲染传入本根房间边: {group}");
    let attach_at = group.find("append_to_last_piece(&mut rendered, aux.sql)").expect("房间边拼进这一根的末块");
    // 收尾段没有逐根的章要盖（ADR-079）；唯一的 epilogue 是调用方给的 F3 落库那一句（水位行上一格，不是逐根回执）。
    let pack_at = group
        .find("pack_publication_transactions(&prelude, &pieces, epilogue, touches_geometry)")
        .expect("装块：收尾段只有调用方给的 F3 落库那一句，没有逐根的章");
    assert!(
        !group.contains("pack_publication_transactions(&prelude, &pieces, \"\", "),
        "{group}"
    );
    let commit_at = group.find("commit_publication_transaction(db, statements").expect("提交");
    assert!(render_at < attach_at && attach_at < pack_at && pack_at < commit_at, "顺序：渲几何 → 房间边 → 装块 → 提交");
    assert!(
        !group.contains("type::thing('gen_root'") && !group.contains("receipt_body"),
        "persist_group 不再渲任何逐根回执行（ADR-079）"
    );
    let accept = pin_slice(&production, "fn accept_group_outcome(", "\n}\n");
    assert!(
        accept.contains("record_root_generated(root.share.root, &root.share.records, receipt)"),
        "提交之后逐根成败进进程内账本: {accept}"
    );
    let packer = pin_slice(&production, "fn pack_publication_transactions(", "\n}\n");
    let prelude_at = packer.find("String::from(prelude)").expect("prelude 起头第一笔");
    let epilogue_at = packer.find("current.push_str(epilogue)").expect("epilogue 收尾最后一笔");
    assert!(prelude_at < epilogue_at, "整片删进第一笔、盖章进最后一笔，顺序不能对调");
    let stage = pin_slice(&production, "fn room_stage<'a>(", "pub async fn persist_roots_batched(");
    for needle in ["SUL_DB", "query_room_insts(", "cal_room_refnos("] {
        for (name, span) in [
            ("room_stage", stage),
            ("batched", batched),
            ("group", group),
        ] {
            assert!(!span.contains(needle), "{name}: 落库路径不回读库、不走整库房间算法: {needle}");
        }
    }
    // `calculate_for_root(` 只剩兑底那一臂，渲染仍是同一台 `render_root_room_edges`。
    assert!(
        stage.contains("carried_edges_for(")
            && stage.contains("RoomEdgeSource::Carried")
            && stage.contains("RoomEdgeSource::Recomputed"),
        "room_stage 先问回执带来的边，再兑底现算: {stage}"
    );
    assert_eq!(stage.matches("calculate_for_root(").count(), 1, "现算只剩兑底那一臂: {stage}");
    assert_eq!(stage.matches("render_root_room_edges(").count(), 1, "带来的与现算的边都经同一台渲染器: {stage}");
    let gate = pin_slice(&production, "fn carried_edges_for<", "\n}\n");
    assert!(
        gate.contains("carried.generation != resident_generation")
            && gate.contains("elements.len() != listed.len()"),
        "闸：代号相等、构件集相等（少一个多一个都不行）: {gate}"
    );
    // 生产调用方：dbnum 任务在开工时冻一次（`TaskRoomCalculator::freeze()`，一任务一台，B/T1）；
    // 没有任务语境的 process-store 发布仍按组冻一次（`frozen_room_calculator()`）。
    for (file, source, freeze) in [
        ("model_refresh.rs", include_str!("../../../runtime_exec/model_refresh.rs").to_string(), "frozen_room_calculator()"),
        (
            "batch_worker.rs",
            [
                include_str!("../../../runtime_exec/task_context.rs"),
                include_str!("../../../runtime_exec/increment_host.rs"),
                include_str!("../../../../crates/aios-increment/src/failure.rs"),
                include_str!("../../../runtime_exec/batch_worker/runner.rs"),
                include_str!("../../../runtime_exec/batch_worker.rs"),
            ]
            .into_iter()
            .map(|src| src.split_once("\n#[cfg(test)]").map_or(src, |(prod, _)| prod))
            .collect::<Vec<_>>()
            .join("\n"),
            "TaskRoomCalculator::freeze()",
        ),
    ] {
        let production = source
            .split(concat!("#[cfg(test)]\n", "mod tests"))
            .next().expect("production half");
        assert!(production.contains(freeze), "{file}: 生产调用方要在任务开工时冻一次房间计算器（{freeze}）");
    }
}

/// 按根对账的两边必须**同一个口径**：库那边是 `anc CONTAINS <根>`，存储那边是
#[tokio::test]
async fn reconciling_an_ancestor_root_does_not_delete_a_nested_roots_rows() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let ancestor_root = RefNo::new(24383, 1);
    let orphan = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element { refno: "24383/9999".into(), },
        source_refno: RefNo::new(24383, 9999),
        ..baked_record()
    };
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), nested_root_record(), orphan.clone()],
            receipt: Some(test_receipt(ancestor_root, 3)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    persist_root_on(target, &store, ancestor_root).await.expect("persist ancestor");
    assert_eq!(count(&db, "inst_relate").await, 3);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec![orphan.record_id.clone()],
            receipt: Some(test_receipt(ancestor_root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    let rows = persist_root_on(target, &store, ancestor_root).await.expect("persist ancestor");
    assert_eq!(rows.removed, 1, "只有真孤儿进 removals");
    assert_eq!(count(&db, "inst_relate").await, 2, "嵌套根名下的行还在");
    let rows = persist_root_on(target, &store, NESTED_ROOT).await.expect("persist nested");
    assert_eq!(rows.upserted, 1);
    assert_eq!(rows.removed, 0);
    assert_eq!(count(&db, "inst_relate").await, 2);
}

#[tokio::test]
async fn memory_model_publication_does_not_require_or_copy_attributes() {
    let db = surreal_mem().await;
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![baked_record(), other_canonical_record()],..ProjectionCommit::default() }],
    );
    persist_root_on(PersistTarget::new(&db, PersistMedium::Mem), &store, RefNo::new(24383, 1))
    .await.expect("publish model into an empty memory database");
    assert_eq!(count(&db, "inst_relate").await, 2);
    assert_eq!(count(&db, "pe").await, 0);
    assert_eq!(count(&db, "ATT_EQUI").await, 0);
    assert_eq!(count(&db, "ATT_UDA").await, 0);
    assert_eq!(count(&db, "pe_owner").await, 0);
}

/// `pe_ptset` 行随整根替换进镜像 spool，先按根清再逐件 UPSERT；内存里没有这根的点集条目时一句都不碰
#[test]
fn a_spooled_root_carries_its_pe_ptset_rows_only_when_the_overlay_has_them() {
    let store = ModelMemoryStore::default();
    let root = RefNo::new(24383, 1);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record()],
            receipt: Some(test_receipt(root, 1)),
            ..ProjectionCommit::default()
        }],
    );
    let sql = render_spooled_root(&store, root).expect("spool rendering");
    assert!(!sql.contains("pe_ptset"), "没带点集的根不动镜像上的 pe_ptset 行: {sql}");
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record()],
            receipt: Some(test_receipt(root, 1)),
            point_sets: Some(vec![ptset_of(
                root,
                RefNo::new(24383, 500),
                "FTUB",
                &[
                    (1, [0.0; 3], [-1.0, 0.0, 0.0], Some(500.0)),
                    (2, [2000.0, 0.0, 0.0], [1.0, 0.0, 0.0], Some(500.0)),
                ],
            )]),
            ..ProjectionCommit::default()
        }],
    );
    let sql = render_spooled_root(&store, root).expect("spool rendering");
    let clear = sql.find("DELETE (SELECT VALUE id FROM pe_ptset WHERE root = pe:⟨24383_1⟩);").expect("按根清旧行");
    let upsert = sql
        .find("UPSERT pe_ptset:⟨24383_500⟩ CONTENT { pe: pe:⟨24383_500⟩, root: pe:⟨24383_1⟩, dbnum: 7999, noun: 'FTUB'")
        .expect("成员一行");
    assert!(clear < upsert, "先清后写: {sql}");
    assert!(sql.contains(&format!("sesno: 42, generator: {}, reason: NONE", e3d_model::PTSET_EVAL_VERSION)), "{sql}");
    assert!(!sql.contains("storage_version"), "行上不该再有版本号（那是整库一条记录）: {sql}");
    assert!(!sql.contains("DELETE pe_ptset WHERE"), "不写谓词删: {sql}");
    let tombstone = render_spooled_scope_deletion(root, &[root], &[]);
    assert!(tombstone.contains("DELETE (SELECT VALUE id FROM pe_ptset WHERE root = pe:⟨24383_1⟩);"));
}

/// 落库：`pe_ptset` 行与模型行同一次发布落下，`gy_common.surql`（含建表 / 索引）原文灌进内存库后长度函数就能算；
#[tokio::test]
async fn pe_ptset_rows_land_with_the_publication_and_feed_the_length_functions() {
    let db = surreal_mem().await;
    db.query(aios_core::function::embedded_script("gy_common.surql").expect("aios_core 内置了 gy_common.surql"))
        .await.expect("gy_common.surql");
    seed_pe(&db).await;
    db.query(
        "UPDATE pe:⟨24383_500⟩ SET noun = 'FTUB', refno = refno:⟨24383_500⟩, dbnum = 7999; \
         CREATE refno:⟨24383_500⟩ SET ARRI = 1, LEAV = 2; \
         UPDATE pe:⟨24383_600⟩ SET noun = 'ATTA', refno = refno:⟨24383_600⟩, dbnum = 7999; \
         CREATE refno:⟨24383_600⟩ SET ARRI = 1, LEAV = 2;",
    )
    .await.expect("seed members").check().expect("seed member statements");
    let root = RefNo::new(24383, 1);
    let ftub = RefNo::new(24383, 500);
    let atta = RefNo::new(24383, 600);
    let full = || {
        vec![
            ptset_of(
                root,
                ftub,
                "FTUB",
                &[
                    (1, [0.0; 3], [-1.0, 0.0, 0.0], Some(500.0)),
                    (2, [2000.0, 0.0, 0.0], [1.0, 0.0, 0.0], Some(500.0)),
                ],
            ),
            ptset_of(root, atta, "ATTA", &[]),
        ]
    };
    for batched in [false, true] {
        let store = ModelMemoryStore::default();
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![baked_record()],
                receipt: Some(test_receipt(root, 1)),
                point_sets: Some(full()),
                ..ProjectionCommit::default()
            }],
        );
        let target = PersistTarget::new(&db, PersistMedium::Mem);
        if batched {
            let report =
                persist_roots_batched_unacked(target, &store, root.dbno(), &[root], None).await.expect("batched persist");
            assert!(report.failed.is_empty(), "{:?}", report.failed);
        } else {
            persist_root_on(target, &store, root).await.expect("persist");
        }
        assert_eq!(count(&db, "pe_ptset").await, 2, "batched={batched}");
        let mut response = db
            .query(
                "RETURN fn::bran_comp_len(pe:⟨24383_500⟩); \
                 RETURN fn::pe_ptset_of(pe:⟨24383_500⟩)['2'].bore; \
                 RETURN (SELECT VALUE reason FROM ONLY pe_ptset:⟨24383_600⟩); \
                 RETURN (SELECT VALUE count FROM ONLY pe_ptset:⟨24383_600⟩); \
                 RETURN (SELECT VALUE sesno FROM ONLY pe_ptset:⟨24383_500⟩); \
                 RETURN (SELECT VALUE generator FROM ONLY pe_ptset:⟨24383_500⟩);",
            )
            .await.expect("query").check().expect("query statements");
        let length: Option<f64> = response.take(0).expect("len");
        assert!((length.expect("length") - 2000.0).abs() < 1e-9, "batched={batched}");
        let bore: Option<f64> = response.take(1).expect("bore");
        assert_eq!(bore, Some(500.0));
        let reason: Option<String> = response.take(2).expect("reason");
        assert_eq!(reason.as_deref(), Some("no catalogue chain"));
        let count_field: Option<i64> = response.take(3).expect("count");
        assert_eq!(count_field, Some(0));
        let sesno: Option<i64> = response.take(4).expect("sesno");
        assert_eq!(sesno, Some(42));
        let generator: Option<i64> = response.take(5).expect("generator");
        assert_eq!(generator, Some(i64::from(e3d_model::PTSET_EVAL_VERSION)));
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: vec![baked_record()],
                receipt: Some(test_receipt(root, 1)),
                point_sets: Some(vec![full().swap_remove(0)]),
                ..ProjectionCommit::default()
            }],
        );
        if batched {
            let report =
                persist_roots_batched_unacked(target, &store, root.dbno(), &[root], None).await.expect("batched persist");
            assert!(report.failed.is_empty(), "{:?}", report.failed);
        } else {
            persist_root_on(target, &store, root).await.expect("persist");
        }
        assert_eq!(count(&db, "pe_ptset").await, 1, "batched={batched}");
        assert_eq!(count_record(&db, "pe_ptset", "24383_600").await, 0);
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit { receipt: Some(test_receipt(root, 1)),..ProjectionCommit::default() }],
        );
        persist_root_on(target, &store, root).await.expect("persist");
        assert_eq!(count(&db, "pe_ptset").await, 1, "batched={batched}");
        db.query("DELETE pe_ptset;").await.expect("reset").check().expect("reset statement");
    }
}

/// `an_unreceipted_partial_projection_does_not_delete_nested_root_rows` 钉住，
#[tokio::test]
async fn absent_primitives_are_reclaimed_before_redraw() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let target = PersistTarget::new(&db, PersistMedium::Mem);

    // 基线：根下两件（其中 24383_600 是待删的那个图元/成员）。
    let full = ModelMemoryStore::default();
    full.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), nested_root_record()],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &full, root).await.expect("initial persist");
    assert_eq!(count(&db, "inst_relate").await, 2);

    // 窗口：24383_600 被删、根上另一件仍在（保证根会重画）。
    let redrawn = ModelMemoryStore::default();
    redrawn.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record()],
            receipt: Some(test_receipt(root, 1)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &redrawn, root).await.expect("redraw persist");
    assert_eq!(count(&db, "inst_relate").await, 1, "回执声明的全集之外不得残留上一轮的行");
    assert_eq!(count_record(&db, "inst_relate", "24383_73948").await, 1);
    assert_eq!(count_record(&db, "inst_relate", "24383_600").await, 0);
}

#[tokio::test]
async fn member_of_changed_significant_leaves_exactly_one_row() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let descendant = NESTED_ROOT;
    let ancestor = RefNo::new(24383, 1);
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let own = ModelMemoryStore::default();
    own.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![nested_root_record()],
            receipt: Some(test_receipt(descendant, 1)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &own, descendant).await.expect("persist descendant root");
    assert_eq!(count_record(&db, "inst_relate", "24383_600").await, 1);
    let redrawn = ModelMemoryStore::default();
    redrawn.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), nested_root_record()],
            receipt: Some(test_receipt(ancestor, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &redrawn, ancestor).await.expect("persist ancestor root");
    assert_eq!(count_record(&db, "inst_relate", "24383_600").await, 1, "祖先重画后嵌套根名下成员不得复制出第二份行");
    assert_eq!(count(&db, "inst_relate").await, 2);
}

/// 「记录的全部表示」（`geo_relate` / `inst_info` / `inst_relate` / `aabb` /
/// `trans`，按记录 id 删）与「共享图元行」（`inst_geo`，按 mesh 内容寻址、
/// 只增不删、留给可达性 GC）。块级擦除不得顺走 `inst_geo`——同一 mesh
/// `tubi_relate` 走第三条分支重置的路，同样不在其中。
#[tokio::test]
async fn block_rows_and_primitive_rows_are_erased_independently() {
    let db = surreal_mem().await;
    let gone = canonical_record();
    let shared = other_canonical_record();
    let keeper = tube_record(0, TUBE_A);
    db.query(render_records(&[gone.clone(), shared.clone(), keeper.clone()], WriteMode::Initial).expect("render records"))
    .await.expect("seed records").check().expect("seed records sql");
    // 管身走 `tubi_relate`/`inst_tubi` 那条路，不写 `inst_relate`。
    assert_eq!(count(&db, "inst_relate").await, 2);
    let inst_geo_before = count(&db, "inst_geo").await;
    let geo_relate_before = count(&db, "geo_relate").await;
    let tubi_before = count(&db, "tubi_relate").await;
    assert!(inst_geo_before >= 1 && tubi_before >= 1);
    db.query(render_removals(&[gone.record_id.clone()])).await.expect("removals").check().expect("removals sql");
    assert_eq!(count_record(&db, "inst_relate", &gone.record_id).await, 0);
    assert_eq!(count(&db, "geo_relate").await, geo_relate_before - 1, "被删记录的 geo_relate 边随它走，邻居的留下");
    assert_eq!(count_record(&db, "inst_relate", &shared.record_id).await, 1, "共享同一 mesh 的邻居记录不得被误删");
    assert_eq!(count(&db, "inst_geo").await, inst_geo_before, "inst_geo 不在元素擦除路径上——共享图元行只增不删");
    assert_eq!(count(&db, "tubi_relate").await, tubi_before, "管身行不归记录级擦除管");
    db.query(render_removals(&[shared.record_id.clone()])).await.expect("removals 2").check().expect("removals 2 sql");
    assert_eq!(count(&db, "inst_relate").await, 0, "两条元素记录都清完后 inst_relate 必须干净");
    assert_eq!(count(&db, "inst_geo").await, inst_geo_before, "最后一个引用者被删也不许顺走共享图元行");
}

#[tokio::test]
async fn bracketed_roots_cleanup_predicates_are_planned_through_indexes() {
    let db = surreal_mem().await;
    db.query(crate::model::inst_relate::INST_RELATE_INDEX_SQL).await.unwrap().check().unwrap();
    let sql = render_spooled_roots_cleanup(&[RefNo::new(7997, 1), RefNo::new(7997, 2), RefNo::new(7997, 3),]);
    assert!(!sql.contains(" OR "), "多根作用域同样不许用 OR 退回全表扫: {sql}");
    let top_selects = sql
        .lines()
        .map(str::trim)
        .filter_map(|line| {
            let line = line.trim_end_matches(';');
            if let Some((_, select)) = line.split_once(" = SELECT ") {
                Some(format!("SELECT {select}"))
            } else if let Some((_, chunk)) = line.split_once("|$c| ") {
                Some(chunk.trim_end_matches(')').to_owned())
            } else {
                line.strip_prefix("DELETE (")
                    .and_then(|rest| rest.strip_suffix(')'))
                    .map(str::to_owned)
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(top_selects.len(), 7, "{top_selects:?}");
    for select in &top_selects {
        let owners = "[type::thing('pe','7997_1'), type::thing('pe','7997_2'), type::thing('pe','7997_3')]";
        let full_sql = if select.contains("$mirror_owners") {
            format!("LET $mirror_owners = {owners};\n{select} EXPLAIN FULL;")
        } else if select.contains("$mirror_infos") {
            format!("LET $mirror_infos = [inst_info:a, inst_info:b];\n{select} EXPLAIN FULL;")
        } else if select.ends_with("in IN $c") {
            format!("LET $c = [inst_info:a, inst_info:b];\n{select} EXPLAIN FULL;")
        } else {
            format!("{select} EXPLAIN FULL;")
        };
        let take_idx = usize::from(
            select.contains("$mirror_owners") || select.contains("$mirror_infos") || select.ends_with("in IN $c"),
        );
        let mut resp = db.query(full_sql).await.unwrap().check().unwrap();
        let plan = resp.take::<surrealdb::Value>(take_idx).unwrap().to_string();
        assert!(
            !plan.contains("Iterate Table")
                && (plan.contains("idx_inst_relate_anc")
                    || plan.contains("idx_inst_relate_in")
                    || plan.contains("idx_tubi_relate_anc")
                    || plan.contains("idx_tubi_relate_in")
                    || plan.contains("idx_geo_relate_in")),
            "multi-root cleanup query must use index without table scan: {select} -> {plan}"
        );
    }
}

#[tokio::test]
async fn bracketed_roots_deletion_matches_per_root_deletion_across_all_tables() {
    let (r1, r2, r3, keep) = (RefNo::new(7997, 10), RefNo::new(7997, 20), RefNo::new(7997, 30), RefNo::new(7997, 99));
    let setup = format!(
        "INSERT RELATION INTO inst_relate [\
           {{ id: inst_relate:r1_k, in: pe:7997_11, out: inst_info:r1_k, anc: [100, {p1}], model_sesno: 5, aabb: aabb:r1_k, world_trans: trans:r1_k }},\
           {{ id: inst_relate:r2_leg, in: pe:7997_20, out: inst_info:r2_leg, anc: [{p2}], aabb: aabb:r2_leg, world_trans: trans:r2_leg }},\
           {{ id: inst_relate:keep_k, in: pe:7997_99, out: inst_info:keep_k, anc: [{pk}], model_sesno: 5, aabb: aabb:keep_k, world_trans: trans:keep_k }}\
         ] RETURN NONE;\n\
         CREATE inst_info:r1_k SET n = 1; CREATE inst_info:r2_leg SET n = 2; CREATE inst_info:keep_k SET n = 9;\n\
         INSERT RELATION INTO geo_relate [\
           {{ id: geo_relate:g1, in: inst_info:r1_k, out: inst_geo:g }},\
           {{ id: geo_relate:g2, in: inst_info:r2_leg, out: inst_geo:g }},\
           {{ id: geo_relate:gk, in: inst_info:keep_k, out: inst_geo:g }}\
         ] RETURN NONE;\n\
         CREATE aabb:r1_k SET n = 1; CREATE aabb:r2_leg SET n = 2; CREATE aabb:r1_t SET n = 3; CREATE aabb:keep_k SET n = 9;\n\
         CREATE trans:r1_k SET n = 1; CREATE trans:r2_leg SET n = 2; CREATE trans:r1_t SET n = 3; CREATE trans:keep_k SET n = 9;\n\
         INSERT RELATION INTO tubi_relate [\
           {{ id: tubi_relate:[pe:7997_10, 0], in: pe:7997_10, out: inst_geo:t, anc: [{p1}], model_sesno: 5, aabb: aabb:r1_t, world_trans: trans:r1_t }},\
           {{ id: tubi_relate:[pe:7997_99, 0], in: pe:7997_99, out: inst_geo:t, anc: [{pk}], model_sesno: 5, aabb: aabb:keep_k, world_trans: trans:keep_k }}\
         ] RETURN NONE;\n\
         CREATE pe_ptset:7997_11 SET root = pe:7997_10;\n\
         CREATE pe_ptset:7997_99 SET root = pe:7997_99;\n\
         CREATE model_line:7997_10 SET root = pe:7997_10, line_id = 'l1';\n\
         CREATE model_line:7997_99 SET root = pe:7997_99, line_id = 'lk';",
        p1 = packed_refno(r1),
        p2 = packed_refno(r2),
        pk = packed_refno(keep),
    );
    let dump_sql = "SELECT * FROM inst_relate ORDER BY id;\n\
                    SELECT * FROM inst_info ORDER BY id;\n\
                    SELECT * FROM geo_relate ORDER BY id;\n\
                    SELECT * FROM tubi_relate ORDER BY id;\n\
                    SELECT * FROM aabb ORDER BY id;\n\
                    SELECT * FROM trans ORDER BY id;\n\
                    SELECT * FROM pe_ptset ORDER BY id;\n\
                    SELECT * FROM model_line ORDER BY id;";
    let db_batched = surreal_mem().await;
    db_batched.query(&setup).await.unwrap().check().unwrap();
    let batch_sql = render_bracketed_roots_deletion(&[r1, r2, r3], &[r1, r2, r3], &[r1]);
    db_batched.query(batch_sql).await.unwrap().check().unwrap();
    let mut resp_a = db_batched.query(dump_sql).await.unwrap().check().unwrap();
    let dump_a = (0..8)
        .map(|i| resp_a.take::<surrealdb::Value>(i).unwrap().to_string())
        .collect::<Vec<_>>();
    let db_serial = surreal_mem().await;
    db_serial.query(&setup).await.unwrap().check().unwrap();
    for (root, tubes) in [(r1, vec![r1]), (r2, vec![]), (r3, vec![])] {
        let one_sql = render_bracketed_scope_deletion(root, &[r1, r2, r3], &tubes);
        db_serial.query(one_sql).await.unwrap().check().unwrap();
    }
    let mut resp_b = db_serial.query(dump_sql).await.unwrap().check().unwrap();
    let dump_b = (0..8)
        .map(|i| resp_b.take::<surrealdb::Value>(i).unwrap().to_string())
        .collect::<Vec<_>>();
    assert_eq!(dump_a, dump_b, "合批墓碑与逐根墓碑后的 8 张表状态必须逐行相同");
    assert!(dump_a[0].contains("keep_k") && !dump_a[0].contains("r1_k") && !dump_a[0].contains("r2_leg"));
    assert!(dump_a[6].contains("7997_99") && !dump_a[6].contains("7997_11"));
    assert!(dump_a[7].contains("7997_99") && !dump_a[7].contains("7997_10"));
}

/// 一批根在库上一行都没有时，`$slice_infos` 是空数组：`array::clump([], n)` 不许让整笔事务失败。
#[tokio::test]
async fn a_slice_delete_over_roots_with_no_rows_runs_cleanly() {
    let db = surreal_mem().await;
    db.query(render_slice_delete(&[1]))
        .await
        .expect("send slice delete")
        .check()
        .expect("slice delete with empty $slice_infos");
}

#[tokio::test]
async fn task_admission_captures_the_frozen_generation_parked_chain_and_old_ack() {
    use crate::room::edge_recompute::TaskRoomCalculator;
    use crate::room::recompute::{ADMISSION_INPUTS, RoomRecomputeScope, TaskRoomAdmission};
    use crate::room::reverse::{self, RoomRoots};
    use std::sync::Arc;

    async fn stamp(db: &Surreal<Any>, dbnum: u32, generation: &str) {
        db.query(format!("UPDATE dbnum_watermark:{dbnum} SET model_room_generation=$generation;"))
            .bind(("generation", generation.to_owned()))
            .await
            .unwrap()
            .check()
            .unwrap();
    }

    let root = RefNo::new(7941, 10);
    let dbnum = root.dbno();
    let dir = tempfile::tempdir().unwrap();
    let old = room_calculator_with(dir.path(), 0., None);
    let current = room_calculator_with(dir.path(), 2000., None);
    let g1 = old.resident_generation().to_owned();
    let g2 = current.resident_generation().to_owned();
    assert_ne!(g1, g2);
    let db = surreal_mem().await;
    let store = Arc::new(room_store(vec![root_commit(root, Vec::new())]));
    let rooms = TaskRoomCalculator::Frozen(Arc::new(current));
    let prepare = || {
        ADMISSION_INPUTS.scope(
            (db.clone(), store.clone()),
            TaskRoomAdmission::prepare(dbnum, &rooms),
        )
    };
    let segment = RoomRoots {
        from_generation: g1.clone(),
        to_generation: g2.clone(),
        elements: [(11, vec![12])].into(),
        parked_by: 1,
        parked_at: std::time::Instant::now(),
    };
    reverse::clear(dbnum);
    reverse::park(dbnum, segment.clone());

    // 缺行触发整库，水位无法解析则不猜测欠账。两者都不能清槽。
    let missing = prepare().await.into_request(&[], None).unwrap();
    assert_eq!(missing.scope, RoomRecomputeScope::WholeLibrary);
    db.query(format!(
        "CREATE dbnum_watermark:{dbnum} SET dbnum={dbnum}, model_room_generation=123;"
    ))
    .await
    .unwrap()
    .check()
    .unwrap();
    assert!(
        crate::store_ops::dbnum_state::read_on(&db, dbnum)
            .await
            .is_err()
    );
    assert!(prepare().await.into_request(&[], None).is_none());
    assert_eq!(reverse::pending(dbnum), vec![segment.clone()]);

    stamp(&db, dbnum, &g1).await;
    let owed = prepare().await;
    assert_eq!(reverse::pending(dbnum), vec![segment.clone()]);
    stamp(&db, dbnum, &g2).await;
    for unavailable in [
        TaskRoomCalculator::Disabled,
        TaskRoomCalculator::Unavailable("loading".into()),
    ] {
        let skipped = ADMISSION_INPUTS
            .scope(
                (db.clone(), store.clone()),
                TaskRoomAdmission::prepare(dbnum, &unavailable),
            )
            .await;
        assert!(skipped.into_request(&[], None).is_none());
        assert_eq!(reverse::pending(dbnum), vec![segment.clone()]);
    }
    assert!(prepare().await.into_request(&[], None).is_none());
    assert!(reverse::pending(dbnum).is_empty());
    // 后续任务已清槽，开工时的快照仍能接上原来的停放链。
    assert_eq!(
        owed.into_request(&[], None).unwrap().scope,
        RoomRecomputeScope::Targeted {
            swaps: vec![],
            parked: vec![segment],
            stale_roots: vec![],
            generation: g2.clone(),
        }
    );

    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        dbnum,
        &[root],
        Some(&old),
    )
    .await
    .unwrap();
    let stale = prepare().await;
    // 另一个任务冻结回 g1，看到同一个根已对齐；不能影响先前以 g2 开工的任务。
    stamp(&db, dbnum, &g1).await;
    let next_rooms = TaskRoomCalculator::Frozen(Arc::new(old));
    let next = ADMISSION_INPUTS
        .scope(
            (db.clone(), store.clone()),
            TaskRoomAdmission::prepare(dbnum, &next_rooms),
        )
        .await;
    assert!(next.into_request(&[], None).is_none());

    // 修复 ACK 后，旧任务仍按冻结代号和开工时点名的根判决。
    stamp(&db, dbnum, &g2).await;
    let mut ack = store
        .publication_ack(ProjectionScope::Current, root)
        .unwrap();
    assert_eq!(ack.room_generation.as_deref(), Some(g1.as_str()));
    ack.room_generation = Some(g2.clone());
    assert!(store.record_publication_ack(ProjectionScope::Current, root, ack));
    assert!(prepare().await.into_request(&[], None).is_none());
    assert_eq!(
        stale.into_request(&[], None).unwrap().scope,
        RoomRecomputeScope::Targeted {
            swaps: vec![],
            parked: vec![],
            stale_roots: vec![root],
            generation: g2,
        }
    );
}
