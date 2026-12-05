use super::*;
use super::super::*;


/// ADR-073 D13 反查（D/3）：面板级的两类处置渲成一串 `;\n` 收尾的语句——不在册的面板清它的出边与
/// `room_panel_relate` 入边、只改号的房间改列；要反查的那一类（`recalc`）不在这里。两个渲染器一个带句尾分号
/// 一个不带，这里统一。
#[test]
fn panel_level_statements_clear_unregistered_panels_and_renumber_rooms_only() {
    use crate::fast_model::room_resident::{PanelBounds, PanelDelta, PanelMove, RoomRenumber};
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
/// → A 的旧边删掉、ACK 换代，B 的边与 ACK**一字不动**（B 不在集合里，哪怕它同样陈旧——那是反查该不该命中它
/// 的事，不是这里的）；面板级语句与逐根语句同一串事务、装在**最后一笔**（F1 2026-09-19，此前是第一笔）：
/// 不在册的 777 的出边与 `room_panel_relate` 入边随最后一笔一起清掉。再点名 B，B 也收敛——两次定向 == 一次整库。
#[tokio::test]
async fn a_targeted_recompute_rewrites_only_the_named_roots_and_runs_the_panel_statements_last()
{
    use crate::fast_model::room_resident::PanelDelta;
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
    .await
    .expect("seed A and B inside R1");
    assert_eq!(
        room_edges(&db).await,
        vec![
            "pe:24383_500->pe:24383_10".to_string(),
            "pe:24383_500->pe:24383_20".to_string(),
        ]
    );
    // 一块不在册了的面板 777 留下的旧边：指向 A 的成员边，以及房间 778 → 777 的拓扑边。
    db.query(
        "INSERT RELATION INTO room_relate [{ id: room_relate:stale_777, in: pe:⟨24383_777⟩, out: pe:⟨24383_10⟩, room_num: 'R9', inside_count: 8, center_dist: 0.0 }];\n\
         INSERT RELATION INTO room_panel_relate [{ id: room_panel_relate:778_777, in: pe:⟨24383_778⟩, out: pe:⟨24383_777⟩, room_num: 'R9' }];",
    )
    .await
    .expect("seed the stale edges of an unregistered panel")
    .check()
    .expect("seed statements");
    assert_eq!(room_edges(&db).await.len(), 3);
    assert_eq!(
        count(&db, "room_panel_relate").await,
        1,
        "逐根路径只对构件本身是面板的写 room_panel_relate；这里只有种进去的 778→777"
    );

    let after_move = room_calculator_with(dir.path(), 2000., None);
    let delta = PanelDelta {
        removed: vec![refno_from_e3d(RefNo::new(24383, 777))],
        ..PanelDelta::default()
    };
    let panel_statements = render_panel_delta_statements(&delta);
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after_move,
        None,
        RootScope::Targeted {
            roots: &[ROOM_ROOT_A],
            panel_statements: &panel_statements,
        },
    )
    .await
    .expect("targeted recompute of A");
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
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_20".to_string()],
        "A 的旧边删了、777 的旧边随 prelude 清了、B 的边一字不动"
    );
    assert_eq!(
        count(&db, "room_panel_relate").await,
        0,
        "778→777 那条拓扑边随 prelude 清掉"
    );
    let ack = |root: RefNo| {
        store
            .publication_ack(ProjectionScope::Current, root)
            .expect("ACK stays")
            .room_generation
    };
    assert_eq!(
        ack(ROOM_ROOT_A).as_deref(),
        Some(after_move.resident_generation())
    );
    assert_eq!(
        ack(ROOM_ROOT_B).as_deref(),
        Some(before_move.resident_generation()),
        "没点名的根 ACK 不动"
    );

    // 再点名 B：收敛到与整库重算相同的终态。
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after_move,
        None,
        RootScope::Targeted {
            roots: &[ROOM_ROOT_B],
            panel_statements: "",
        },
    )
    .await
    .expect("targeted recompute of B");
    assert_eq!(report.covered_roots, vec![ROOM_ROOT_B]);
    assert_eq!(report.panel_statements, 0);
    assert!(room_edges(&db).await.is_empty(), "两次定向 == 一次整库");
}


/// F2（2026-09-19）：要反查的面板（`PanelDelta::recalc`）**自己的** `room_panel_relate` 由面板级语句补，不靠面板
/// 所在的根被命中。纯函数半截：在册的先删后插（房间、房间号来自计算器的在册视图）、不在册的只删、同一块给两次只渲
/// 一次、按面板 refno 序、空输入空串。
#[test]
fn recalc_panel_topology_statements_follow_the_calculators_registered_view() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator_with(dir.path(), 0., None);
    let unregistered = refno_from_e3d(RefNo::new(24383, 777));
    let sql = render_recalc_panel_topology_statements(
        &rooms,
        [
            refno_from_e3d(PANEL_R2),
            unregistered,
            refno_from_e3d(PANEL_R1),
            refno_from_e3d(PANEL_R2),
        ],
    );
    let statements: Vec<&str> = sql.split(";\n").filter(|s| !s.is_empty()).collect();
    assert_eq!(
        statements.len(),
        5,
        "R1 删 + 插、R2 删 + 插（只一次）、777 只删: {sql}"
    );
    assert!(sql.ends_with(";\n"), "{sql}");
    let r1 = refno_from_e3d(PANEL_R1).to_pe_key();
    let r2 = refno_from_e3d(PANEL_R2).to_pe_key();
    assert_eq!(
        statements[0],
        format!("DELETE {r1}<-room_panel_relate"),
        "按面板 refno 序、先删"
    );
    assert!(
        statements[1].starts_with("INSERT RELATION INTO room_panel_relate [")
            && statements[1].contains(&format!("out: {r1}"))
            && statements[1].contains("room_num: 'R1'"),
        "{}",
        statements[1]
    );
    assert_eq!(statements[2], format!("DELETE {r2}<-room_panel_relate"));
    assert!(
        statements[3].contains(&format!("out: {r2}"))
            && statements[3].contains("room_num: 'R2'"),
        "{}",
        statements[3]
    );
    assert_eq!(
        statements[4],
        format!("DELETE {}<-room_panel_relate", unregistered.to_pe_key()),
        "不在册的只删、不插"
    );
    assert_eq!(sql.matches("INSERT RELATION").count(), 2, "同一块只渲一次");
    assert!(render_recalc_panel_topology_statements(&rooms, []).is_empty());
}


/// F2（2026-09-19），`mem://` 真测：R2 新在册（FRMW 改名进关键字的形状——它的根不重生成、盒里的成员 A 才是命中
/// 的根）。库上先种一条指向 R2 的陈旧拓扑边（旧房间 999 → R2）与一条别的面板的现行边（501 → R1）；只点名 A、
/// 面板级语句带 R2 的拓扑边 → 999 → R2 删掉、601 → R2 写上、501 → R1 一字不动、A 的成员边照常重写；再跑一次幂等。
/// 此前定向路一条 `room_panel_relate` 都不写：整库路 / 从零初始化都会写，「两张边 == 从零初始化」在第二张表上不成立。
#[tokio::test]
async fn a_targeted_recompute_writes_the_recalc_panels_own_topology_edge() {
    use crate::fast_model::room_resident::{PanelBounds, PanelDelta, PanelMove};
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator_with(dir.path(), 0., None);
    let db = surreal_mem().await;
    let store = room_store(vec![root_commit(
        ROOM_ROOT_A,
        vec![room_record(ROOM_ROOT_A, 700., 800.)],
    )]);
    let r1 = refno_from_e3d(PANEL_R1).to_pe_key();
    let r2 = refno_from_e3d(PANEL_R2).to_pe_key();
    db.query(format!(
        "INSERT RELATION INTO room_panel_relate [{{ id: room_panel_relate:stale_999_600, in: pe:⟨24383_999⟩, out: {r2}, room_num: 'OLD' }}];\n\
         INSERT RELATION INTO room_panel_relate [{{ id: room_panel_relate:live_501_500, in: pe:⟨24383_501⟩, out: {r1}, room_num: 'R1' }}];"
    ))
    .await
    .expect("seed topology edges")
    .check()
    .expect("seed statements");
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
            .await
            .expect("topology edges")
            .check()
            .expect("topology statement");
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
            RootScope::Targeted {
                roots: &[ROOM_ROOT_A],
                panel_statements: &panel_statements,
            },
        )
        .await
        .expect("targeted recompute of A");
        assert_eq!(
            (report.recomputed, report.panel_statements, report.commits),
            (1, 2, 1),
            "第 {pass} 遍: {report:?}"
        );
        assert_eq!(
            room_edges(&db).await,
            vec![
                "pe:24383_500->pe:24383_10".to_string(),
                "pe:24383_600->pe:24383_10".to_string(),
            ],
            "第 {pass} 遍：A 在 R1 / R2 重叠段，成员边照常"
        );
        assert_eq!(
            topology(&db).await,
            vec![
                "pe:24383_501->pe:24383_500 R1".to_string(),
                "pe:24383_601->pe:24383_600 R2".to_string(),
            ],
            "第 {pass} 遍：999 → R2 删掉、601 → R2 写上、501 → R1 不动"
        );
    }
}


