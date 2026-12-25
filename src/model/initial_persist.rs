//! 初始化直写的模型侧渲染（ADR-077 D4 / D5）：一片切片 → 逐根 SQL → 按写入预算装成若干笔事务文本。
//! 这里是纯函数：不碰库、不碰 `ModelMemoryStore`、不登记 write-behind。产物是给落盘写者
//! （`runtime_exec::persist_writer`）的事务文本，加上提交成功后进空间树要用的盒子。
//! 见 `dbnum_initialize::clear_model_face_before_initial`）+ 这一根的两张房间边（`room_stage` 的
//! 同一套算法，输入只有内存记录与任务开工冻住的计算器）。**没有回执行**（ADR-079：`gen_root` 退役）：

use aios_core::RefnoEnum;
use aios_core::accel_tree::acceleration_tree::RStarBoundingBox;
use e3d_io::refno::RefNo;

use crate::model::db_adapter::{
    PUBLICATION_STATEMENT_HARD_CAP, WriteMode, collect_spatial_index_update,
    publication_transaction, render_published_records, render_root_auxiliary_sql,
};
use crate::model::memory_store::{ProjectionCommit, RootReceipt};
use crate::room::model::{MemoryRoomCalculator, ElementRoomEdge, RoomInput, merge_root_edges};
use std::collections::{BTreeMap, BTreeSet};

/// 仅在一次从空库开始的初始化内保留最强边，避免跨切片的最后一次写入吞掉前面的摆放。
#[derive(Default)]
pub(crate) struct InitialRoomEdges(BTreeMap<RefnoEnum, Vec<ElementRoomEdge>>);


/// 一根渲好的份：几何行 + 房间边（`;\n` 收尾，不含事务包装）与回执（只作校验与账，不落库）。
pub(crate) struct RenderedRoot {
    pub root: RefNo,
    body: String,
    /// 这一根的回执：装笔时它的 `source_sesno` 随根名单进账（初始化收尾据此记账本）。
    pub receipt: RootReceipt,
    pub records: usize,
    pub room_edges: usize,
    /// 这一根随几何同笔写的 `pe_ptset` 行数（每个路由成员 / NOZZ 一行，没点的也算）。
    pub ptset_rows: usize,
    /// 这一根的空间树条目（世界盒，隐式管身不进树）。
    pub tree_boxes: Vec<RStarBoundingBox>,
    /// 这一根写了几何的来源元素（隐式管身不算）——树收敛的 `refreshed` 名单。
    pub refreshed: Vec<RefnoEnum>,
}

impl RenderedRoot {
    /// 装笔时的体量估计：几何行 + 房间边。
    fn estimated_bytes(&self) -> usize { self.body.len() }
}

/// 一笔要交给模型 lane 的事务：文本已经包好 `BEGIN … COMMIT`。
pub(crate) struct InitialTransaction {
    pub dbnum: u32,
    pub sql: String,
    /// 这一笔装的根，与各自回执的源会话号（提交成功后进程内账本记 `Generated` 用，ADR-079）。
    pub roots: Vec<RefNo>,
    pub root_sesnos: Vec<(RefNo, u32)>,
    pub records: usize,
    pub room_edges: usize,
    /// 这一笔装的 `pe_ptset` 行数（观测用）。
    pub ptset_rows: usize,
    pub tree_boxes: Vec<RStarBoundingBox>,
    pub refreshed: Vec<RefnoEnum>,
}

impl InitialTransaction {
    /// 给写者失败样例用的标签（ADR-077 D2：写者不认识根，根名单只在标签里）。
    pub(crate) fn label(&self) -> String {
        format!(
            "model slice dbnum={} roots=[{}]",
            self.dbnum,
            self.roots
                .iter()
                .map(|root| format!("{}/{}", root.word0, root.word1))
                .collect::<Vec<_>>()
                .join(",")
        )
    }
}

/// 一片渲完的产物：若干笔事务 + 渲不出来的根（死信）。
#[derive(Default)]
pub(crate) struct RenderedSlice { pub transactions: Vec<InitialTransaction>, pub dead_letters: Vec<(RefNo, String)>, }

/// 渲一根。`Err` = 这一根是死信（渲染期问题：房间算不出、单条记录 / 整根超 cap、`removals` 非空）。
pub(crate) fn render_root(
    root: RefNo,
    commit: &ProjectionCommit,
    rooms: Option<&MemoryRoomCalculator>,
    cap: usize,
) -> Result<RenderedRoot, String> {
    render_root_with_history(root, commit, rooms, cap, &mut InitialRoomEdges::default())
}