/// L1-P（2026-09-19），`mem://` 端到端：面板保护期不带盒、旧盒 `None`——「离开的成员」从库上按面板取。R1 收着 A1（边在库上）；
/// R1 恢复几何时挪到 x 2000–3000（`PanelMove { old: None, new: 新盒 }`，与「`.mesh` 读不出 → 重启 → 恢复并挪位」同形）：
/// 新盒里没人（树的答案空），成员那一路从 `pe:R1->room_relate` 取到 A1 → 只重算 A1 → 陈旧边删掉，与整库同一终态。
/// 对照：不带成员、只问新盒，一根都命中不到——陈旧边留着，这正是 L1 / L1-R 之前的漏算形状。
#[tokio::test]
async fn a_panel_that_regains_geometry_elsewhere_drops_its_stale_members_through_the_durable_edges()
 {
    use crate::data_interface::room_reverse::{self, ReverseLookup};
    use crate::fast_model::room_resident::{PanelBounds, PanelDelta, PanelMove};
    use std::collections::BTreeSet;

    let dir = tempfile::tempdir().unwrap();
    let before = room_calculator_with(dir.path(), 0., None);
    let db = surreal_mem().await;
    let store = room_store(vec![root_commit(
        ROOM_ROOT_A,
        vec![room_record(ROOM_ROOT_A, 100., 200.)],
    )]);
    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&before),
    )
    .await
    .expect("seed A1 inside R1");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()]
    );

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

    // 对照：只问新盒、不带成员 → 新盒里没人、一根都命中不到 → A1 的陈旧边没人清（此前的漏算）。
    let ReverseLookup::Resolved(boxes_only) = room_reverse::resolve(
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

    // 成员那一路：库上 R1 名下此刻就是 A1。
    let members = room_reverse::durable_panel_members(&db, &delta.leaving_panels())
        .await
        .expect("members of R1");
    assert_eq!(members, BTreeSet::from([packed_refno(ROOM_ROOT_A)]));
    let ReverseLookup::Resolved(affected) = room_reverse::resolve(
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
    assert_eq!(
        (affected.tree_hits, affected.member_hits),
        (0, 1),
        "新盒里没人，A1 只靠成员那一路进来"
    );
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after,
        None,
        RootScope::Targeted {
            roots: &affected.roots,
            panel_statements: "",
        },
    )
    .await
    .expect("targeted recompute on the regained panel");
    assert_eq!(report.covered_roots, vec![ROOM_ROOT_A]);
    assert!(
        room_edges(&db).await.is_empty(),
        "A1 不在 R1 的新位置里：陈旧边删掉，不靠旧盒"
    );
    // 对照：整库重算得到同一终态。
    recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after,
        Some(&[ROOM_ROOT_A]),
        RootScope::All,
    )
    .await
    .expect("whole-library recompute");
    assert!(room_edges(&db).await.is_empty(), "定向 == 整库");
}


/// ADR-073 D13 U3 b 档，`mem://` 两库端到端：面板 R1 在 A 库（7999）的任务里搬家。A 的反查（树的答案模拟：旧盒里
/// 有 A1 与 B 库的 B1）只折出 A1、B1 进 `foreign[B]`；A 定向重算只碰 A1，B 的两条边一字不动；结论 `Targeted` 后把
/// B1 连同这一段换代（g1 → g2）停进 B 的槽。B 的下一个任务：`Unchanged`、库上 = g1、常驻 = g2、槽里 g1 → g2 →
/// 准入链接上、只有停放链；折成 B1 一根、只重算它——B1 的陈旧边删了、B2（只在 R2 里）的边与 ACK 一字不动；
/// 与整库重算 B 同一终态；成功清槽。槽空（重启后）→ 整库；链断 → 整库。
#[tokio::test]
async fn a_panel_move_parks_the_other_librarys_hits_and_its_next_task_recomputes_only_those_roots()
 {
    use crate::data_interface::room_recompute::{RoomRecomputeScope, scope_for_task};
    use crate::data_interface::room_reverse::{
        self, ReverseLookup, RoomRoots, fold_parked, park_foreign_hits,
    };
    use crate::fast_model::room_resident::{PanelBounds, PanelDelta, PanelMove};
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
    .await
    .expect("seed A1 inside R1");
    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        LIB_B,
        &[b1, b2],
        Some(&before_move),
    )
    .await
    .expect("seed B1 inside R1, B2 inside R2");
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

    // A 的任务：反查（树的答案模拟——旧盒里有 A1 与 B1，新盒里没人）。离开的成员那一路从库上取（L1-P）：R1 此刻名下的
    // 成员边正是 A1 与 B1——与树的答案同一批，不靠旧盒也找得齐。
    let tree_hits = BTreeSet::from([packed_refno(ROOM_ROOT_A), packed_refno(b1)]);
    let members = room_reverse::durable_panel_members(&db, &delta.leaving_panels())
        .await
        .expect("members of R1");
    assert_eq!(members, tree_hits, "库上 R1 名下的成员 == 旧盒里的人");
    let ReverseLookup::Resolved(affected) = room_reverse::resolve(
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
            BTreeMap::from([(
                packed_refno(b1),
                vec![packed_refno(b1), packed_refno(RefNo::new(24382, 1))]
            )])
        )]),
        "B1 是 B 库的：存元素带祖先链、不折根"
    );
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after_move,
        None,
        RootScope::Targeted {
            roots: &affected.roots,
            panel_statements: "",
        },
    )
    .await
    .expect("A's targeted recompute");
    assert_eq!(report.covered_roots, vec![ROOM_ROOT_A]);
    assert_eq!(
        room_edges(&db).await,
        vec![
            "pe:24383_500->pe:24382_10".to_string(),
            "pe:24383_600->pe:24382_20".to_string(),
        ],
        "A1 的边删了；B1 的边此刻陈旧却还在——A 的任务只碰 A 的根"
    );
    // 结论 Targeted → 停放给 B（执行体在 `run_targeted_room_recompute` 的那一臂里做）。
    let lines = park_foreign_hits(BATCH_DBNUM, &g1, &g2, &affected.foreign);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains(&format!("dbnum={LIB_B} 停放 1 个元素")),
        "{lines:?}"
    );

    // B 的下一个任务：没换代、库上 g1、冻 g2、槽里 g1 → g2 → 定向，只有停放链（账本空——这里没经 install 记段）。
    let parked = room_reverse::pending(LIB_B);
    assert_eq!(parked.len(), 1);
    assert_eq!(
        (
            parked[0].from_generation.as_str(),
            parked[0].to_generation.as_str(),
            parked[0].parked_by
        ),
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
    assert_eq!(
        (roots.as_slice(), unresolved.as_slice()),
        ([b1].as_slice(), [].as_slice())
    );
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        LIB_B,
        &after_move,
        None,
        RootScope::Targeted {
            roots: &roots,
            panel_statements: "",
        },
    )
    .await
    .expect("B's targeted recompute from the parked chain");
    assert_eq!(report.covered_roots, vec![b1]);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_600->pe:24382_20".to_string()],
        "B1 的陈旧边删了；B2 一字不动"
    );
    assert_eq!(ack(b1).as_deref(), Some(g2.as_str()));
    assert_eq!(ack(b2).as_deref(), Some(g1.as_str()), "没点名的根 ACK 不动");
    // 成功 → 只清消费过的那一段（执行体在 `run_room_recompute` 按结论做；快照 = 接进准入链的 `parked`，L3）。
    assert_eq!(room_reverse::clear_consumed(LIB_B, &parked), (1, 0));
    assert!(room_reverse::pending(LIB_B).is_empty());
    // 对照：整库重算 B 得到同一终态。
    recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        LIB_B,
        &after_move,
        Some(&[b1, b2]),
        RootScope::All,
    )
    .await
    .expect("whole-library recompute of B");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_600->pe:24382_20".to_string()],
        "定向（停放链）== 整库"
    );

    // 槽空、账本空（重启后都丢了）→ 整库；链断（槽里只有 g0 → g1，接不到 g2）→ 整库。
    assert_eq!(
        scope_for_task(Some(&g1), Some(&g2), &[], &[], &[]),
        RoomRecomputeScope::WholeLibrary
    );
    room_reverse::park(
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
        scope_for_task(
            Some(&g1),
            Some(&g2),
            &[],
            &room_reverse::pending(LIB_B),
            &[]
        ),
        RoomRecomputeScope::WholeLibrary
    );
    room_reverse::clear(LIB_B);
}


/// H1 / M1（2026-09-19，ADR-073 D13 追记）`mem://` 端到端：定向路的计算器是**本任务开工冻的那台**，scope、边、盖的代号
/// 三者同一代；任务中途常驻又换了代（`/model/ensure` 并发对齐 g2 → g3，面板 Q 又动了）不许把 scope 按 g2 定的
/// 命中根用 g3 算、再盖 g3——那会让 g2 → g3 命中的根永久陈旧、③ 哑掉。换代段账本（M1）让 ensure 那一次重建记下的
/// g2 → g3 也能被下一个任务接上：T2 不再整库。
///
/// 夹具：A1 在 R1@0 里、A2 在 R1@2000 里、A3 在 R1@4000 里；g1 / g2 / g3 = R1 在三处的三代。库上 g1（三根都按 g1 算过）。
/// 任务 T1：对齐 g1 → g2（P = R1 0–1000 → 2000–3000，记进账本）、冻 g2；中途 ensure 把常驻换到 g3
/// （Q = R1 2000–3000 → 4000–5000，也记进账本）。
/// 断言：① 准入按冻的那一代：账本 g1 → g2 + 冻 g2 → 定向、终点 g2；账本只有 g1 → g2 + 冻 g3 → 整库；账本有 g2 → g3 + 冻 g3
/// → 两段定向；② 反查 P 命中 A1 / A2、按 **g2** 重算 → A1 的边删、A2 的边补、A3 不动；③ 盖 g2 之后库上 g2 ≠ 常驻 g3，
/// ③ 仍欠（盖 g3 就不欠了——这正是漏算）；④ 下一个任务 T2（Unchanged、库上 g2、冻 g3、槽空、账本有 g2 → g3）→ 定向沿
/// 账本接 Q、反查命中 A2 / A3、按 g3 算 → 只剩 R1→A3，== 整库按 g3 == 从零。
#[tokio::test]
async fn a_mid_task_generation_swap_keeps_the_targeted_recompute_on_the_task_calculator() {
    use crate::data_interface::room_recompute::{
        PanelSwap, RoomRecomputeScope, library_alignment_owed, scope_for_task,
    };
    use crate::data_interface::room_reverse::{self, ReverseLookup};
    use crate::fast_model::room_resident::{PanelBounds, PanelDelta, PanelMove};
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
    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &library_roots,
        Some(&calc_g1),
    )
    .await
    .expect("seed the library at g1");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()],
        "库上 g1：只有 A1 在 R1@0 里"
    );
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
    let own = PanelSwap {
        from_generation: g1.clone(),
        to_generation: g2.clone(),
        panels: p.clone(),
    };
    // ① 准入按本任务冻的那一代（`durable_alignment` 收的就是它）：账本 g1 → g2、冻 g2 → 定向、终点 g2。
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
    // 对齐装上 g2、冻计算器时常驻却已是 g3（ensure 插在两次读之间）、账本里还没有 g2 → g3：接不到冻的那一代，整库。
    assert_eq!(
        scope_for_task(Some(&g1), Some(&g3), &[own.clone()], &[], &[]),
        RoomRecomputeScope::WholeLibrary,
        "账本只有 g1 → g2 却冻了 g3：接不到冻的那一代"
    );
    // 收尾那一步的同一道门（`run_targeted_room_recompute` 入口）：终点 g2 ≠ 中途换上的 g3，定不了。
    assert_ne!(
        scope.targeted_generation(),
        Some(calc_g3.resident_generation()),
        "此刻常驻（g3）不是准入链的终点，收尾不许拿它算"
    );
    // ensure 中途重建 g2 → g3（面板 Q 动了）也记进账本；冻的若是 g3，两段接起来定向（M1）。
    let q = PanelDelta {
        recalc: vec![PanelMove {
            panel: refno_from_e3d(PANEL_R1),
            old: Some(PanelBounds([[2000., 0., 0.], [3000., 1000., 1000.]])),
            new: Some(PanelBounds([[4000., 0., 0.], [5000., 1000., 1000.]])),
        }],
        geometry_changed: 1,
        ..PanelDelta::default()
    };
    let ensure = PanelSwap {
        from_generation: g2.clone(),
        to_generation: g3.clone(),
        panels: q.clone(),
    };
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

    // ② 反查 P（树的答案模拟：旧盒里 A1、新盒里 A2；库上 R1 名下此刻只有 A1——离开的成员那一路，L1-P）→ 只重算
    // A1 / A2，按**开工冻的 g2**。
    let tree_hits = BTreeSet::from([packed_refno(a1), packed_refno(a2)]);
    let members = room_reverse::durable_panel_members(&db, &p.leaving_panels())
        .await
        .expect("members of R1");
    assert_eq!(members, BTreeSet::from([packed_refno(a1)]));
    let ReverseLookup::Resolved(affected) = room_reverse::resolve(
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
        RootScope::Targeted {
            roots: &affected.roots,
            panel_statements: "",
        },
    )
    .await
    .expect("T1's targeted recompute on the task calculator");
    assert_eq!(report.covered_roots, vec![a1, a2]);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_30".to_string()],
        "按 g2：A1 离开 R1、A2 进来；A3 没点名，一字不动"
    );
    assert_eq!(ack(a1).as_deref(), Some(g2.as_str()));
    assert_eq!(ack(a2).as_deref(), Some(g2.as_str()));
    assert_eq!(ack(a3).as_deref(), Some(g1.as_str()), "没点名的根 ACK 不动");

    // ③ 结论 `Targeted(g2)` → 库上盖 g2：此刻常驻 g3 ≠ g2，③ 仍欠着——g2 → g3 那一段（A3 进 R1）由下一个任务补。
    let stamped = calc_g2.resident_generation();
    assert_eq!(stamped, g2);
    assert!(
        library_alignment_owed(Some(stamped), Some(&g3)).is_some(),
        "盖的是边真正用的那一代，③ 才看得见 g2 → g3 还欠着"
    );
    assert!(
        library_alignment_owed(Some(&g3), Some(&g3)).is_none(),
        "反例：按此刻常驻盖 g3，③ 就哑了——A3 的边永远补不上（这正是 H1）"
    );

    // ④ T2：Unchanged（g3 早已装上）、库上 g2、冻 g3、槽空、账本有 ensure 记的 g2 → g3 → 定向沿账本接 Q（M1）；
    // 账本空（重启后）才整库。
    assert_eq!(
        scope_for_task(Some(&g2), Some(&g3), &[], &[], &[]),
        RoomRecomputeScope::WholeLibrary,
        "账本空：整库兜底"
    );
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
    // 反查 Q（树的答案模拟：旧盒里 A2、新盒里 A3；库上 R1 名下此刻是 A2）→ 只重算 A2 / A3，按冻的 g3。
    let tree_hits = BTreeSet::from([packed_refno(a2), packed_refno(a3)]);
    let members = room_reverse::durable_panel_members(&db, &q.leaving_panels())
        .await
        .expect("members of R1");
    assert_eq!(members, BTreeSet::from([packed_refno(a2)]));
    let ReverseLookup::Resolved(affected) = room_reverse::resolve(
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
        RootScope::Targeted {
            roots: &affected.roots,
            panel_statements: "",
        },
    )
    .await
    .expect("T2's targeted recompute along the ledger segment");
    assert_eq!(report.covered_roots, vec![a2, a3]);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_40".to_string()],
        "g2 → g3 那一段补上：A2 离开、A3 进来；A1 没点名、一字不动"
    );
    assert_eq!(ack(a1).as_deref(), Some(g2.as_str()), "没点名的根 ACK 不动");
    assert_eq!(ack(a3).as_deref(), Some(g3.as_str()));
    assert!(
        library_alignment_owed(Some(&g3), Some(&g3)).is_none(),
        "定向算齐、盖 g3，③ 安静"
    );
    // 对照：整库按 g3 得到同一终态。
    recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &calc_g3,
        Some(&library_roots),
        RootScope::All,
    )
    .await
    .expect("whole-library recompute on g3");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_40".to_string()],
        "两段定向（T1 按 g2、T2 沿账本按 g3）== 整库按 g3"
    );
}


/// ADR-073 D13 追记 F3（2026-09-19），`mem://` 端到端：常驻代号是输入摘要、不单调。库上 g1（R1 @0–1000，A1 在里面）
/// → 中间一代 g2（R1 挪到 2000–3000；当作「进保护集」那种空段——不进账本）期间 `/model/ensure` 按 g2 生成了 A2
/// （2100–2200，按 g2 在 R1 里、写了边）与空根 A3 → 常驻回到 g1：库上 g1 == 常驻 g1，③ 不欠、账本没段，此前
/// `request_for_task` 回 `None`，A2 的边却是 g2 算的（按 g1 它不在任何面板里），读侧第二层还替它说「就绪」。
/// 现在：`acked_roots` 读出 A2 / A3 的 ACK 是 g2 → 空段定向只点名它们 → 按 g1 重算：A2 的陈旧边删掉、A1 一字不动、
/// A3 没几何什么都不写但 ACK 一并对齐 → 再问一次不欠；与整库按 g1 同一终态。链上 ACK 的对齐
/// （`align_room_acks_along_chain`）：链上任一代的对齐到链尾，链外的（正是这种证据）与没算房间的不动。
#[tokio::test]
async fn a_root_generated_in_a_transient_generation_is_repaired_when_the_resident_returns() {
    use crate::data_interface::room_recompute::{
        AckedRoot, DurableAlignment, RoomRecomputeScope, acked_roots, request_for_task,
        scope_for_task,
    };
    use crate::fast_model::room_resident::RoomReferenceRefresh;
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
    // 库上 g1：批次任务按 g1 发布 A1、盖 g1。
    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[a1],
        Some(&calc_g1),
    )
    .await
    .expect("seed A1 at g1");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()]
    );
    let aligned = DurableAlignment {
        library: Some(g1.clone()),
        resident: g1.clone(),
        stray: Vec::new(),
        stray_written_here: Vec::new(),
    };
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
    assert_eq!(
        acked_roots(&store, BATCH_DBNUM),
        vec![AckedRoot {
            root: a1,
            room_generation: Some(g1.clone()),
        }]
    );
    assert!(
        request_for_task(
            &[],
            Some(&unchanged),
            Some(&aligned),
            &[],
            &[],
            &acked_roots(&store, BATCH_DBNUM),
        )
        .is_none(),
        "库上 g1 == 常驻 g1、ACK 都是 g1：不欠"
    );

    // 中间那一代（空段、不进账本）：ensure 按 g2 生成 A2（按 g2 在 R1 里）与空根 A3。
    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[a2, a3],
        Some(&calc_g2),
    )
    .await
    .expect("ensure publishes at g2");
    assert_eq!(
        room_edges(&db).await,
        vec![
            "pe:24383_500->pe:24383_10".to_string(),
            "pe:24383_500->pe:24383_30".to_string(),
        ],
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

    // 常驻回到 g1：库上 g1 == 常驻 g1、账本没段——投影里 ACK 的代号是唯一证据。
    let acked = acked_roots(&store, BATCH_DBNUM);
    assert_eq!(
        acked
            .iter()
            .map(|entry| (entry.root, entry.room_generation.clone()))
            .collect::<Vec<_>>(),
        vec![
            (a1, Some(g1.clone())),
            (a2, Some(g2.clone())),
            (a3, Some(g2.clone())),
        ]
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
    let request = request_for_task(&[], Some(&unchanged), Some(&aligned), &[], &[], &acked)
        .expect("F3 alone triggers");
    assert_eq!(request.scope, scope);
    assert!(
        request
            .reason
            .contains("投影里 2 根的 ACK 房间代号不在准入链上"),
        "{}",
        request.reason
    );

    // 收尾按开工冻的 g1 只重算点名的根：A2 的陈旧边删掉、A1 一字不动；A3 没几何什么都不写，ACK 照样对齐。
    let RoomRecomputeScope::Targeted { stale_roots, .. } = &scope else {
        unreachable!()
    };
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &calc_g1,
        None,
        RootScope::Targeted {
            roots: stale_roots,
            panel_statements: "",
        },
    )
    .await
    .expect("empty-segment targeted recompute on g1");
    assert_eq!(report.covered_roots, vec![a2, a3]);
    assert_eq!(
        (
            report.recomputed,
            report.room_edges,
            report.acks_refreshed,
            report.failed.len()
        ),
        (1, 0, 2, 0),
        "{report:?}"
    );
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()],
        "A2 按 g1 不在 R1 里：陈旧边删掉；A1 没点名，不动"
    );
    assert_eq!(ack(a1).as_deref(), Some(g1.as_str()));
    assert_eq!(ack(a2).as_deref(), Some(g1.as_str()));
    assert_eq!(
        ack(a3).as_deref(),
        Some(g1.as_str()),
        "空根的 ACK 也对齐——否则每个任务都再点名一次、读侧一票否决它"
    );
    assert!(
        request_for_task(
            &[],
            Some(&unchanged),
            Some(&aligned),
            &[],
            &[],
            &acked_roots(&store, BATCH_DBNUM),
        )
        .is_none(),
        "算齐之后不欠"
    );
    // 对照：整库按 g1 同一终态。
    recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &calc_g1,
        Some(&[a1, a2, a3]),
        RootScope::All,
    )
    .await
    .expect("whole library on g1");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()],
        "空段定向 == 整库按 g1"
    );

    // 链上 ACK 的对齐：A1 留在 g1、A2 拨到链外的 gx、A3 改成没算房间；链 {g1, g2}、链尾 g2 → 只有 A1 对齐到 g2。
    let set_ack = |root: RefNo, membership: bool, generation: Option<&str>| {
        let mut ack = store
            .publication_ack(ProjectionScope::Current, root)
            .expect("ACK");
        ack.room_membership = membership;
        ack.room_generation = generation.map(str::to_owned);
        assert!(store.record_publication_ack(ProjectionScope::Current, root, ack));
    };
    set_ack(a2, true, Some("gx"));
    set_ack(a3, false, None);
    let on_chain = BTreeSet::from([g1.clone(), g2.clone()]);
    assert_eq!(
        align_room_acks_along_chain(&store, BATCH_DBNUM, &on_chain, &g2),
        1
    );
    assert_eq!(
        ack(a1).as_deref(),
        Some(g2.as_str()),
        "链上的 g1 对齐到链尾 g2"
    );
    assert_eq!(
        ack(a2).as_deref(),
        Some("gx"),
        "链外的代号不动——那是下一个任务要点名的证据"
    );
    assert_eq!(ack(a3), None, "没算房间的不动");
    assert_eq!(
        align_room_acks_along_chain(&store, BATCH_DBNUM, &on_chain, &g2),
        0,
        "再来一遍没有可对齐的"
    );
    // 它们此刻在准入里的形状：库上 g2 == 常驻 g2 → 点名 A2（链外）与 A3（没算房间），A1 不点。
    assert_eq!(
        scope_for_task(
            Some(&g2),
            Some(&g2),
            &[],
            &[],
            &acked_roots(&store, BATCH_DBNUM)
        ),
        RoomRecomputeScope::Targeted {
            swaps: Vec::new(),
            parked: Vec::new(),
            stale_roots: vec![a2, a3],
            generation: g2.clone(),
        }
    );
}