fn render_root_with_history(
    root: RefNo,
    commit: &ProjectionCommit,
    rooms: Option<&MemoryRoomCalculator>,
    cap: usize,
    history: &mut InitialRoomEdges,
) -> Result<RenderedRoot, String> {
    if !commit.removals.is_empty() {
        return Err(format!(
            "initialization commit of root {root} carries {} removal(s); a fresh dbnum has nothing to remove",
            commit.removals.len()
        ));
    }
    let (receipt_root, receipt) = commit
        .receipt
        .as_ref()
        .ok_or_else(|| format!("initialization commit of root {root} carries no receipt"))?;
    if *receipt_root != root {
        return Err(format!("initialization commit of root {root} carries a receipt for {receipt_root}"));
    }
    let records = &commit.upserts;
    let records_probe = crate::bench_probe::span("init.render.records");
    let mut body = if records.is_empty() {
        String::new()
    } else {
        render_published_records(records, WriteMode::Initial, Some(receipt))
            .map_err(|error| format!("render root {root}: {error:#}"))?
    };
    drop(records_probe);
    // 房间关卡（ADR-073 D1 / D2）：算不出来 = 该根死信，同片其余根照常。
    let (edges, room_sql) = match rooms {
        Some(calculator) if !records.is_empty() => {
            let calculate_probe = crate::bench_probe::span("init.render.room_calculate");
            let edges = calculator.calculate_for_root(records).map_err(|error| {
                format!("room membership of root {root} could not be computed: {error:#}")
            })?;
            drop(calculate_probe);
            let _edges_probe = crate::bench_probe::span("init.render.room_edges");
            let touched: BTreeSet<_> = records.iter().map(RoomInput::element).collect();
            let previous = touched.iter().filter_map(|id| history.0.get(id)).flatten().cloned();
            let merged = merge_root_edges(edges.into_iter().chain(previous));
            let sql = calculator.render_root_room_edges(records, &merged);
            (merged, sql)
        }
        _ => (Vec::new(), String::new()),
    };
    let aux = render_root_auxiliary_sql(
        root,
        Some(receipt.source_sesno),
        &room_sql,
        commit.point_sets.as_deref(),
        commit.lines.as_deref(),
    );
    body.push_str(&aux.sql);
    let spatial = collect_spatial_index_update(records);
    let rendered = RenderedRoot {
        root,
        body,
        receipt: receipt.clone(),
        records: records.len(),
        room_edges: edges.len(),
        ptset_rows: aux.ptset_rows,
        tree_boxes: spatial.tree_boxes,
        refreshed: spatial.refreshed,
    };
    let bytes = rendered.estimated_bytes();
    if bytes > cap {
        return Err(format!("root {root} renders to {bytes} bytes, over the {cap} byte transaction cap"));
    }
    // 未通过体量检查的根不能贡献给后续根。
    for edge in &edges {
        history.0.remove(&edge.member.refno);
    }
    for edge in edges {
        history.0.entry(edge.member.refno).or_default().push(edge);
    }
    Ok(rendered)
}

/// 渲一片：逐根渲、按 `cap` 贪心装笔。空的根（零几何、有回执）照样进笔——它要随这一笔的
pub(crate) fn render_slice(
    dbnum: u32,
    commits: &[(RefNo, ProjectionCommit)],
    rooms: Option<&MemoryRoomCalculator>,
    cap: usize,
) -> RenderedSlice {
    render_slice_with_history(dbnum, commits, rooms, cap, &mut InitialRoomEdges::default())
}

pub(crate) fn render_slice_with_history(
    dbnum: u32,
    commits: &[(RefNo, ProjectionCommit)],
    rooms: Option<&MemoryRoomCalculator>,
    cap: usize,
    history: &mut InitialRoomEdges,
) -> RenderedSlice {
    let mut slice = RenderedSlice::default();
    let mut rendered = Vec::with_capacity(commits.len());
    for (root, commit) in commits {
        match render_root_with_history(*root, commit, rooms, cap, history) {
            Ok(root) => rendered.push(root),
            Err(reason) => slice.dead_letters.push((*root, reason)),
        }
    }
    slice.transactions = pack_transactions(dbnum, rendered, cap);
    slice
}

/// 默认上限就是那 8 MiB 硬顶。
pub(crate) fn default_transaction_cap() -> usize { PUBLICATION_STATEMENT_HARD_CAP }

// AMS 1112 的多根合笔会长时间占用共享连接，连续挡住 ADR-104 探活。
// 此处只限制多根 SQL 的合笔目标，单根仍原子提交并服从原有 8 MiB 硬上限。
const INITIAL_PACK_BYTES: usize = 1024 * 1024;

/// 保持输入顺序，按完整根切分，不降低生成侧并发。
fn pack_transactions(dbnum: u32, roots: Vec<RenderedRoot>, cap: usize) -> Vec<InitialTransaction> {
    let target = cap.min(INITIAL_PACK_BYTES);
    let mut transactions = Vec::new();
    let mut current: Vec<RenderedRoot> = Vec::new();
    let mut current_bytes = 0usize;
    for root in roots {
        let bytes = root.estimated_bytes();
        if !current.is_empty() && current_bytes.saturating_add(bytes) > target {
            transactions.push(seal(dbnum, std::mem::take(&mut current)));
            current_bytes = 0;
        }
        current_bytes += bytes;
        current.push(root);
    }
    if !current.is_empty() {
        transactions.push(seal(dbnum, current));
    }
    transactions
}