/// ADR-073 D13 追记 F3 落库（2026-09-19），`mem://` 端到端：F3 的证据（ACK 代号）是进程内的，重启即丢——库上 g1、
/// 中间那一代 g2 刷进库的根、常驻回到 g1、重启：③ 不欠、账本没段、投影空，读侧第二层替那几根说「就绪」，没人再点名它们。
/// 现在：刷盘一组按 g2 写边、而库上盖章的是 g1 → 随那一组同一笔事务在水位行记 `model_room_stray_generations += [g2]`
/// （与盖章同代不写、已含不再写、没盖过不写）；重启后 `durable_alignment` 读到它 → 欠一次 → 进程内没有 ACK 就整库
/// （多算不漏算）→ A2 的陈旧边删掉；盖章时那一格清空（`task_end` 那边钉）。
#[tokio::test]
async fn a_stray_generation_survives_a_restart_on_the_watermark_row_and_rearms_the_recompute() {
    use crate::data_interface::room_recompute::{
        DurableAlignment, RoomRecomputeScope, acked_roots, request_for_task,
    };
    use crate::fast_model::room_resident::RoomReferenceRefresh;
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
    // 没有水位行：不写（③ 本来就欠着——库上没盖过章）。
    assert_eq!(row(&db).await, None);
    assert!(
        stray_room_generation_statement(&db, BATCH_DBNUM, &g2)
            .await
            .is_empty()
    );
    db.query(format!(
        "UPSERT dbnum_watermark:{BATCH_DBNUM} SET dbnum={BATCH_DBNUM}, applied_sesno=1, model_sesno=1;"
    ))
    .await
    .expect("seed watermark")
    .check()
    .expect("seed watermark statement");
    assert!(
        stray_room_generation_statement(&db, BATCH_DBNUM, &g2)
            .await
            .is_empty(),
        "库上从没盖过：③ 欠着，整库一次就盖上，不必记"
    );
    db.query(format!(
        "UPDATE dbnum_watermark:{BATCH_DBNUM} SET model_room_generation = '{g1}';"
    ))
    .await
    .expect("stamp g1")
    .check()
    .expect("stamp statement");
    assert!(
        stray_room_generation_statement(&db, BATCH_DBNUM, &g1)
            .await
            .is_empty(),
        "与盖章同代（稳态）：一个字都不写"
    );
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
    // 库上 g1：按 g1 发 A1——同代，那一格不动。
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[a1],
        Some(&calc_g1),
    )
    .await
    .expect("A1 at g1");
    assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    assert_eq!(row(&db).await, Some((Some(g1.clone()), Vec::new())));
    // 中间那一代：按 g2 刷 A2——与它的行同一笔事务，那一格记下 g2。
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[a2],
        Some(&calc_g2),
    )
    .await
    .expect("A2 at g2");
    assert!(
        batched.failed.is_empty(),
        "那一句随本组同一笔事务，语句不合法整组就判失败——这里要它一字不错: {:?}",
        batched.failed
    );
    assert_eq!(
        room_edges(&db).await,
        vec![
            "pe:24383_500->pe:24383_10".to_string(),
            "pe:24383_500->pe:24383_30".to_string(),
        ],
        "A2 的边是 g2 算的"
    );
    assert_eq!(row(&db).await, Some((Some(g1.clone()), vec![g2.clone()])));
    assert!(
        stray_room_generation_statement(&db, BATCH_DBNUM, &g2)
            .await
            .is_empty(),
        "已含这一代：不再写"
    );

    // 重启：投影空、ACK 全丢；常驻回到 g1、库上 g1——只有水位行上那一格还记得。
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
    let request = request_for_task(
        &[],
        Some(&unchanged),
        Some(&alignment),
        &[],
        &[],
        &acked_roots(&fresh, BATCH_DBNUM),
    )
    .expect("the watermark cell rearms the recompute after a restart");
    assert_eq!(
        request.scope,
        RoomRecomputeScope::WholeLibrary,
        "进程内没有 ACK 可点名：整库（多算不漏算）"
    );
    // 整库按 g1（投影空，两根都回读库上几何）：A2 的陈旧边删掉、A1 的边照旧。
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &fresh,
        BATCH_DBNUM,
        &calc_g1,
        Some(&[a1, a2]),
        RootScope::All,
    )
    .await
    .expect("whole library on g1 after the restart");
    assert_eq!((report.projected_roots, report.durable_roots), (0, 2));
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()],
        "重启后那几根照样被补上"
    );

    // 源码钉：那一句随本组的行同一笔事务（epilogue），三处提交成功之后都作废镜像；一条几何都没有的组不带。
    let source = include_str!("../../model_db_adapter.rs");
    let group = source
        .split_once("async fn persist_group(")
        .expect("persist_group")
        .1
        .split_once("\n}\n")
        .expect("persist_group end")
        .0;
    assert!(
        group.contains("let epilogue = if pieces.is_empty() { \"\" } else { epilogue };")
            && group.contains(
                "pack_publication_transactions(&prelude, &pieces, epilogue, touches_geometry)"
            ),
        "F3 落库那一句作 epilogue 随本组最后一笔提交；没有几何的组不带: {group}"
    );
    let batched = source
        .split_once("async fn persist_roots_batched_unacked_impl(")
        .expect("batched impl")
        .1
        .split_once("\n}\n")
        .expect("batched impl end")
        .0;
    let statement_at = batched
        .find("stray_room_generation_statement(db, dbnum, rooms.resident_generation())")
        .expect("那一句在分组之前算一次");
    let first_group = batched
        .find("persist_group(db, &live, &stray_epilogue)")
        .expect("合块那一路带着它");
    assert!(statement_at < first_group, "{batched}");
    assert_eq!(
        batched
            .matches("note_stray_generation_written(db, store, dbnum, rooms, &stray_epilogue)")
            .count(),
        2,
        "合块 + 二分重试两处提交成功之后作废镜像、在投影上记下本进程写过这一代: {batched}"
    );
    assert!(
        source
            .split_once("async fn persist_shares_concurrently(")
            .expect("fan-out")
            .1
            .split_once("\n}\n")
            .expect("fan-out end")
            .0
            .contains("note_stray_generation_written(db, store, dbnum, rooms, stray_epilogue)"),
        "多写者那一路同样"
    );
}


/// F3 落库收口（2026-09-19 晚，ADR-073 D13 收口总表第 11 行）的 `mem://` 复现：库上 g1；重启前那一世按 g2 刷了 A2（格里 `[g2]`）；
/// 重启（投影、ACK、「这一世写过什么」全丢）；下一个任务之前又按 g3 刷了 A3（格里 `[g2, g3]`，这一世只写过 g3）；常驻回 g1。
/// 投影里代号不等的 ACK 只有 A3——准入单看投影是「空段定向只点名 A3」，定向盖章会把整格清掉、A2 那条 g2 的陈旧边无人认领；
/// `request_for_task` 见格里的 g2 既不在链上、也不是这一世写的 → 整库，三根都按 g1 算，A2 / A3 的陈旧边都删掉。
#[tokio::test]
async fn a_stray_generation_written_before_the_restart_forces_the_whole_library_even_when_another_generation_is_witnessed()
 {
    use crate::data_interface::room_recompute::{
        DurableAlignment, RoomRecomputeScope, acked_roots, request_for_task, scope_for_task,
    };
    use crate::fast_model::room_resident::RoomReferenceRefresh;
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
    .await
    .expect("seed watermark")
    .check()
    .expect("seed watermark statement");

    // 重启前那一世：按 g1 发 A1（同代，不记）、按 g2 刷 A2（记下 g2，且这一世知道是自己写的）。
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
        .await
        .expect("persist before the restart");
        assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    }
    assert_eq!(
        before.stray_generations_written(BATCH_DBNUM),
        vec![g2.clone()],
        "这一世写过 g2"
    );
    assert_eq!(
        room_alignment_row_on(&db, BATCH_DBNUM).await.unwrap(),
        Some((Some(g1.clone()), vec![g2.clone()]))
    );

    // 重启：新投影只带 A3、这一世什么都没写过；下一个任务之前按 g3 刷了它。
    let after = room_store(vec![root_commit(a3, vec![room_record(a3, 4100., 4200.)])]);
    assert!(after.stray_generations_written(BATCH_DBNUM).is_empty());
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &after,
        BATCH_DBNUM,
        &[a3],
        Some(&calc_g3),
    )
    .await
    .expect("A3 at g3");
    assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    assert_eq!(
        after.stray_generations_written(BATCH_DBNUM),
        vec![g3.clone()]
    );
    let (library, stray) = room_alignment_row_on(&db, BATCH_DBNUM)
        .await
        .unwrap()
        .expect("watermark row");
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

    // 常驻回 g1：投影里代号不等的 ACK 只有 A3——准入单看投影只点名它。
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
    // 格里的 g2 没人认领（不在链上、这一世没写过）→ 整库。
    let alignment = DurableAlignment {
        library,
        resident: g1.clone(),
        stray,
        stray_written_here: after.stray_generations_written(BATCH_DBNUM),
    };
    let unchanged = RoomReferenceRefresh::Unchanged { key: "k".into() };
    let request = request_for_task(&[], Some(&unchanged), Some(&alignment), &[], &[], &acked)
        .expect("the cell owes");
    assert_eq!(
        request.scope,
        RoomRecomputeScope::WholeLibrary,
        "{}",
        request.reason
    );
    assert!(
        request.reason.contains("F3 落库") && request.reason.contains("也不是本进程这一世写的"),
        "{}",
        request.reason
    );

    // 整库按 g1（A3 在投影里、A1 / A2 回读库上几何）：A2 / A3 的陈旧边都删掉，A1 照旧。
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &after,
        BATCH_DBNUM,
        &calc_g1,
        Some(&[a1, a2, a3]),
        RootScope::All,
    )
    .await
    .expect("whole library on g1");
    assert_eq!((report.projected_roots, report.durable_roots), (1, 2));
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()],
        "重启前按 g2 写的 A2 也被补上了"
    );

    // 源码钉：这一世写过什么随本库 ACK 整体作废一并清掉（重启的进程内形态）。
    let store_source = include_str!("../../model_memory_store.rs");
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
            .expect("function end")
            .0;
        assert!(
            body.contains("stray_generations_written.remove(&dbnum)"),
            "{function} 作废本库 ACK 时一并忘掉这一世写过什么: {body}"
        );
    }
    assert!(
        store_source
            .split_once("pub(crate) fn invalidate_all_receipts(")
            .expect("invalidate_all_receipts")
            .1
            .split_once("\n    }\n")
            .expect("function end")
            .0
            .contains("stray_generations_written.clear()"),
        "全部作废同样"
    );
}


/// ADR-073 D1 ①：一根算完即可查——A 的房间边与模型行同一块、同一笔落下、马上在库里；同组的 B
/// 房间算不出来（盒子不可用）在写库之前就剔出组、整根不落库、进 `failed`（d-932 口径 2），
/// A 的边与章一点不受它牵连。事务账：A 的几何 + 房间边 + 回执共一笔。
#[tokio::test]
async fn a_root_lands_its_room_edges_with_its_model_rows_before_the_next_root_starts() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let store = room_store(vec![
        root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)]),
        // 盒子带 NaN（`aabb_is_usable` 不认）：房间算不出来，这一根一行都不能落。
        root_commit(ROOM_ROOT_B, vec![room_record(ROOM_ROOT_B, f32::NAN, 200.)]),
    ]);

    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A, ROOM_ROOT_B],
        Some(&rooms),
    )
    .await
    .expect("persist");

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
    assert!(
        batched.failed[0].1.contains("room membership"),
        "失败原因要说明是房间算不出来: {}",
        batched.failed[0].1
    );
    let rows = batched.rows.expect("rows");
    assert_eq!(rows.upserted, 1, "B 在写库之前就剔出去了，只渲 A 的行");
    assert_eq!(rows.commits, 1, "A 的几何、房间边与回执必须是一笔");
    assert_eq!(rows.receipts, 1);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()],
        "A 在 R1 里；B 没算出来就一条边都没有"
    );
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);
    assert_eq!(
        count_record(&db, "inst_relate", "24383_20").await,
        0,
        "房间失败 = 该根失败：B 的模型行也不落"
    );
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "ready");
    assert_eq!(
        publication_status_of(&store, ROOM_ROOT_B).await,
        "stale",
        "B 没盖章，窗口规划器眼里仍未发布"
    );
}


/// ADR-073 D1 ②：模型行写失败，对应的房间边不可见。库侧一条事件在 A 的模型行上 THROW，
/// 整笔事务回滚——同一笔里的房间边一起消失。赔付边界是根：同组 B 不受 A 牵连，
/// 当轮即可独立落下；B 再来一轮保持幂等。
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
    .await
    .expect("define event")
    .check()
    .expect("define event statements");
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
    .await
    .expect("persist");

    assert_eq!(
        batched
            .failed
            .iter()
            .map(|(root, _)| *root)
            .collect::<Vec<_>>(),
        vec![ROOM_ROOT_A],
        "根是赔付边界：A 失败不得连坐 B"
    );
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_20".to_string()],
        "A 的边随事务回滚，B 的边独立提交"
    );
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 0);
    assert_eq!(count_record(&db, "inst_relate", "24383_20").await, 1);
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "stale");
    assert_eq!(publication_status_of(&store, ROOM_ROOT_B).await, "ready");

    // B 单独再落一轮：它的行与边同一笔出现。
    let retried = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_B],
        Some(&rooms),
    )
    .await
    .expect("persist");
    assert!(retried.failed.is_empty(), "{:?}", retried.failed);
    assert_eq!(retried.room_edges, 1);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_20".to_string()]
    );
    assert_eq!(count_record(&db, "inst_relate", "24383_20").await, 1);
    assert_eq!(publication_status_of(&store, ROOM_ROOT_B).await, "ready");
}


/// 一个祖先根事务失败后，不能把尚未提交的共享记录从随后嵌套根的事务里拿走。
///
/// 这里故意不预建 `pe` / 属性行，等价于空 kv-mem 的读透发布目标。祖先根 A 先认领
/// A 与嵌套根 B 共有的成员，但 A 的 BOOM 行让整根事务回滚；B 必须仍携带自己的完整
/// 模型行与房间边并独立盖章。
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
    .await
    .expect("define event")
    .check()
    .expect("define event statements");

    let mut doomed = room_record(ROOM_ROOT_A, 100., 200.);
    doomed.noun = "BOOM".into();
    let shared = room_record(nested_root, 100., 200.);
    let store = room_store(vec![
        root_commit(ancestor_root, vec![doomed, shared.clone()]),
        ProjectionCommit {
            receipt: Some(test_receipt(nested_root, 1)),
            ..ProjectionCommit::default()
        },
    ]);

    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ancestor_root, nested_root],
        Some(&rooms),
    )
    .await
    .expect("persist");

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


/// ADR-073 D1 ③：更新一个根不丢其他根的结果——移动 / 删除 / 空归属 / 多房间归属四条路都走一遍，
/// 每一步 B 的边原样不动：
/// 1. A、B 都在 R1；2. A 移进 R1 ∩ R2 → A 两条边；3. A 移出所有房间 → A 只剩 DELETE、边清空；
/// 4. A 的几何被删（对账）→ A 的边随删除那一块清掉。
#[tokio::test]
async fn updating_one_root_rewrites_its_own_room_edges_and_leaves_the_other_roots_alone() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let db = surreal_mem().await;
    seed_pe(&db).await;
    async fn persist(
        db: &Surreal<Any>,
        rooms: &crate::fast_model::room_model::MemoryRoomCalculator,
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
        .await
        .expect("persist");
        assert!(batched.failed.is_empty(), "{:?}", batched.failed);
        batched
    }

    // 1. 两根都在 R1。
    let store = room_store(vec![
        root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)]),
        root_commit(ROOM_ROOT_B, vec![room_record(ROOM_ROOT_B, 300., 400.)]),
    ]);
    let first = persist(&db, &rooms, &store, &[ROOM_ROOT_A, ROOM_ROOT_B]).await;
    assert_eq!(first.room_edges, 2);
    assert_eq!(
        room_edges(&db).await,
        vec![
            "pe:24383_500->pe:24383_10".to_string(),
            "pe:24383_500->pe:24383_20".to_string(),
        ]
    );

    // 2. A 移进 R1 与 R2 的重叠段：两条边；B 不动。
    store.commit(
        ProjectionScope::Current,
        vec![root_commit(
            ROOM_ROOT_A,
            vec![room_record(ROOM_ROOT_A, 600., 700.)],
        )],
    );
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

    // 3. A 移到所有房间之外：新归属为空也要写出清除；B 不动。
    store.commit(
        ProjectionScope::Current,
        vec![root_commit(
            ROOM_ROOT_A,
            vec![room_record(ROOM_ROOT_A, 5000., 5100.)],
        )],
    );
    let outside = persist(&db, &rooms, &store, &[ROOM_ROOT_A]).await;
    assert_eq!(outside.room_edges, 0);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_20".to_string()]
    );

    // 回到 R1 再删掉几何：被对账掉的来源清边，B 仍在。
    store.commit(
        ProjectionScope::Current,
        vec![root_commit(
            ROOM_ROOT_A,
            vec![room_record(ROOM_ROOT_A, 100., 200.)],
        )],
    );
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
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_20".to_string()],
        "删几何的根清掉自己的边，别的根的边原样"
    );
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 0);
}