/// 一笔：各根的几何行 + 房间边 → `spatial_epoch` +1 → 包上事务。
/// 没有回执行（ADR-079）：一笔原子，行要么全落要么全不落；「这一笔成了」由写者回执说，成了才把
/// 根名单记进账本。`spatial_epoch` 每笔 +1（ADR-071 D9：凡改变树应有内容的已提交变更都在同一事务里 +1）。
fn seal(dbnum: u32, roots: Vec<RenderedRoot>) -> InitialTransaction {
    let mut bodies = String::new();
    let mut transaction = InitialTransaction {
        dbnum,
        sql: String::new(),
        roots: Vec::with_capacity(roots.len()),
        root_sesnos: Vec::with_capacity(roots.len()),
        records: 0,
        room_edges: 0,
        ptset_rows: 0,
        tree_boxes: Vec::new(),
        refreshed: Vec::new(),
    };
    for root in roots {
        bodies.push_str(&root.body);
        transaction.roots.push(root.root);
        transaction.root_sesnos.push((root.root, root.receipt.source_sesno));
        transaction.records += root.records;
        transaction.room_edges += root.room_edges;
        transaction.ptset_rows += root.ptset_rows;
        transaction.tree_boxes.extend(root.tree_boxes);
        transaction.refreshed.extend(root.refreshed);
    }
    let mut statements = bodies;
    statements.push_str(&crate::spatial::aabb_tree::render_spatial_epoch_bump());
    statements.push('\n');
    transaction.sql = publication_transaction(&statements);
    transaction
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::memory_store::{ CommitScope, ProjectedGeometry, ProjectedShape, packed_refno, };
    use e3d_model::GeometryId;
    use glam::DMat4;
    use surrealdb::{Surreal, engine::any::Any};

    const ROOT: RefNo = RefNo::new(24383, 73948);
    const OTHER: RefNo = RefNo::new(24383, 80000);

    fn record(root: RefNo, ordinal: u32) -> ProjectedGeometry {
        let refno = RefNo::new(root.word0, root.word1 + ordinal);
        ProjectedGeometry {
            record_id: format!("{}_{}", refno.word0, refno.word1),
            geometry_id: GeometryId::Element { refno: format!("{}/{}", refno.word0, refno.word1), },
            source_refno: refno,
            dbnum: 7997,
            source_sesno: 42,
            noun: "EQUI".into(),
            mesh_id: format!("e3d_baked_v2_{ordinal:08x}"),
            world_transform: DMat4::IDENTITY,
            world_bounds: [[0.0, 0.0, 0.0], [1.0, 2.0, 3.0]],
            ancestors: vec![packed_refno(refno), packed_refno(root), packed_refno(RefNo::new(24383, 1)),],
            shape: ProjectedShape::Baked,
            tube: None,
        }
    }

    fn commit(root: RefNo, records: usize) -> ProjectionCommit {
        let upserts = (0..records as u32)
            .map(|n| record(root, n))
            .collect::<Vec<_>>();
        ProjectionCommit {
            tube_branch_resets: Vec::new(),
            removals: Vec::new(),
            point_sets: None,
            receipt: Some((
                root,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: format!("test-{records}"),
                    geometry_count: records,
                    published_line_count: 0,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            upserts,
            scope: CommitScope::WholeRoot,
            panel_signature: None,
            lines: None,
            line_removals: Vec::new(),
            line_upserts: Vec::new(),
        }
    }

    #[test]
    fn initial_transactions_split_heavy_roots_without_changing_the_generation_group() {
        let roots = (0..16).map(|i| {
            let id = RefNo::new(24383, 90000 + i);
            let mut rendered = render_root(id, &commit(id, 1), None, default_transaction_cap()).unwrap();
            rendered.body = "x".repeat(256 * 1024);
            rendered
        }).collect();
        let packed = pack_transactions(7997, roots, default_transaction_cap());
        assert_eq!(packed.iter().map(|tx| tx.roots.len()).collect::<Vec<_>>(), vec![4, 4, 4, 4]);
        assert_eq!(packed.iter().flat_map(|tx| tx.roots.iter().map(|r| r.word1)).collect::<Vec<_>>(),
                   (90000..90016).collect::<Vec<_>>());
        assert_eq!(packed.iter().map(|tx| tx.records).sum::<usize>(), 16);
    }

    #[test]
    fn initial_transactions_allow_a_large_indivisible_root_and_coalesce_small_roots() {
        let rows = [1024, 1024, 1400000, 1024, 1024];
        let roots = rows.into_iter().enumerate().map(|(i, n)| {
            let id = RefNo::new(24383, 90000 + i as u32);
            let mut rendered = render_root(id, &commit(id, 1), None, default_transaction_cap()).unwrap();
            rendered.body = "x".repeat(n);
            rendered
        }).collect();
        let packed = pack_transactions(7997, roots, default_transaction_cap());
        assert_eq!(packed.iter().map(|tx| tx.roots.len()).collect::<Vec<_>>(), vec![2, 1, 2]);
        assert_eq!(packed[1].root_sesnos, [(RefNo::new(24383, 90002), 42)]);
        assert_eq!(packed.iter().map(|tx| tx.records).sum::<usize>(), rows.len());
    }

    async fn database(label: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("model_initial_persist").use_db(label).await.unwrap();
        db
    }

    #[derive(serde::Deserialize)]
    struct Count {
        n: i64,
    }

    async fn count(db: &Surreal<Any>, sql: &str) -> i64 {
        let rows: Vec<Count> = db.query(sql).await.unwrap().check().unwrap().take(0).unwrap();
        rows.first().map(|row| row.n).unwrap_or(0)
    }

    #[tokio::test]
    async fn initial_slices_preserve_shared_placements_in_both_orders() {
        use crate::room::model::{RoomPanelMap, RoomPanels, box_mesh_for_test};
        use glam::{Mat4, Vec3};
        let panels = [RefnoEnum::from("7000_1"), RefnoEnum::from("7000_2")];
        let mut map = RoomPanelMap::default();
        let meshes = panels.iter().enumerate().map(|(i, &panel)| {
            map.all_panels.insert(panel);
            map.rooms.push(RoomPanels {
                room: RefnoEnum::from(format!("7000_{}", i + 10).as_str()),
                room_num: format!("R{}", i + 1),
                panels: vec![panel],
            });
            let lo = 1000. * i as f32;
            (panel, box_mesh_for_test(Vec3::new(lo, 0., 0.), Vec3::new(lo + 1000., 1000., 1000.)), Mat4::IDENTITY)
        }).collect::<Vec<_>>();
        let rooms = MemoryRoomCalculator::from_memory_panels(map, meshes).unwrap();
        for reverse in [false, true] {
            let db = database("shared_slices").await;
            let mut history = InitialRoomEdges::default();
            let mut writes = [(ROOT, 100.), (OTHER, 1200.)];
            if reverse { writes.reverse(); }
            for (root, x) in writes {
                let mut projection = commit(root, 1);
                let r = &mut projection.upserts[0];
                r.source_refno = ROOT;
                r.world_bounds = [[x, 100., 100.], [x + 10., 110., 110.]];
                let slice = render_slice_with_history(7997, &[(root, projection)], Some(&rooms), default_transaction_cap(), &mut history);
                assert!(slice.dead_letters.is_empty(), "{:?}", slice.dead_letters);
                for transaction in slice.transactions {
                    db.query(transaction.sql).await.unwrap().check().unwrap();
                }
            }
            let mut result: Vec<String> = db.query("SELECT VALUE room_num FROM room_relate;")
                .await.unwrap().check().unwrap().take(0).unwrap();
            result.sort();
            assert_eq!(result, ["R1", "R2"]);
        }
    }

    /// ADR-077 D5 (a) / ADR-079：空库上发一根，行落了；库里**没有**逐根回执行（`gen_root` 退役），
    #[tokio::test]
    async fn one_root_on_an_empty_database_lands_rows_and_carries_its_root_for_the_ledger() {
        let db = database("one_root").await;
        let slice = render_slice(7997, &[(ROOT, commit(ROOT, 3))], None, default_transaction_cap());
        assert!(slice.dead_letters.is_empty(), "{:?}", slice.dead_letters);
        assert_eq!(slice.transactions.len(), 1);
        let tx = &slice.transactions[0];
        assert_eq!(tx.roots, vec![ROOT]);
        assert_eq!(tx.root_sesnos, vec![(ROOT, 42)]);
        assert_eq!(tx.records, 3);
        assert_eq!(tx.tree_boxes.len(), 3);
        assert_eq!(tx.refreshed.len(), 3);
        assert!(tx.label().contains("roots=[24383/73948]"), "{}", tx.label());
        assert!(tx.sql.starts_with("BEGIN TRANSACTION;"), "{}", tx.sql);
        assert!(!tx.sql.contains("DELETE"), "初始化不删：{}", tx.sql);
        assert!(!tx.sql.contains("gen_root"), "回执不落库（ADR-079）：{}", tx.sql);
        db.query(tx.sql.clone()).await.unwrap().check().unwrap();
        assert_eq!(count(&db, "SELECT count() AS n FROM inst_relate GROUP ALL;").await, 3);
        #[derive(serde::Deserialize)]
        struct Epoch {
            value: u64,
        }
        let epoch: Vec<Epoch> = db.query("SELECT `value` FROM spatial_epoch:current;").await.unwrap().take(0).unwrap();
        assert_eq!(epoch[0].value, 1, "每笔 +1");
    }

    /// ptset 分表（W2）：初始化直写这条路也把根的 `pe_ptset` 行装进同一笔——整库初始化走的是这里而不是 write-behind，
    /// 漏了这一条，刚初始化完的库一行 P 点都没有（2026-10-27 在 8000 的临时库上实测到的形状）。没带点集的提交不写。
    #[tokio::test]
    async fn point_sets_land_in_the_same_initialization_transaction_as_the_geometry() {
        use crate::model::ptset_rows::{ProjectedPoint, ProjectedPointSet};
        let db = database("ptset").await;
        let mut with_points = commit(ROOT, 1);
        with_points.point_sets = Some(vec![ProjectedPointSet {
            root: ROOT,
            refno: RefNo::new(ROOT.word0, ROOT.word1 + 7),
            noun: "ELBO".into(),
            points: vec![ProjectedPoint {
                number: 1,
                noun: "PTAX".into(),
                pt: [0.0, 0.0, 0.0],
                dir: [0.0, 0.0, -1.0],
                bore: Some(100.0),
            }],
            unresolved: Vec::new(),
            reason: None,
        }]);
        let slice = render_slice(7997, &[(ROOT, with_points), (OTHER, commit(OTHER, 1))], None, default_transaction_cap());
        assert!(slice.dead_letters.is_empty(), "{:?}", slice.dead_letters);
        assert_eq!(slice.transactions.len(), 1);
        let tx = &slice.transactions[0];
        assert_eq!(tx.ptset_rows, 1);
        assert!(
            tx.sql.contains("UPSERT pe_ptset:⟨24383_73955⟩ CONTENT { pe: pe:⟨24383_73955⟩, root: pe:⟨24383_73948⟩"),
            "{}",
            tx.sql
        );
        assert!(!tx.sql.contains("DELETE"), "初始化不清旧行：{}", tx.sql);
        db.query(tx.sql.clone()).await.unwrap().check().unwrap();
        assert_eq!(count(&db, "SELECT count() AS n FROM inst_relate GROUP ALL;").await, 2);
        assert_eq!(count(&db, "SELECT count() AS n FROM pe_ptset GROUP ALL;").await, 1);
        assert_eq!(
            count(&db, "SELECT count() AS n FROM pe_ptset WHERE sesno = 42 GROUP ALL;").await,
            1,
            "行上的 sesno 是回执的 source_sesno"
        );
    }

    #[tokio::test]
    async fn initial_line_only_root_persists_the_same_projection_as_a_window() {
        let db = database("initial_line").await;
        let mut projection = commit(ROOT, 0);
        projection.lines = Some(vec![crate::model::memory_store::ProjectedLine {
            record_id: "cl_24383_73948".to_owned(),
            root: ROOT,
            source_refno: ROOT,
            dbnum: 7997,
            source_sesno: 42,
            noun: "STRU".to_owned(),
            name: Default::default(),
            kind: crate::model::mesh_store::LineKind::Centreline,
            line_id: crate::model::mesh_store::baked_lines_id(
                crate::model::types::LineKind::Centreline,
                &[0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
            ),
            segment_offset: 0,
            segment_count: 1,
            world_bounds: [[0.0; 3], [1.0; 3]],
            ancestors: Default::default(),
        }]);
        let slice = render_slice(7997, &[(ROOT, projection)], None, default_transaction_cap());
        assert!(slice.dead_letters.is_empty(), "{:?}", slice.dead_letters);
        assert_eq!(slice.transactions.len(), 1);
        let tx = &slice.transactions[0];
        assert!(tx.tree_boxes.is_empty());
        assert_eq!(tx.room_edges, 0);
        db.query(tx.sql.clone()).await.unwrap().check().unwrap();
        assert_eq!(count(&db, "SELECT count() AS n FROM model_line WHERE sesno = 42 AND root = pe:⟨24383_73948⟩ GROUP ALL;").await, 1);
        assert_eq!(
            count(&db, "SELECT count() AS n FROM inst_relate GROUP ALL;").await,
            0
        );
    }

    #[tokio::test]
    async fn a_root_without_geometry_still_rides_a_transaction_for_the_ledger() {
        let db = database("empty_root").await;
        let slice = render_slice(7997, &[(ROOT, commit(ROOT, 0))], None, default_transaction_cap());
        assert!(slice.dead_letters.is_empty());
        assert_eq!(slice.transactions.len(), 1);
        assert_eq!(slice.transactions[0].roots, vec![ROOT]);
        assert_eq!(slice.transactions[0].root_sesnos, vec![(ROOT, 42)]);
        db.query(slice.transactions[0].sql.clone()).await.unwrap().check().unwrap();
        assert_eq!(count(&db, "SELECT count() AS n FROM inst_relate GROUP ALL;").await, 0);
    }

    #[test]
    fn roots_pack_into_one_transaction_or_split_by_root_under_the_cap() {
        let commits = vec![(ROOT, commit(ROOT, 2)), (OTHER, commit(OTHER, 2))];
        let one = render_slice(7997, &commits, None, default_transaction_cap());
        assert_eq!(one.transactions.len(), 1);
        assert_eq!(one.transactions[0].roots, vec![ROOT, OTHER]);
        assert_eq!(one.transactions[0].records, 4);
        let per_root = render_root(ROOT, &commits[0].1, None, default_transaction_cap()).unwrap().estimated_bytes();
        let tight = render_slice(7997, &commits, None, per_root + per_root / 2);
        assert!(tight.dead_letters.is_empty(), "{:?}", tight.dead_letters);
        assert_eq!(tight.transactions.len(), 2, "一根一笔");
        assert_eq!(tight.transactions[0].roots, vec![ROOT]);
        assert_eq!(tight.transactions[1].roots, vec![OTHER]);
    }

    #[test]
    fn an_oversized_root_is_a_dead_letter_and_never_enters_the_queue() {
        let commits = vec![(ROOT, commit(ROOT, 2)), (OTHER, commit(OTHER, 1))];
        let small = render_root(OTHER, &commits[1].1, None, default_transaction_cap()).unwrap().estimated_bytes();
        let slice = render_slice(7997, &commits, None, small);
        assert_eq!(slice.dead_letters.len(), 1);
        assert_eq!(slice.dead_letters[0].0, ROOT);
        assert!(slice.dead_letters[0].1.contains("over the"), "{}", slice.dead_letters[0].1);
        assert_eq!(slice.transactions.len(), 1);
        assert_eq!(slice.transactions[0].roots, vec![OTHER]);
    }

    #[test]
    fn a_commit_with_removals_or_without_a_receipt_is_refused() {
        let mut with_removals = commit(ROOT, 1);
        with_removals.removals.push("24383_1".into());
        let error = render_root(ROOT, &with_removals, None, default_transaction_cap()).err().expect("removals are refused");
        assert!(error.contains("removal"), "{error}");
        let mut without_receipt = commit(ROOT, 1);
        without_receipt.receipt = None;
        let error = render_root(ROOT, &without_receipt, None, default_transaction_cap())
            .err().expect("a missing receipt is refused");
        assert!(error.contains("no receipt"), "{error}");
    }

    /// 逐根成败留在进程内。模型输入按内容共享，回灌必须拿到当时的依赖版本。
    #[tokio::test]
    async fn cold_hydrate_recovers_only_the_input_that_produced_the_rows() {
        use crate::model::types::{ModelFileTarget, ModelTarget};
        let target = ModelTarget {
            project: "AMS".into(),
            design: ModelFileTarget {
                dbnum: ROOT.dbno(),
                db_type: "DESI".into(),
                file: "models\\plant's\\ams7997".into(),
                session: 42,
                digest: "abc".into(),
            },
            catalogue: vec![ModelFileTarget {
                dbnum: 7000,
                db_type: "CATA".into(),
                file: "catalogue".into(),
                session: 7,
                digest: "original".into(),
            }],
            template_attlib_digest: "t".into(),
            generator_fingerprint: "g".into(),
            tessellation_profile: "p".into(),
        };
        let mut a = commit(ROOT, 2);
        a.receipt.as_mut().unwrap().1.model_target = Some(target.clone());
        for record in &mut a.upserts {
            record.dbnum = ROOT.dbno();
        }
        let mut b = commit(OTHER, 1);
        b.upserts[0].dbnum = OTHER.dbno();
        b.receipt.as_mut().unwrap().1.model_target = Some(target.clone());
        let slice = render_slice(ROOT.dbno(), &[(ROOT, a), (OTHER, b)], None, default_transaction_cap());
        let sql = &slice.transactions[0].sql;
        for forbidden in [
            "LET $mt",
            "desired_model_target",
            "gen_root",
            "root_dependency",
        ] {
            assert!(!sql.contains(forbidden), "{forbidden} in {sql}");
        }
        assert_eq!(slice.transactions[0].roots, vec![ROOT, OTHER]);
        let db = database("cold_input").await;
        db.query(sql.as_str()).await.unwrap().check().unwrap();
        let roots = [ROOT, OTHER];
        let load = || crate::model::durable_root_hydrate::load_on(&db, &roots);
        let images = load().await.unwrap();
        for root in [ROOT, OTHER] {
            let receipt = &images[&root].as_ref().unwrap().receipt;
            assert_eq!(receipt.model_target.as_ref(), Some(&target));
            assert_eq!(receipt.source_sesno, 42);
        }
        assert_eq!(count(&db, "SELECT count() AS n FROM model_input GROUP ALL;").await, 1);

        // 旧格式写入完整载荷。仍可验证和恢复，丢失版本的新版记录不能被误认成旧格式。
        let legacy_payload = serde_json::to_string(&target).unwrap();
        let legacy_key = aios_increment::surql::sha256_hex(legacy_payload.as_bytes());
        db.query("CREATE type::thing('model_input', $key) SET payload = $payload;
                  UPDATE inst_relate UNSET input_version WHERE input_sha256 = $key;")
            .bind(("key", legacy_key)).bind(("payload", legacy_payload))
            .await.unwrap().check().unwrap();
        let legacy = load().await.unwrap();
        assert_eq!(legacy[&OTHER].as_ref().unwrap().receipt.model_target.as_ref(), Some(&target));

        // 同一根混入不同目录版本时，不让另一件的目标为它背书。
        let mut replacement = commit(ROOT, 1);
        replacement.upserts[0].dbnum = ROOT.dbno();
        let mut second = target.clone();
        second.catalogue[0].session += 1;
        replacement.receipt.as_mut().unwrap().1.model_target = Some(second);
        let sql = render_published_records(
            &replacement.upserts,
            WriteMode::Incremental,
            replacement.receipt.as_ref().map(|(_, receipt)| receipt),
        ).unwrap();
        db.query(sql).await.unwrap().check().unwrap();
        let images = load().await.unwrap();
        assert!(images[&ROOT].as_ref().unwrap().receipt.model_target.is_none());

        // 丢一件的输入标识，不能拿同根另一件或其他根的标识补上。
        db.query("UPDATE inst_relate:⟨24383_73948⟩ UNSET input_sha256;")
            .await.unwrap().check().unwrap();
        let images = load().await.unwrap();
        assert!(images[&ROOT].as_ref().unwrap().receipt.model_target.is_none());
        assert_eq!(images[&OTHER].as_ref().unwrap().receipt.model_target.as_ref(), Some(&target));

        // 即使内容仍是一份结构完整的目标，也不能信任不再匹配摘要的替换件。
        let mut changed = target;
        changed.catalogue[0].session += 1;
        db.query("UPDATE model_input SET payload = $changed;")
            .bind(("changed", serde_json::to_string(&changed).unwrap()))
            .await.unwrap().check().unwrap();
        let images = load().await.unwrap();
        assert!(images[&OTHER].as_ref().unwrap().receipt.model_target.is_none());
        db.query("DELETE model_input;").await.unwrap().check().unwrap();
        let images = load().await.unwrap();
        assert!(images[&OTHER].as_ref().unwrap().receipt.model_target.is_none());
    }

    #[tokio::test]
    async fn cold_hydrate_tracks_the_last_batch_input_for_geometry_and_implied_tubes() {
        use crate::model::{
            db_adapter::{PersistTarget, persist_roots_batched},
            durable_root_hydrate::load_on,
            memory_store::{ModelMemoryStore, ProjectedTube, ProjectionScope},
            types::{ModelFileTarget, ModelTarget, PersistMedium},
        };
        let db = database("cold_batch").await;
        let store = ModelMemoryStore::default();
        let dbnum = ROOT.dbno();
        let mut candidate = commit(ROOT, 2);
        let tube = &mut candidate.upserts[1];
        let from = RefNo::new(ROOT.word0, 10);
        let to = RefNo::new(ROOT.word0, 20);
        tube.tube = Some(ProjectedTube { route_ordinal: 0, from, to, invalid: false });
        tube.geometry_id = GeometryId::ImpliedTube {
            container_refno: ROOT.to_string(),
            route_ordinal: 0,
            from_refno: from.to_string(),
            to_refno: to.to_string(),
        };
        tube.source_refno = ROOT;
        tube.record_id = crate::model::mesh_store::geometry_record_id(&tube.geometry_id, ROOT);
        tube.noun = "TUBI".into();
        for row in &mut candidate.upserts {
            row.dbnum = dbnum;
        }
        for session in 42..=65 {
            let mut current = candidate.clone();
            let target = ModelTarget {
                project: "AMS".into(),
                design: ModelFileTarget {
                    dbnum,
                    db_type: "DESI".into(),
                    file: "design".into(),
                    session,
                    digest: format!("file-{session}"),
                },
                catalogue: Vec::new(),
                template_attlib_digest: "template".into(),
                generator_fingerprint: "build".into(),
                tessellation_profile: "profile".into(),
            };
            let receipt = &mut current.receipt.as_mut().unwrap().1;
            receipt.source_sesno = session;
            receipt.model_target = Some(target.clone());
            store.commit(ProjectionScope::Current, vec![current]);
            let result = persist_roots_batched(
                PersistTarget::new(&db, PersistMedium::Mem),
                &store, dbnum, &[ROOT], None,
            ).await.unwrap();
            assert!(result.failed.is_empty(), "{:?}", result.failed);
            let loaded = load_on(&db, &[ROOT]).await.unwrap();
            let image = loaded[&ROOT].as_ref().unwrap();
            assert_eq!(image.receipt.model_target.as_ref(), Some(&target));
            assert_eq!(image.receipt.source_sesno, session);
            assert_eq!(image.records.len(), 2);
            assert!(image.records.iter().any(|r| r.tube.is_some()));
            assert!(image.records.iter().all(|r| r.source_sesno == 42));
        }
        // 24 次保存共用一份依赖，仍保留原设计版本。任一管段的版本缺失或伪造都不能回灌。
        assert_eq!(count(&db, "SELECT count() AS n FROM model_input GROUP ALL;").await, 1);
        db.query("UPDATE tubi_relate UNSET input_version;").await.unwrap().check().unwrap();
        let loaded = load_on(&db, &[ROOT]).await.unwrap();
        assert!(loaded[&ROOT].as_ref().unwrap().receipt.model_target.is_none());
        let key: Option<String> = db.query("SELECT VALUE <string>record::id(id) FROM model_input LIMIT 1;")
            .await.unwrap().check().unwrap().take(0).unwrap();
        let altered = serde_json::to_string(&(key.unwrap(), 66, "file-66")).unwrap();
        db.query("UPDATE inst_relate SET input_version = $v; UPDATE tubi_relate SET input_version = $v;")
            .bind(("v", altered)).await.unwrap().check().unwrap();
        let loaded = load_on(&db, &[ROOT]).await.unwrap();
        assert!(loaded[&ROOT].as_ref().unwrap().receipt.model_target.is_none());
        db.query("UPDATE tubi_relate UNSET input_sha256;").await.unwrap().check().unwrap();
        let loaded = load_on(&db, &[ROOT]).await.unwrap();
        assert!(loaded[&ROOT].as_ref().unwrap().receipt.model_target.is_none());
    }

    /// 本库 `pe` 为 0、模型面却留着一行带几何指针、没有 `model_sesno` 的 legacy `inst_relate`（T-D-6）。
    const LEGACY_POINTER_ROW: &str = "INSERT INTO inst_relate [{id: inst_relate:⟨24383_73948⟩, \
        in: pe:⟨24383_73948⟩, dbnum: 7997, generic: 'EQUI', aabb: aabb:legacybox, \
        world_trans: trans:legacytrans}];";

    #[derive(serde::Deserialize)]
    struct RelationRow {
        #[serde(default)]
        aabb: Option<String>,
        inline_box: bool,
        #[serde(default)]
        model_sesno: Option<i64>,
    }

    async fn relation_row(db: &Surreal<Any>) -> RelationRow {
        let rows: Vec<RelationRow> = db
            .query(
                "SELECT (IF aabb = NONE THEN NONE ELSE record::id(aabb) END) AS aabb, \
                 aabb_d != NONE AS inline_box, model_sesno FROM inst_relate:⟨24383_73948⟩;",
            )
            .await.unwrap().check().unwrap().take(0).unwrap();
        rows.into_iter().next().expect("relation row")
    }

    /// T-D-6：`Initial` 直写是 `INSERT IGNORE`，不先清就让同 id 的 legacy 行赢（旧盒指针、没有
    #[tokio::test]
    async fn the_initial_write_replaces_a_legacy_pointer_row_once_the_entry_clears_the_model_face()
    {
        use crate::runtime_exec::dbnum_initialize::clear_model_face_before_initial_on;
        let slice = render_slice(7997, &[(ROOT, commit(ROOT, 1))], None, default_transaction_cap());
        let sql = slice.transactions[0].sql.clone();
        let uncleared = database("legacy_uncleared").await;
        uncleared.query(LEGACY_POINTER_ROW).await.unwrap().check().unwrap();
        uncleared.query(sql.clone()).await.unwrap().check().unwrap();
        let stale = relation_row(&uncleared).await;
        assert_eq!(stale.aabb.as_deref(), Some("legacybox"), "不清就直写：旧指针赢");
        assert!(!stale.inline_box, "旧行没有行内世界盒");
        assert_eq!(stale.model_sesno, None);
        let db = database("legacy_cleared").await;
        db.query(LEGACY_POINTER_ROW).await.unwrap().check().unwrap();
        db.query("CREATE pe:⟨24383_73948⟩ SET dbnum = 7997, noun = 'EQUI';").await.unwrap().check().unwrap();
        assert_eq!(count(&db, "SELECT count() AS n FROM pe GROUP ALL;").await, 1);
        let cleared = clear_model_face_before_initial_on(&db, 7997).await.unwrap();
        assert_eq!(cleared, 1, "清之前模型面只有那一行 legacy");
        db.query(sql).await.unwrap().check().unwrap();
        let fresh = relation_row(&db).await;
        assert_eq!(fresh.aabb, None, "关系行换成这次生成的行：不再带盒指针");
        assert!(fresh.inline_box, "这次生成的行把世界盒写在行内 `aabb_d`");
        assert_eq!(fresh.model_sesno, Some(42));
    }

    /// 写着 `dbnum: 7997`，id 却在 24383 下——按位解码那是 7999 的 Ref0）时，没有任何东西能证明这段
    #[tokio::test]
    async fn the_entry_refuses_an_initial_write_over_a_model_face_it_cannot_clear() {
        use crate::runtime_exec::dbnum_initialize::clear_model_face_before_initial_on;
        let empty = database("model_face_empty").await;
        assert_eq!(clear_model_face_before_initial_on(&empty, 7997).await.unwrap(), 0);
        let db = database("legacy_unscoped").await;
        db.query(LEGACY_POINTER_ROW).await.unwrap().check().unwrap();
        let error = clear_model_face_before_initial_on(&db, 7997).await.expect_err("圈不到 Ref0 就拒绝开工");
        let message = format!("{error:#}");
        assert!(message.contains("仍有 1 行"), "{message}");
        assert!(message.contains("Ref0 24383") && message.contains("dbnum 7999"), "要点名是哪个 Ref0、它按位解码是谁的: {message}");
        assert_eq!(count(&db, "SELECT count() AS n FROM inst_relate GROUP ALL;").await, 1);
    }

    /// 2026-11-10 / 11 的 7997：本库 `pe` 一行都没有，模型面却有一整套行——按需生成对还没初始化的库
    /// 启动都初始化失败、停跑，只能人工清库。现在 Ref0 从残留行自己的 id 取（`tubi_relate` 的 id 是
    /// 复合键，取 `in`），按位解码确认是本库的才进区间：两个 extent 下的行都清掉，管身边按 `dbnum`
    #[tokio::test]
    async fn the_entry_clears_a_model_face_that_no_pe_row_vouches_for() {
        use crate::runtime_exec::dbnum_initialize::clear_model_face_before_initial_on;
        // 24381 / 16189 是 7997 的两个 extent（`refno_route`：低 13 位 0x1F3D）；24384 是 8000 的。
        const MEMBER: RefNo = RefNo::new(24381, 100);
        let db = database("orphan_model_face").await;
        db.query(
            "INSERT INTO inst_relate [\
                {id: inst_relate:⟨24381_100⟩, in: pe:⟨24381_100⟩, dbnum: 7997, generic: 'EQUI', \
                 aabb_d: {mins: [0, 0, 0], maxs: [1, 1, 1]}, model_sesno: 447},\
                {id: inst_relate:⟨16189_5⟩, in: pe:⟨16189_5⟩, dbnum: 7997, generic: 'EQUI', \
                 model_sesno: 447},\
                {id: inst_relate:⟨24384_1⟩, in: pe:⟨24384_1⟩, dbnum: 8000, generic: 'EQUI', \
                 aabb_d: {mins: [0, 0, 0], maxs: [1, 1, 1]}, model_sesno: 1139}];\
             INSERT RELATION INTO tubi_relate [\
                {id: tubi_relate:[pe:⟨24381_200⟩, 0], in: pe:⟨24381_200⟩, out: inst_geo:tube, dbnum: 7997},\
                {id: tubi_relate:[pe:⟨24384_2⟩, 0], in: pe:⟨24384_2⟩, out: inst_geo:tube, dbnum: 8000}];\
             CREATE inst_info:⟨24381_100⟩ SET dbnum = 7997;\
             CREATE pe_ptset:⟨24381_100⟩ SET points = [];\
             CREATE dbnum_watermark:7997 SET applied_sesno = 0, model_sesno = 0, state_revision = 4;",
        )
        .await.unwrap().check().unwrap();
        assert_eq!(count(&db, "SELECT count() AS n FROM pe GROUP ALL;").await, 0, "前提：本库 pe 一行都没有");
        let cleared = clear_model_face_before_initial_on(&db, 7997).await.unwrap();
        assert_eq!(cleared, 3, "按 dbnum 列看见的残留：两行 inst_relate、一条管身边");
        for (label, sql) in [
            ("inst_relate", "SELECT count() AS n FROM inst_relate WHERE dbnum = 7997 GROUP ALL;"),
            ("tubi_relate", "SELECT count() AS n FROM tubi_relate WHERE dbnum = 7997 GROUP ALL;"),
            ("inst_info", "SELECT count() AS n FROM inst_info:⟨24381_100⟩ GROUP ALL;"),
            ("pe_ptset", "SELECT count() AS n FROM pe_ptset:⟨24381_100⟩ GROUP ALL;"),
        ] {
            assert_eq!(count(&db, sql).await, 0, "{label} 的本库残留要清掉");
        }
        for (label, sql) in [
            ("inst_relate", "SELECT count() AS n FROM inst_relate WHERE dbnum = 8000 GROUP ALL;"),
            ("tubi_relate", "SELECT count() AS n FROM tubi_relate WHERE dbnum = 8000 GROUP ALL;"),
        ] {
            assert_eq!(count(&db, sql).await, 1, "别的库的 {label} 不许动");
        }
        assert_eq!(
            count(&db, "SELECT state_revision AS n FROM dbnum_watermark:7997;").await,
            5,
            "模型水位那半句照常复位、state_revision 前进一步"
        );
        let slice = render_slice(7997, &[(MEMBER, commit(MEMBER, 1))], None, default_transaction_cap());
        assert!(slice.dead_letters.is_empty(), "{:?}", slice.dead_letters);
        db.query(slice.transactions[0].sql.clone()).await.unwrap().check().unwrap();
        assert_eq!(count(&db, "SELECT model_sesno AS n FROM inst_relate:⟨24381_100⟩;").await, 42);
    }

    #[tokio::test]
    async fn the_entry_clears_again_when_rows_land_between_the_wipe_and_the_recheck() {
        use crate::runtime_exec::dbnum_initialize::{
            ENTRY_CLEAR_PASSES, ROWS_LANDING_DURING_ENTRY_CLEAR, clear_model_face_before_initial_on,
        };
        let landing = |key: &str| {
            format!("CREATE inst_relate:⟨{key}⟩ SET in = pe:⟨{key}⟩, dbnum = 7997, model_sesno = 447;")
        };
        async fn seeded(label: &str) -> Surreal<Any> {
            let db = database(label).await;
            db.query("CREATE inst_relate:⟨24381_100⟩ SET in = pe:⟨24381_100⟩, dbnum = 7997, model_sesno = 447;")
            .await.unwrap().check().unwrap();
            db
        }
        const LEFT: &str = "SELECT count() AS n FROM inst_relate WHERE dbnum = 7997 GROUP ALL;";
        let db = seeded("landing_once").await;
        let cleared = ROWS_LANDING_DURING_ENTRY_CLEAR
            .scope(std::cell::RefCell::new(vec![landing("16189_5")]), clear_model_face_before_initial_on(&db, 7997))
            .await.unwrap();
        assert_eq!(cleared, 2, "第一遍 1 行、第二遍 1 行");
        assert_eq!(count(&db, LEFT).await, 0);
        let db = seeded("landing_always").await;
        let rows = (0..ENTRY_CLEAR_PASSES)
            .map(|n| landing(&format!("24381_{}", 200 + n)))
            .collect::<Vec<_>>();
        let error = ROWS_LANDING_DURING_ENTRY_CLEAR
            .scope(std::cell::RefCell::new(rows), clear_model_face_before_initial_on(&db, 7997)).await.expect_err("一直有行落进来");
        let message = format!("{error:#}");
        assert!(message.contains(&format!("连清 {ENTRY_CLEAR_PASSES} 遍")) && message.contains("仍有 1 行"), "{message}");
        assert_eq!(count(&db, LEFT).await, 1);

        // 落进来的行在别的库的 Ref0 上（`dbnum` 列与 id 对不上）：第二遍圈范围时照样拒绝、点名，那一行不删。
        let db = seeded("landing_foreign").await;
        let error = ROWS_LANDING_DURING_ENTRY_CLEAR
            .scope(std::cell::RefCell::new(vec![landing("24383_7")]), clear_model_face_before_initial_on(&db, 7997))
            .await.expect_err("别的库的 Ref0");
        let message = format!("{error:#}");
        assert!(message.contains("Ref0 24383") && message.contains("dbnum 7999"), "{message}");
        assert_eq!(count(&db, LEFT).await, 1);
    }
}