/// 没有房间计算器（本进程没有房间定义）时只清被对账掉来源的旧边、不写新边，落库照常。
#[tokio::test]
async fn without_a_room_calculator_the_root_still_lands_and_writes_no_edges() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let store = room_store(vec![root_commit(
        ROOM_ROOT_A,
        vec![room_record(ROOM_ROOT_A, 100., 200.)],
    )]);
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        None,
    )
    .await
    .expect("persist");
    assert!(batched.failed.is_empty());
    assert_eq!(batched.room_edges, 0);
    assert!(room_edges(&db).await.is_empty());
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);
}


/// 关闭房间归属只撤掉计算器，不得把模型根持久化也一并关掉。
#[test]
fn disabling_room_membership_freezes_no_calculator_without_error() {
    let _off = crate::options::RoomMembershipOverride::set(false);
    assert!(matches!(frozen_room_calculator(), Ok(None)));
}


/// 回归：关闭房间时模型根与 model_sesno 照常到目标版，只缺房间边；重新打开后历史
/// 欠账不会靠模型水位自动出现，显式模型重建会为同一根补上房间边。
///
/// 这里用 mem 库走生产的房间开关、逐根持久化和 TaskEnd 收尾三段；重开后的第二次
/// `persist_roots_batched` 等价于运维端显式 `model/rebuild` 排出的根重试。
#[tokio::test]
async fn room_off_keeps_model_settlement_and_an_explicit_rebuild_after_reenable_fills_rooms() {
    async fn model_sesno_of(db: &Surreal<Any>, dbnum: u32) -> i32 {
        let mut response = db
            .query(format!(
                "SELECT VALUE model_sesno FROM dbnum_watermark:{dbnum};"
            ))
            .await
            .expect("read model watermark")
            .check()
            .expect("model watermark statement");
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
    .await
    .expect("seed watermarks")
    .check()
    .expect("seed watermark statement");
    let store = room_store(vec![root_commit(
        ROOM_ROOT_A,
        vec![room_record(ROOM_ROOT_A, 100., 200.)],
    )]);

    let disabled_rooms = {
        let _off = crate::options::RoomMembershipOverride::set(false);
        frozen_room_calculator().expect("disabled membership is not a model error")
    };
    assert!(disabled_rooms.is_none());
    let without_rooms = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        disabled_rooms.as_ref(),
    )
    .await
    .expect("persist model while room membership is disabled");
    assert!(
        without_rooms.failed.is_empty(),
        "{:?}",
        without_rooms.failed
    );
    assert_eq!(without_rooms.room_edges, 0);

    let model_tail = crate::data_interface::task_end::commit_task_end_on(
        &db,
        &crate::data_interface::task_end::TaskEnd {
            dbnum: BATCH_DBNUM,
            target_sesno: 42,
            data: None,
            target_time: None,
            model: Some(crate::data_interface::task_end::TaskModelOutcome {
                all_roots_ok: true,
                dead_roots: 0,
                catalogue_sessions: None,
                room_generation: Default::default(),
            }),
            model_base_sesno: Some(0),
        },
    )
    .await
    .expect("close model task while rooms are disabled");
    assert_eq!(model_tail.model_sesno, Some(42));
    assert_eq!(model_sesno_of(&db, BATCH_DBNUM).await, 42);
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);
    assert!(room_edges(&db).await.is_empty());
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "ready");

    // 重新打开只启用房间计算，不制造模型水位缺口；运维显式模型重建后才补历史边。
    {
        let _on = crate::options::RoomMembershipOverride::set(true);
        assert!(crate::options::room_membership());
    }
    let retried = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&rooms),
    )
    .await
    .expect("explicitly rebuild root after re-enable");
    assert!(retried.failed.is_empty(), "{:?}", retried.failed);
    assert_eq!(retried.room_edges, 1);
    assert_eq!(model_sesno_of(&db, BATCH_DBNUM).await, 42);
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()]
    );
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "ready");
}


/// 源码钉（ADR-073 D1 / D2 / W2，d-932）：房间归属在写库**之前**、按根算（[`room_stage`]，输入只有
/// 该根的内存投影与任务开工时冻住的计算器），算不出来的根在进组事务之前就剔掉；每根的边紧跟它
/// 自己的几何——一根按条数切成几块时跟着它的**末块**走，落在同一笔事务里，所以「这一根的模型行
/// 已提交、它的房间边稍后单独提交」这条路在源码里不存在。落库路径不回读库、不走整库房间算法
/// （`SUL_DB` / `query_room_insts` / `cal_room_refnos`）；两个生产调用方都在任务开工时冻一次
/// 计算器递进来。
#[test]
fn room_membership_is_computed_per_root_before_the_write_and_rides_the_same_transaction() {
    let source = include_str!("../../model_db_adapter.rs");
    let production = source
        .split(concat!("#[cfg(test)]\n", "mod tests"))
        .next()
        .expect("production half");
    // 调用方：房间关卡排在组事务之前，算不出来的根记失败、不进 `live`。
    let batched = production
        .split_once("async fn persist_roots_batched_unacked_impl(")
        .expect("batched persist exists")
        .1
        .split_once("struct GroupOutcome")
        .expect("group outcome follows")
        .0;
    let stage_at = batched
        .find("room_stage(group, rooms)")
        .expect("写库前先过房间关卡");
    let failed_at = batched
        .find("out.push_failure(root, PersistFailureKind::Blocked, error)")
        .expect("算不出来的根记失败");
    let group_call_at = batched
        .find("match persist_group(")
        .expect("过了关卡的根才逐根进事务");
    assert!(
        stage_at < failed_at && failed_at < group_call_at,
        "顺序：逐根算房间 → 算不出来的根剔出组 → 组事务"
    );
    // 根内：几何按条数切块渲好 → 边拼进这一根的末块 → 逐笔提交。回执**不落库**（ADR-079）：
    // 收尾段是空的，「这根成了」在全部笔提交之后进进程内账本（`accept_group_outcome`）。
    let group = production
        .split_once("async fn persist_group(")
        .expect("persist_group exists")
        .1
        .split_once("/// The WS router can retain a pending response until reconnection.")
        .expect("publication request helpers follow")
        .0;
    let render_at = group
        .find("render_record_chunks(&live.claimed, mode, &mut tube_slots)")
        .expect("几何段按条数切块渲染");
    let attach_at = group
        .find("sql.push_str(&live.room_statements)")
        .expect("房间边拼进这一根的末块");
    // 收尾段没有逐根的章要盖（ADR-079）；唯一的 epilogue 是调用方给的 F3 落库那一句（水位行上一格，不是逐根回执）。
    let pack_at = group
        .find("pack_publication_transactions(&prelude, &pieces, epilogue, touches_geometry)")
        .expect("装块：收尾段只有调用方给的 F3 落库那一句，没有逐根的章");
    assert!(
        !group.contains("pack_publication_transactions(&prelude, &pieces, \"\", "),
        "{group}"
    );
    // 提交走 `commit_publication_transaction`（整笔原子 + 冲突重试），钉它的调用处。
    let commit_at = group
        .find("commit_publication_transaction(db, statements")
        .expect("提交");
    assert!(
        render_at < attach_at && attach_at < pack_at && pack_at < commit_at,
        "顺序：渲几何 → 房间边 → 装块 → 提交"
    );
    assert!(
        !group.contains("type::thing('gen_root'") && !group.contains("receipt_body"),
        "persist_group 不再渲任何逐根回执行（ADR-079）"
    );
    let accept = production
        .split_once("fn accept_group_outcome(")
        .expect("accept_group_outcome exists")
        .1
        .split_once("\n}\n")
        .expect("accept end")
        .0;
    assert!(
        accept.contains("record_root_generated(root.share.root, &root.share.records, receipt)"),
        "提交之后逐根成败进进程内账本: {accept}"
    );
    // 装块纪律：删在第一笔、章在最后一笔。反过来就是「章盖了、行还没写完」，
    // 中途崩掉的那一根会被当成已发布，再也没人回来补。
    let packer = production
        .split_once("fn pack_publication_transactions(")
        .expect("packer exists")
        .1
        .split_once("\n}\n")
        .expect("packer end")
        .0;
    let prelude_at = packer
        .find("String::from(prelude)")
        .expect("prelude 起头第一笔");
    let epilogue_at = packer
        .find("current.push_str(epilogue)")
        .expect("epilogue 收尾最后一笔");
    assert!(
        prelude_at < epilogue_at,
        "整片删进第一笔、盖章进最后一笔，顺序不能对调"
    );
    // 房间关卡 + 落库路径：一句库不读，不走整间分支的算法。
    let stage = production
        .split_once("fn room_stage<'a>(")
        .expect("room_stage exists")
        .1
        .split_once("pub async fn persist_roots_batched(")
        .expect("batched persist follows")
        .0;
    for needle in ["SUL_DB", "query_room_insts(", "cal_room_refnos("] {
        for (name, span) in [
            ("room_stage", stage),
            ("batched", batched),
            ("group", group),
        ] {
            assert!(
                !span.contains(needle),
                "{name}: 落库路径不回读库、不走整库房间算法: {needle}"
            );
        }
    }
    // B/T4：回执带来的边先过三道闸（`carried_edges_for`：代号相等、构件集相等、带了），过了只渲染；
    // `calculate_for_root(` 只剩兑底那一臂，渲染仍是同一台 `render_root_room_edges`。
    assert!(
        stage.contains("carried_edges_for(")
            && stage.contains("RoomEdgeSource::Carried")
            && stage.contains("RoomEdgeSource::Recomputed"),
        "room_stage 先问回执带来的边，再兑底现算: {stage}"
    );
    assert_eq!(
        stage.matches("calculate_for_root(").count(),
        1,
        "现算只剩兑底那一臂: {stage}"
    );
    assert_eq!(
        stage.matches("render_root_room_edges(").count(),
        1,
        "带来的与现算的边都经同一台渲染器: {stage}"
    );
    let gate = production
        .split_once("fn carried_edges_for<")
        .expect("三道闸")
        .1
        .split_once("\n}\n")
        .expect("gate end")
        .0;
    assert!(
        gate.contains("carried.generation != resident_generation")
            && gate.contains("elements.len() != listed.len()"),
        "闸：代号相等、构件集相等（少一个多一个都不行）: {gate}"
    );
    // 生产调用方：dbnum 任务在开工时冻一次（`TaskRoomCalculator::freeze()`，一任务一台，B/T1）；
    // 没有任务语境的 process-store 发布仍按组冻一次（`frozen_room_calculator()`）。
    for (file, source, freeze) in [
        (
            "model_refresh.rs",
            include_str!("../../../data_interface/model_refresh.rs"),
            "frozen_room_calculator()",
        ),
        (
            "batch_worker.rs",
            concat!(
                include_str!("../../../data_interface/batch_worker/task_context.rs"),
                "\n",
                include_str!("../../../data_interface/batch_worker/failure_ledger.rs"),
                "\n",
                include_str!("../../../data_interface/batch_worker/runner.rs"),
                "\n",
                include_str!("../../../data_interface/batch_worker.rs"),
            ),
            "TaskRoomCalculator::freeze()",
        ),
    ] {
        let production = source
            .split(concat!("#[cfg(test)]\n", "mod tests"))
            .next()
            .expect("production half");
        assert!(
            production.contains(freeze),
            "{file}: 生产调用方要在任务开工时冻一次房间计算器（{freeze}）"
        );
    }
}


/// 按根对账的两边必须**同一个口径**：库那边是 `anc CONTAINS <根>`，存储那边是
/// `records_of_root`（同一张祖先索引）。嵌套生成根 D 的行既挂在 D 下也挂在祖先根 A 下，
/// 所以两边只要有一边收窄成「只算直属这一根的」，另一边就会把对方名下的行当孤儿删掉。
///
/// 这条按两个方向各落一次：落 A 不许删 D 名下的行，落 D 也不许删 A 名下别处的行；
/// 真孤儿（库里有、投影里没有）照删。
///
/// 今天不咬人靠的是两个互不相干的事实（祖先链是全库的、生成是整棵子树的，见
/// `docs/specs/core3d-partial-update-conformance.md` §8），任一条被「优化」掉就开始
/// 静默删行——那时红的就是这一条。
#[tokio::test]
async fn reconciling_an_ancestor_root_does_not_delete_a_nested_roots_rows() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let ancestor_root = RefNo::new(24383, 1);

    let orphan = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element {
            refno: "24383/9999".into(),
        },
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
    persist_root_on(target, &store, ancestor_root)
        .await
        .expect("persist ancestor");
    assert_eq!(count(&db, "inst_relate").await, 3);

    // 只有真孤儿被对账掉：祖先根这一轮的投影里没有它了。
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec![orphan.record_id.clone()],
            receipt: Some(test_receipt(ancestor_root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    let rows = persist_root_on(target, &store, ancestor_root)
        .await
        .expect("persist ancestor");
    assert_eq!(rows.removed, 1, "只有真孤儿进 removals");
    assert_eq!(count(&db, "inst_relate").await, 2, "嵌套根名下的行还在");

    // 反过来落嵌套根：它的投影只覆盖自己名下那一件，别处的行一样不许动。
    let rows = persist_root_on(target, &store, NESTED_ROOT)
        .await
        .expect("persist nested");
    assert_eq!(rows.upserted, 1);
    assert_eq!(rows.removed, 0);
    assert_eq!(count(&db, "inst_relate").await, 2);
}


/// R22/R23 testbed gate: exercise reconciliation through the websocket
/// client against the dedicated RocksDB server, inside a disposable DB.
#[tokio::test]
#[ignore = "manual testbed: writes only a disposable DB on ws://127.0.0.1:8019"]
async fn live_testbed_complete_projection_reclaims_only_the_absent_primitive()
-> anyhow::Result<()> {
    use surrealdb::opt::auth::Root;

    let endpoint =
        std::env::var("AIOS_TESTBED_WS").unwrap_or_else(|_| "ws://127.0.0.1:8019".to_string());
    let db = surrealdb::engine::any::connect(endpoint).await?;
    db.signin(Root {
        username: "root",
        password: "root",
    })
    .await?;
    let database = format!("r22_{}_{}", std::process::id(), rand::random::<u32>());
    db.use_ns("core3d_conformance").use_db(&database).await?;

    let result: anyhow::Result<()> = async {
        seed_pe(&db).await;
        let root = RefNo::new(24383, 1);
        let mut orphan = canonical_record();
        orphan.record_id = "24383_9999".into();
        orphan.geometry_id = GeometryId::Element {
            refno: "24383/9999".into(),
        };
        orphan.source_refno = RefNo::new(24383, 9999);
        orphan.ancestors = vec![packed_refno(orphan.source_refno), packed_refno(root)];
        let retained = vec![baked_record(), nested_root_record()];

        let full = ModelMemoryStore::default();
        full.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: retained
                    .iter()
                    .cloned()
                    .chain(std::iter::once(orphan.clone()))
                    .collect(),
                receipt: Some(test_receipt(root, 3)),
                ..ProjectionCommit::default()
            }],
        );
        let target = PersistTarget::new(&db, PersistMedium::RocksDb);
        persist_root_on(target, &full, root).await?;
        anyhow::ensure!(
            count(&db, "inst_info").await == 1,
            "orphan fixture was not published"
        );

        let partial = ModelMemoryStore::default();
        partial.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: retained.clone(),
                ..ProjectionCommit::default()
            }],
        );
        let unreceipted = persist_root_on(target, &partial, root).await?;
        anyhow::ensure!(
            unreceipted.removed == 0,
            "unreceipted projection deleted rows"
        );
        anyhow::ensure!(
            count(&db, "inst_info").await == 1,
            "R23 guard did not preserve the absent primitive"
        );

        let complete = ModelMemoryStore::default();
        complete.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: retained,
                receipt: Some(test_receipt(root, 2)),
                ..ProjectionCommit::default()
            }],
        );
        let reconciled = persist_root_on(target, &complete, root).await?;
        anyhow::ensure!(
            reconciled.removed == 1,
            "expected exactly one reclaimed primitive"
        );
        for table in ["inst_info", "inst_relate", "aabb", "trans", "inst_geo"] {
            anyhow::ensure!(
                count_record(&db, table, "24383_9999").await == 0,
                "deleted primitive record survived in {table}"
            );
        }
        let mut response = db
            .query(
                "RETURN array::len((SELECT VALUE id FROM geo_relate \
                 WHERE in=type::thing('inst_info','24383_9999')));",
            )
            .await?
            .check()?;
        let orphan_edges = response.take::<Option<i64>>(0)?.unwrap_or_default();
        anyhow::ensure!(orphan_edges == 0, "orphan geometry edge survived");
        anyhow::ensure!(
            count(&db, "inst_relate").await == 2,
            "retained rows changed"
        );
        Ok(())
    }
    .await;

    let cleanup = db
        .query(format!("REMOVE DATABASE `{database}`;"))
        .await
        .and_then(|response| response.check())
        .map(|_| ());
    result.and(cleanup.map_err(Into::into))
}


#[tokio::test]
async fn memory_model_publication_does_not_require_or_copy_attributes() {
    let db = surreal_mem().await;
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), other_canonical_record()],
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        RefNo::new(24383, 1),
    )
    .await
    .expect("publish model into an empty memory database");
    assert_eq!(count(&db, "inst_relate").await, 2);
    assert_eq!(count(&db, "pe").await, 0);
    assert_eq!(count(&db, "ATT_EQUI").await, 0);
    assert_eq!(count(&db, "ATT_UDA").await, 0);
    assert_eq!(count(&db, "pe_owner").await, 0);
}


/// `pe_ptset` 行随整根替换进镜像 spool，先按根清再逐件 UPSERT；内存里没有这根的点集条目时一句都不碰
/// （从库里恢复的视图重放到镜像，不许把镜像上的行删光）；根的墓碑把行一起带走。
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
    assert!(
        !sql.contains("pe_ptset"),
        "没带点集的根不动镜像上的 pe_ptset 行: {sql}"
    );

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
    let clear = sql
        .find("DELETE (SELECT VALUE id FROM pe_ptset WHERE root = pe:⟨24383_1⟩);")
        .expect("按根清旧行");
    let upsert = sql
        .find("UPSERT pe_ptset:⟨24383_500⟩ CONTENT { pe: pe:⟨24383_500⟩, root: pe:⟨24383_1⟩, dbnum: 7999, noun: 'FTUB'")
        .expect("成员一行");
    assert!(clear < upsert, "先清后写: {sql}");
    assert!(
        sql.contains(&format!(
            "sesno: 42, generator: {}, reason: NONE",
            e3d_model::PTSET_EVAL_VERSION
        )),
        "{sql}"
    );
    assert!(
        !sql.contains("storage_version"),
        "行上不该再有版本号（那是整库一条记录）: {sql}"
    );
    assert!(!sql.contains("DELETE pe_ptset WHERE"), "不写谓词删: {sql}");

    let tombstone = render_spooled_scope_deletion(root, &[root], &[]);
    assert!(
        tombstone.contains("DELETE (SELECT VALUE id FROM pe_ptset WHERE root = pe:⟨24383_1⟩);")
    );
}


/// 落库：`pe_ptset` 行与模型行同一次发布落下，`gy_common.surql`（含建表 / 索引）原文灌进内存库后长度函数就能算；
/// 没有点的 ATTA 也有行（`reason`）；再发一次少一件，旧行按根清掉不留孤儿。逻根路与合块路两条都走。
#[tokio::test]
async fn pe_ptset_rows_land_with_the_publication_and_feed_the_length_functions() {
    let db = surreal_mem().await;
    db.query(
        aios_core::function::embedded_script("gy_common.surql")
            .expect("aios_core 内置了 gy_common.surql"),
    )
        .await
        .expect("gy_common.surql");
    seed_pe(&db).await;
    db.query(
        "UPDATE pe:⟨24383_500⟩ SET noun = 'FTUB', refno = refno:⟨24383_500⟩, dbnum = 7999; \
         CREATE refno:⟨24383_500⟩ SET ARRI = 1, LEAV = 2; \
         UPDATE pe:⟨24383_600⟩ SET noun = 'ATTA', refno = refno:⟨24383_600⟩, dbnum = 7999; \
         CREATE refno:⟨24383_600⟩ SET ARRI = 1, LEAV = 2;",
    )
    .await
    .expect("seed members")
    .check()
    .expect("seed member statements");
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
                persist_roots_batched_unacked(target, &store, root.dbno(), &[root], None)
                    .await
                    .expect("batched persist");
            assert!(report.failed.is_empty(), "{:?}", report.failed);
        } else {
            persist_root_on(target, &store, root)
                .await
                .expect("persist");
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
            .await
            .expect("query")
            .check()
            .expect("query statements");
        let length: Option<f64> = response.take(0).expect("len");
        assert!(
            (length.expect("length") - 2000.0).abs() < 1e-9,
            "batched={batched}"
        );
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

        // 再发一次，ATTA 没了：旧行按根清掉。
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
                persist_roots_batched_unacked(target, &store, root.dbno(), &[root], None)
                    .await
                    .expect("batched persist");
            assert!(report.failed.is_empty(), "{:?}", report.failed);
        } else {
            persist_root_on(target, &store, root)
                .await
                .expect("persist");
        }
        assert_eq!(count(&db, "pe_ptset").await, 1, "batched={batched}");
        assert_eq!(count_record(&db, "pe_ptset", "24383_600").await, 0);

        // 没带点集的重盖章（`cached_root_commit` 那种）不动行。
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                receipt: Some(test_receipt(root, 1)),
                ..ProjectionCommit::default()
            }],
        );
        persist_root_on(target, &store, root)
            .await
            .expect("persist");
        assert_eq!(count(&db, "pe_ptset").await, 1, "batched={batched}");

        db.query("DELETE pe_ptset;")
            .await
            .expect("reset")
            .check()
            .expect("reset statement");
    }
}


/// C3-1 / 核对表 R22：缺失图元回收——完整投影重画后，模型表里不得残留
/// 被删图元的行。
///
/// 回执盖章的那一次持久化就是重画：回执声明的几何全集之外、上一轮还挂在
/// 根下的行被整片清掉。反向对照（无回执的部分投影**不得**清）由
/// `an_unreceipted_partial_projection_does_not_delete_nested_root_rows` 钉住，
/// 这里不再重复。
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
    persist_root_on(target, &full, root)
        .await
        .expect("initial persist");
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
    persist_root_on(target, &redrawn, root)
        .await
        .expect("redraw persist");
    assert_eq!(
        count(&db, "inst_relate").await,
        1,
        "回执声明的全集之外不得残留上一轮的行"
    );
    assert_eq!(count_record(&db, "inst_relate", "24383_73948").await, 1);
    assert_eq!(count_record(&db, "inst_relate", "24383_600").await, 0);
}


/// C3-2 / 核对表 R10：块内成员清理——后代根先单独画，祖先根再重画后，
/// 该后代名下**只剩一份行**（按 id 幂等重写，不复制、不残留）。
#[tokio::test]
async fn member_of_changed_significant_leaves_exactly_one_row() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let descendant = NESTED_ROOT;
    let ancestor = RefNo::new(24383, 1);
    let target = PersistTarget::new(&db, PersistMedium::Mem);

    // 先单独重画后代根（嵌套显著根自己排的工作项）：它名下那件先落一份行。
    let own = ModelMemoryStore::default();
    own.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![nested_root_record()],
            receipt: Some(test_receipt(descendant, 1)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &own, descendant)
        .await
        .expect("persist descendant root");
    assert_eq!(count_record(&db, "inst_relate", "24383_600").await, 1);

    // 再重画祖先根：它的投影覆盖整棵子树，包括嵌套根名下那一件。
    let redrawn = ModelMemoryStore::default();
    redrawn.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), nested_root_record()],
            receipt: Some(test_receipt(ancestor, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &redrawn, ancestor)
        .await
        .expect("persist ancestor root");

    assert_eq!(
        count_record(&db, "inst_relate", "24383_600").await,
        1,
        "祖先重画后嵌套根名下成员不得复制出第二份行"
    );
    assert_eq!(count(&db, "inst_relate").await, 2);
}


/// C3-3 / 核对表 R25：擦除分两条路径——元素（块）行与图元行互不误删。
///
/// core 用两个 `EraseModel` 重载按 significant 位分派；我方对应物是
/// 「记录的全部表示」（`geo_relate` / `inst_info` / `inst_relate` / `aabb` /
/// `trans`，按记录 id 删）与「共享图元行」（`inst_geo`，按 mesh 内容寻址、
/// 只增不删、留给可达性 GC）。块级擦除不得顺走 `inst_geo`——同一 mesh
/// 可能正被别的元素指着；按 id 的擦除也不得碰邻居记录的行；管身的
/// `tubi_relate` 走第三条分支重置的路，同样不在其中。
#[tokio::test]
async fn block_rows_and_primitive_rows_are_erased_independently() {
    let db = surreal_mem().await;
    let gone = canonical_record();
    let shared = other_canonical_record();
    let keeper = tube_record(0, TUBE_A);
    db.query(
        render_records(
            &[gone.clone(), shared.clone(), keeper.clone()],
            WriteMode::Initial,
        )
        .expect("render records"),
    )
    .await
    .expect("seed records")
    .check()
    .expect("seed records sql");
    // 管身走 `tubi_relate`/`inst_tubi` 那条路，不写 `inst_relate`。
    assert_eq!(count(&db, "inst_relate").await, 2);
    let inst_geo_before = count(&db, "inst_geo").await;
    let geo_relate_before = count(&db, "geo_relate").await;
    let tubi_before = count(&db, "tubi_relate").await;
    assert!(inst_geo_before >= 1 && tubi_before >= 1);

    // 块级擦除路径：`gone` 的记录 id 被点名删除。
    db.query(render_removals(&[gone.record_id.clone()]))
        .await
        .expect("removals")
        .check()
        .expect("removals sql");
    assert_eq!(count_record(&db, "inst_relate", &gone.record_id).await, 0);
    assert_eq!(
        count(&db, "geo_relate").await,
        geo_relate_before - 1,
        "被删记录的 geo_relate 边随它走，邻居的留下"
    );
    assert_eq!(
        count_record(&db, "inst_relate", &shared.record_id).await,
        1,
        "共享同一 mesh 的邻居记录不得被误删"
    );
    assert_eq!(
        count(&db, "inst_geo").await,
        inst_geo_before,
        "inst_geo 不在元素擦除路径上——共享图元行只增不删"
    );
    assert_eq!(
        count(&db, "tubi_relate").await,
        tubi_before,
        "管身行不归记录级擦除管"
    );

    // 连邻居也删掉：共享图元行照样在——它不归这条路径管，由可达性 GC 收。
    db.query(render_removals(&[shared.record_id.clone()]))
        .await
        .expect("removals 2")
        .check()
        .expect("removals 2 sql");
    assert_eq!(
        count(&db, "inst_relate").await,
        0,
        "两条元素记录都清完后 inst_relate 必须干净"
    );
    assert_eq!(
        count(&db, "inst_geo").await,
        inst_geo_before,
        "最后一个引用者被删也不许顺走共享图元行"
    );
}


#[tokio::test]
async fn bracketed_roots_cleanup_predicates_are_planned_through_indexes() {
    let db = surreal_mem().await;
    db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
        .await
        .unwrap()
        .check()
        .unwrap();

    let sql = render_spooled_roots_cleanup(&[
        RefNo::new(7997, 1),
        RefNo::new(7997, 2),
        RefNo::new(7997, 3),
    ]);
    assert!(
        !sql.contains(" OR "),
        "多根作用域同样不许用 OR 退回全表扫: {sql}"
    );
    let top_selects = sql
        .lines()
        .map(str::trim)
        .filter_map(|line| {
            let line = line.trim_end_matches(';');
            if let Some((_, select)) = line.split_once(" = SELECT ") {
                Some(format!("SELECT {select}"))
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
        } else {
            format!("{select} EXPLAIN FULL;")
        };
        let take_idx = usize::from(select.contains("$mirror_owners") || select.contains("$mirror_infos"));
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
    let (r1, r2, r3, keep) = (
        RefNo::new(7997, 10),
        RefNo::new(7997, 20),
        RefNo::new(7997, 30),
        RefNo::new(7997, 99),
    );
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
