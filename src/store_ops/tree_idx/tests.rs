use aios_surreal_compat::TakeSerde;
use std::collections::HashSet;

use super::*;
use crate::store_ops::write_state;
use aios_increment::write_state::WriteIntent;

const DB: u32 = 7997;

/// dbnum 7997 第 `extent` 个 extent 上的元素（`CONTEXT.md`「RefNo 库归属」：库号在 `word0` 的低 13 位）。
fn at(extent: u32, ref1: u32) -> RefU64 { RefU64::from_two_nums(DB | (extent << 13), ref1) }

const OTHER: u32 = 7000;

/// dbnum 7000 第一个 extent 上的元素。
fn other(ref1: u32) -> RefU64 { RefU64::from_two_nums(OTHER | (1 << 13), ref1) }

fn element(refno: RefU64, owner: Option<RefU64>, noun: &str) -> Element {
    Element { refno, owner, noun: noun.to_owned(), deleted: false, }
}

fn key(path: &[RefU64]) -> Vec<i64> {
    std::iter::once(i64::from(DB))
        .chain(path.iter().map(|refno| packed(*refno)))
        .collect()
}

/// 路径从顶往下排。顶上的 WORL 不占一段，它自己的键是 `[dbnum]`，它的成员紧跟在 dbnum 后面；没有属主的库元数据元素
#[test]
fn paths_run_from_the_top_down_and_the_world_on_top_takes_no_segment() {
    let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
    let equi = at(3, 1);
    let (meta, meta_child) = (at(1, 1), at(2, 70));
    let orphan = at(2, 90);
    let (gone, under_gone) = (at(2, 30), at(2, 31));
    let elements = vec![
        element(equi, Some(zone), "EQUI"),
        element(zone, Some(site), "ZONE"),
        element(site, Some(world), "SITE"),
        element(world, None, "WORL"),
        element(meta, None, "DBMETA"),
        element(meta_child, Some(meta), "DBMDAT"),
        element(orphan, Some(at(2, 999)), "ZONE"),
        Element { deleted: true,..element(gone, Some(site), "ZONE") },
        element(under_gone, Some(gone), "EQUI"),
    ];
    let index = index_rows(DB, &elements);
    assert!(index.foreign_owners.is_empty(), "属主不在库里但同属这个库，不算在别的库里");
    assert!(index.extra_worlds.is_empty());
    assert_eq!(index.rows.len(), 8, "墓碑行不建行");
    assert_eq!(index.rows[&key(&[])].target, world, "WORL 的键就是 [dbnum]");
    assert_eq!(index.rows[&key(&[])].noun, "WORL");
    assert_eq!(index.rows[&key(&[site])].noun, "SITE");
    assert_eq!(index.rows[&key(&[site, zone])].target, zone);
    assert_eq!(index.rows[&key(&[site, zone, equi])].target, equi);
    assert_eq!(index.rows[&key(&[meta])].noun, "DBMETA");
    assert_eq!(index.rows[&key(&[meta, meta_child])].target, meta_child);
    assert_eq!(index.rows[&key(&[orphan])].target, orphan);
    assert_eq!(index.rows[&key(&[site, gone, under_gone])].target, under_gone);
    let mut reversed = elements.clone();
    reversed.reverse();
    assert_eq!(index_rows(DB, &reversed), index);
}

/// 已删的 WORL 不算，它的成员照样紧跟在 dbnum 后面。
#[test]
fn a_missing_world_row_and_a_cycle_are_fine_and_a_second_world_is_reported() {
    let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
    let index = index_rows(DB, &[element(site, Some(world), "SITE"), element(zone, Some(site), "ZONE"),]);
    assert_eq!(index.rows.len(), 2);
    assert_eq!(index.rows[&key(&[site])].target, site);
    assert_eq!(index.rows[&key(&[site, zone])].target, zone);
    let (left, right) = (at(2, 50), at(2, 51));
    let looped = index_rows(DB, &[element(left, Some(right), "ZONE"), element(right, Some(left), "ZONE"),]);
    assert_eq!(looped.rows.len(), 2, "每个元素仍然恰好一行");
    assert!(looped.extra_worlds.is_empty());
    let second = at(4, 0);
    let two_worlds = index_rows(
        DB,
        &[element(second, None, "WORL"), element(world, None, "WORL"), element(site, Some(second), "SITE"),],
    );
    assert_eq!(two_worlds.extra_worlds, vec![second]);
    assert_eq!(two_worlds.rows.len(), 2, "第二个 WORL 没有行");
    assert_eq!(two_worlds.rows[&key(&[])].target, world);
    assert_eq!(two_worlds.rows[&key(&[site])].target, site);
    let one_gone = index_rows(
        DB,
        &[
            Element { deleted: true,..element(world, None, "WORL") },
            element(second, None, "WORL"),
            element(site, Some(world), "SITE"),
        ],
    );
    assert!(one_gone.extra_worlds.is_empty(), "已删的 WORL 没有行，不相撞");
    assert_eq!(one_gone.rows.len(), 2);
    assert_eq!(one_gone.rows[&key(&[])].target, second);
    assert_eq!(one_gone.rows[&key(&[site])].target, site, "顶上的 WORL 删没删都不占一段");
    let buried = index_rows(
        DB,
        &[element(site, None, "SITE"), element(world, Some(site), "WORL"), element(zone, Some(world), "ZONE"),],
    );
    assert_eq!(buried.rows[&key(&[site, world])].target, world);
    assert_eq!(buried.rows[&key(&[site, world, zone])].target, zone);
}

#[test]
fn ranges_take_the_shape_measured_on_the_database() {
    assert_eq!(record(&[7997, 5, 9]), "tree_idx:[7997, 5, 9]");
    assert_eq!(subtree_range(&[7997, 5]), "tree_idx:[7997, 5]..=[7997, 5, ..]");
    assert_eq!(library_range(7997), "tree_idx:[7997]..=[7997, ..]");
    assert_eq!(rest_of_subtree(&[7997, 5], &[7997, 5, 9, 2]), "tree_idx:[7997, 5, 9, 2]>..=[7997, 5, ..]");
    assert_eq!(pe_segment(24381), "pe:24381_0..24381_9999999999");
    assert_eq!(
        render_wipe(7997),
        vec!["DELETE tree_idx_state:7997;".to_owned(), "DELETE tree_idx:[7997]..=[7997, ..] RETURN NONE;".to_owned(),]
    );
}

async fn database() -> Surreal<Any> {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("tree_idx").use_db("test").await.unwrap();
    crate::store_ops::embedded_surql::define_test_tables(&db).await;
    db
}

async fn seed(db: &Surreal<Any>, sql: impl Into<String>) {
    db.query(sql.into()).await.unwrap().check().unwrap();
}

fn pe_row(refno: RefU64, owner: Option<RefU64>, noun: &str) -> String { pe_row_in(DB, refno, owner, noun) }

fn pe_row_in(dbnum: u32, refno: RefU64, owner: Option<RefU64>, noun: &str) -> String {
    format!(
        "CREATE {} SET dbnum = {dbnum}, noun = '{noun}', owner = {}, deleted = false;",
        refno.to_pe_key(),
        owner.map_or_else(|| "NONE".to_owned(), |owner| owner.to_pe_key()),
    )
}

/// 库的元数据元素：属主是空哨兵 `pe:0_0`，库里没有这一行（实测 MNUM、DBMETA 就是这样）。
fn meta_row(refno: RefU64, noun: &str) -> String {
    format!("CREATE {} SET dbnum = {DB}, noun = '{noun}', owner = pe:0_0, deleted = false;", refno.to_pe_key())
}

async fn watermark(db: &Surreal<Any>, db_type: &str, sesno: i32) {
    watermark_of(db, DB, db_type, sesno).await;
}

async fn watermark_of(db: &Surreal<Any>, dbnum: u32, db_type: &str, sesno: i32) {
    seed(
        db,
        format!(
            "UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, db_type = '{db_type}', \
             applied_sesno = {sesno}, sesno = {sesno};"
        ),
    )
    .await;
}

async fn done(db: &Surreal<Any>) -> ReconcileReport { done_of(db, DB).await }

async fn done_of(db: &Surreal<Any>, dbnum: u32) -> ReconcileReport {
    match reconcile_dbnum_on(db, dbnum).await.unwrap() {
        Reconciled::Done(report) => report,
        Reconciled::Skipped(reason) => panic!("dbnum={dbnum} 没对账：{reason}"),
    }
}

async fn subtree(db: &Surreal<Any>, root: RefU64) -> Option<HashSet<RefU64>> {
    subtree_on(db, root)
        .await
        .unwrap()
        .map(|subtree| subtree.into_iter().collect())
}

fn set<const N: usize>(refnos: [RefU64; N]) -> Option<HashSet<RefU64>> { Some(refnos.into_iter().collect()) }

#[tokio::test]
async fn reconcile_builds_the_index_then_only_writes_what_changed() {
    let db = database().await;
    let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
    let (equi, pipe, sube) = (at(2, 30), at(2, 40), at(3, 7));
    let meta = at(1, 1);
    seed(
        &db,
        [
            meta_row(meta, "MNUM"),
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(pipe, Some(site), "PIPE"),
        ]
        .join("\n"),
    )
    .await;
    assert_eq!(reconcile_dbnum_on(&db, DB).await.unwrap(), Reconciled::Skipped("没有水位行"));
    assert_eq!(subtree(&db, site).await, None, "索引不可用时交回老路");
    watermark(&db, "DESI", 5).await;
    let first = done(&db).await;
    assert_eq!((first.sesno, first.elements, first.rows, first.written, first.removed), (5, 6, 6, 6, 0));
    assert!(ready_on(&db, DB).await.unwrap());
    assert_eq!(subtree(&db, world).await, set([world, site, zone, equi, pipe]), "和 WORL 并排的元数据元素不在 WORL 的子树里");
    assert_eq!(subtree(&db, meta).await, set([meta]));
    assert_eq!(subtree(&db, site).await, set([site, zone, equi, pipe]));
    assert_eq!(subtree(&db, zone).await, set([zone, equi]));
    assert_eq!(subtree(&db, equi).await, set([equi]));
    assert_eq!(subtree(&db, at(2, 999)).await, None, "库里没有的节点");
    let again = done(&db).await;
    assert_eq!((again.rows, again.written, again.removed), (6, 0, 0));
    assert!(ready_on(&db, DB).await.unwrap());
    seed(
        &db,
        format!(
            "UPDATE {equi} SET owner = {pipe};\nUPDATE {zone} SET deleted = true;\n{}\n\
             UPDATE {pipe} SET noun = 'BRAN';",
            pe_row(sube, Some(equi), "SUBE"),
            equi = equi.to_pe_key(),
            pipe = pipe.to_pe_key(),
            zone = zone.to_pe_key(),
        ),
    )
    .await;
    watermark(&db, "DESI", 6).await;
    assert!(!ready_on(&db, DB).await.unwrap(), "水位前进了，索引还停在 5");
    assert_eq!(subtree(&db, site).await, None);
    let second = done(&db).await;
    assert_eq!((second.sesno, second.elements, second.rows), (6, 7, 6));
    assert_eq!(second.removed, 2, "zone 与旧位置上的 equi");
    assert_eq!(second.written, 3, "换了类型的 pipe、新位置上的 equi、新增的 sube");
    assert_eq!(subtree(&db, site).await, set([site, pipe, equi, sube]));
    assert_eq!(subtree(&db, pipe).await, set([pipe, equi, sube]));
    assert_eq!(subtree(&db, zone).await, None, "已删的节点不在索引里");
    let parity = check_dbnum_on(&db, DB).await.unwrap();
    assert!(parity.ready);
    assert_eq!((parity.expected_rows, parity.index_rows, parity.missing, parity.extra), (6, 6, 0, 0));
    assert_eq!(parity.state, Some(IndexState { sesno: 6, rows: 6 }));
    seed(&db, format!("DELETE {};", record(&key(&[site, pipe, equi, sube])))).await;
    let broken = check_dbnum_on(&db, DB).await.unwrap();
    assert_eq!((broken.missing, broken.extra), (1, 0));
    let repaired = done(&db).await;
    assert_eq!((repaired.written, repaired.removed), (1, 0));
    assert!(ready_on(&db, DB).await.unwrap());
}

#[tokio::test]
async fn the_index_is_unusable_from_the_first_write_of_a_data_task_until_reconciled() {
    let db = database().await;
    let (world, site) = (at(1, 0), at(2, 10));
    seed(
        &db,
        [pe_row(world, None, "WORL"), pe_row(site, Some(world), "SITE"),]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    assert!(ready_on(&db, DB).await.unwrap());
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 5, 5, WriteIntent::ModelOnly)).await;
    assert!(state_on(&db, DB).await.unwrap().is_some(), "只写模型的任务不作废索引");
    assert!(!ready_on(&db, DB).await.unwrap(), "但有任务在写时一律不用");
    seed(&db, aios_increment::write_state::render_mark_finished(DB)).await;
    assert!(ready_on(&db, DB).await.unwrap());
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 5, 6, WriteIntent::ApplyWindow)).await;
    assert_eq!(state_on(&db, DB).await.unwrap(), None);
    assert_eq!(reconcile_dbnum_on(&db, DB).await.unwrap(), Reconciled::Skipped("有任务正在写这个库"));
    seed(&db, aios_increment::write_state::render_mark_finished(DB)).await;
    assert!(!ready_on(&db, DB).await.unwrap(), "水位没动也要重新对过");
    done(&db).await;
    assert!(ready_on(&db, DB).await.unwrap());
    for sql in render_wipe(DB) {
        seed(&db, sql).await;
    }
    assert!(!ready_on(&db, DB).await.unwrap());
    assert!(existing_on(&db, DB).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_initialization_writes_the_index_a_full_reconcile_would() {
    let db = database().await;
    let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
    let (equi, pipe, sube) = (at(2, 30), at(2, 40), at(3, 7));
    let meta = at(1, 1);
    let stray = at(2, 50);
    let elements = vec![
        element(meta, None, "MNUM"),
        element(world, None, "WORL"),
        element(site, Some(world), "SITE"),
        element(zone, Some(site), "ZONE"),
        element(equi, Some(zone), "EQUI"),
        element(pipe, Some(site), "PIPE"),
        element(sube, Some(equi), "SUBE"),
        element(stray, Some(at(2, 999)), "PIPE"),
    ];
    watermark(&db, "DESI", 0).await;
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 0, 5, WriteIntent::Initialize)).await;
    seed(
        &db,
        [
            meta_row(meta, "MNUM"),
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(pipe, Some(site), "PIPE"),
            pe_row(sube, Some(equi), "SUBE"),
            pe_row(stray, Some(at(2, 999)), "PIPE"),
        ]
        .join("\n"),
    )
    .await;
    let leftover = IndexRow { target: at(2, 77), noun: "GONE".to_owned(), };
    seed(&db, format!("INSERT INTO {TABLE} [{}] RETURN NONE;", render_row(&key(&[at(2, 77)]), &leftover))).await;
    let (statements, index) = render_ingest(DB, &elements).unwrap();
    assert_eq!(
        index,
        IngestIndex { rows: 8, elements: 8, dangling: 1 }
    );
    for sql in statements {
        seed(&db, sql).await;
    }
    assert!(!ready_on(&db, DB).await.unwrap(), "任务还在写，不用");
    let end = aios_increment::task_end::TaskEnd {
        dbnum: DB,
        target_sesno: 5,
        data: Some(aios_increment::task_end::TaskDataOutcome { confirmed_empty: false, tree_index: Some(index), }),
        target_time: None,
        model: None,
        model_base_sesno: Some(0),
    };
    seed(&db, crate::runtime_exec::task_end::render_task_end_tail(&end)).await;
    assert!(ready_on(&db, DB).await.unwrap(), "收尾那一笔提交就可用");
    let state = state_on(&db, DB).await.unwrap().expect("状态行");
    assert_eq!((state.sesno, state.rows), (5, 8));
    let dangling: Option<i64> = db
        .query(format!("SELECT VALUE dangling FROM ONLY {STATE_TABLE}:{DB};")).await.unwrap().take_serde(0).unwrap();
    assert_eq!(dangling, Some(1));
    assert_eq!(subtree(&db, site).await, set([site, zone, equi, pipe, sube]));
    assert_eq!(subtree(&db, at(2, 77)).await, None, "旧索引行已清掉");
    let report = done(&db).await;
    assert_eq!((report.rows, report.written, report.removed, report.dangling), (8, 0, 0, 1), "整库对账一行都不用改");
}

/// 通道失败清库、核对不通过未写状态行、中途中断（没走到收尾），三种情况下索引都必须不可用。
#[tokio::test]
async fn failed_mismatched_or_interrupted_initialization_never_becomes_ready() {
    let db = database().await;
    let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
    let elements = vec![element(world, None, "WORL"), element(site, Some(world), "SITE"), element(zone, Some(site), "ZONE"),];
    seed(
        &db,
        [pe_row(world, None, "WORL"), pe_row(site, Some(world), "SITE"), pe_row(zone, Some(site), "ZONE"),]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    assert!(ready_on(&db, DB).await.unwrap());
    let (statements, index) = render_ingest(DB, &elements).unwrap();
    assert!(!statements.is_empty());
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 5, 6, WriteIntent::Initialize)).await;
    seed(&db, statements[0].clone()).await;
    for sql in render_wipe(DB) {
        seed(&db, sql).await;
    }
    assert!(!ready_on(&db, DB).await.unwrap(), "通道失败清库后索引不得就绪");

    // 2. 核对不通过（elements 与 pe_count 对不上，收尾传入 tree_index: None）。
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 5, 6, WriteIntent::Initialize)).await;
    for sql in &statements {
        seed(&db, sql.clone()).await;
    }
    let mismatched_end = aios_increment::task_end::TaskEnd {
        dbnum: DB,
        target_sesno: 6,
        data: Some(aios_increment::task_end::TaskDataOutcome { confirmed_empty: false, tree_index: None, }),
        target_time: None,
        model: None,
        model_base_sesno: Some(0),
    };
    seed(&db, crate::runtime_exec::task_end::render_task_end_tail(&mismatched_end)).await;
    assert!(!ready_on(&db, DB).await.unwrap(), "核对不通过未写状态行时不得就绪");
    assert_eq!(state_on(&db, DB).await.unwrap(), None);
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 6, 7, WriteIntent::Initialize)).await;
    for sql in &statements {
        seed(&db, sql.clone()).await;
    }
    assert_ne!(index.rows, 0);
    assert!(!ready_on(&db, DB).await.unwrap(), "未走到收尾写入状态行之前不得就绪");
}

#[test]
fn an_initialization_does_not_index_a_library_the_reconcile_would_skip() {
    let (world, site) = (at(1, 0), at(2, 10));
    assert_eq!(render_ingest(DB, &[element(site, Some(other(1)), "SITE")]).unwrap_err(), "这个库有元素的属主在别的库里");
    assert_eq!(render_ingest(DB, &[element(other(1), None, "SITE")]).unwrap_err(), "有元素的 refno 不属于这个库");
    assert_eq!(
        render_ingest(DB, &[element(world, None, "WORL"), element(at(1, 5), None, "WORL")]).unwrap_err(),
        "这个库有不止一个 WORL"
    );
    let (statements, index) = render_ingest(DB, &[]).unwrap();
    assert_eq!(statements.len(), 1, "空库只清旧行");
    assert_eq!(index, IngestIndex::default());
}

/// WORL 自己、库里没有的节点、有任务在写时都回 `None`，调用方照旧沿 owner 走。
#[tokio::test]
async fn ancestors_come_from_the_index_key_while_the_index_is_usable() {
    let db = database().await;
    let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
    let (equi, sube) = (at(2, 30), at(3, 7));
    let meta = at(1, 1);
    seed(
        &db,
        [
            meta_row(meta, "MNUM"),
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(sube, Some(equi), "SUBE"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    assert_eq!(indexed_ancestors_on(&db, sube).await.unwrap(), None, "没对账之前不可用");
    done(&db).await;
    assert_eq!(
        indexed_ancestors_on(&db, sube).await.unwrap(),
        Some(vec![
            (sube, "SUBE".to_owned()),
            (equi, "EQUI".to_owned()),
            (zone, "ZONE".to_owned()),
            (site, "SITE".to_owned()),
        ])
    );
    assert_eq!(indexed_ancestors_on(&db, meta).await.unwrap(), Some(vec![(meta, "MNUM".to_owned())]));
    assert_eq!(indexed_ancestors_on(&db, world).await.unwrap(), None, "WORL 的键只有 dbnum");
    assert_eq!(indexed_ancestors_on(&db, at(2, 999)).await.unwrap(), None);
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 5, 5, WriteIntent::ModelOnly)).await;
    assert_eq!(indexed_ancestors_on(&db, sube).await.unwrap(), None, "有任务在写时不用");
}

/// 目录库不建；数据还没入库的不建；有两个没删的顶层 WORL 的不建（两个的键都是 `[dbnum]`）；
/// 有行的 `dbnum` 列与它的 id 对不上的不建（按主键圈不全）。原来对好的也作废。
#[tokio::test]
async fn libraries_that_must_not_be_indexed_are_skipped() {
    let db = database().await;
    let (world, second) = (at(1, 0), at(4, 0));
    seed(&db, pe_row(world, None, "WORL")).await;
    watermark(&db, "CATA", 5).await;
    assert_eq!(reconcile_dbnum_on(&db, DB).await.unwrap(), Reconciled::Skipped("不是设计库"));
    watermark(&db, "DESI", 0).await;
    assert_eq!(reconcile_dbnum_on(&db, DB).await.unwrap(), Reconciled::Skipped("数据还没入库"));
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    assert!(ready_on(&db, DB).await.unwrap());
    seed(&db, pe_row(second, None, "WORL")).await;
    assert_eq!(reconcile_dbnum_on(&db, DB).await.unwrap(), Reconciled::Skipped("这个库有不止一个 WORL"));
    assert!(!ready_on(&db, DB).await.unwrap(), "原来对好的也作废");
    seed(&db, format!("UPDATE {} SET deleted = true;", second.to_pe_key())).await;
    let report = done(&db).await;
    assert_eq!((report.elements, report.rows), (2, 1), "已删的 WORL 没有行");
    assert!(ready_on(&db, DB).await.unwrap());

    // 这个库的 id 段里混进一行 `dbnum` 列写着别的库的。
    let intruder = at(2, 5).to_pe_key();
    seed(&db, format!("CREATE {intruder} SET dbnum = 7000, noun = 'SITE', owner = NONE, deleted = false;")).await;
    assert_eq!(reconcile_dbnum_on(&db, DB).await.unwrap(), Reconciled::Skipped("有 pe 行的 dbnum 列与它的 id 对不上"));
    assert!(!ready_on(&db, DB).await.unwrap(), "原来对好的也作废");
    seed(&db, format!("DELETE {intruder};")).await;
    done(&db).await;
    let stray = RefU64::from_two_nums(7000 | (1 << 13), 9).to_pe_key();
    seed(&db, format!("CREATE {stray} SET dbnum = {DB}, noun = 'SITE', owner = NONE, deleted = false;")).await;
    assert_eq!(reconcile_dbnum_on(&db, DB).await.unwrap(), Reconciled::Skipped("有 pe 行的 dbnum 列与它的 id 对不上"));
    assert!(check_dbnum_on(&db, DB).await.is_err());
}

#[tokio::test]
async fn paged_reads_return_the_same_rows_as_one_big_read() {
    let db = database().await;
    let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
    let (equi, pipe, sube, far) = (at(2, 30), at(2, 40), at(3, 7), at(3, 8));
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(pipe, Some(site), "PIPE"),
            pe_row(sube, Some(equi), "SUBE"),
            pe_row(far, Some(equi), "SUBE"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    assert_eq!(pe_segments_on(&db, DB).await.unwrap(), Some(vec![word0_of(DB, 1), word0_of(DB, 2), word0_of(DB, 3)]));

    async fn refnos(db: &Surreal<Any>, page: usize) -> HashSet<RefU64> {
        elements_paged_on(db, DB, page)
            .await
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|element| element.refno)
            .collect()
    }
    let whole = refnos(&db, 1000).await;
    assert_eq!(whole.len(), 7);
    for page in [1, 2, 3, 4] {
        assert_eq!(refnos(&db, page).await, whole, "一页 {page} 行");
    }

    done(&db).await;
    let rows = existing_paged_on(&db, DB, 1000).await.unwrap();
    assert_eq!(rows.len(), 7);
    for page in [1, 2, 3] {
        assert_eq!(existing_paged_on(&db, DB, page).await.unwrap(), rows, "一页 {page} 行");
    }

    let path = path_on(&db, site).await.unwrap().unwrap();
    async fn targets(db: &Surreal<Any>, path: &[i64], first: usize, page: usize) -> HashSet<RefU64> {
        targets_paged_on(db, path, first, page)
            .await
            .unwrap()
            .into_iter()
            .filter_map(latest_refno)
            .collect()
    }
    let under_site = [site, zone, equi, pipe, sube, far].into_iter().collect::<HashSet<_>>();
    assert_eq!(targets(&db, &path, 1000, 1000).await, under_site);
    for (first, page) in [(1, 1), (2, 2), (6, 4), (3, 1000)] {
        assert_eq!(targets(&db, &path, first, page).await, under_site, "先取 {first} 行，一页 {page} 行");
    }
}

#[tokio::test]
async fn a_library_with_an_owner_in_another_library_is_not_indexed() {
    let db = database().await;
    let (world, site) = (at(1, 0), at(2, 10));
    let elsewhere = RefU64::from_two_nums(7000 | (1 << 13), 5);
    seed(
        &db,
        [pe_row(world, None, "WORL"), pe_row(site, Some(elsewhere), "SITE"),]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    assert_eq!(reconcile_dbnum_on(&db, DB).await.unwrap(), Reconciled::Skipped("这个库有元素的属主在别的库里"));
    assert!(!ready_on(&db, DB).await.unwrap());
}

#[tokio::test]
async fn one_design_library_out_of_step_takes_every_index_out_of_use() {
    let db = database().await;
    let (world, site) = (at(1, 0), at(2, 10));
    let (other_world, other_site, hanging) = (other(0), other(10), other(20));
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row_in(OTHER, other_world, None, "WORL"),
            pe_row_in(OTHER, other_site, Some(other_world), "SITE"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    assert!(ready_on(&db, DB).await.unwrap(), "有数据的设计库只有这一个");
    watermark_of(&db, OTHER, "DESI", 3).await;
    assert!(!ready_on(&db, DB).await.unwrap());
    assert_eq!(subtree(&db, site).await, None);
    assert!(aligned_on(&db, DB).await.unwrap(), "这个库自己是对齐的，后台不为它重对");
    done_of(&db, OTHER).await;
    assert!(ready_on(&db, DB).await.unwrap());
    assert!(ready_on(&db, OTHER).await.unwrap());
    assert_eq!(subtree(&db, site).await, set([site]));
    assert_eq!(subtree(&db, other_world).await, set([other_world, other_site]));
    seed(&db, aios_increment::write_state::render_mark_writing(OTHER, 3, 3, WriteIntent::ModelOnly)).await;
    assert!(!ready_on(&db, DB).await.unwrap());
    assert_eq!(subtree(&db, site).await, None);
    seed(&db, aios_increment::write_state::render_mark_finished(OTHER)).await;
    assert!(ready_on(&db, DB).await.unwrap());
    seed(&db, pe_row_in(OTHER, hanging, Some(site), "ZONE")).await;
    watermark_of(&db, OTHER, "DESI", 4).await;
    assert_eq!(reconcile_dbnum_on(&db, OTHER).await.unwrap(), Reconciled::Skipped("这个库有元素的属主在别的库里"));
    assert!(aligned_on(&db, DB).await.unwrap());
    assert_eq!(existing_on(&db, DB).await.unwrap().len(), 2, "这个库的索引行一行没变，里面没有挂在 SITE 底下的那个元素");
    assert!(!ready_on(&db, DB).await.unwrap());
    assert_eq!(subtree(&db, site).await, None, "交回老路，沿边走不会漏");
    seed(&db, format!("DELETE {};", hanging.to_pe_key())).await;
    done_of(&db, OTHER).await;
    assert!(ready_on(&db, DB).await.unwrap());
    watermark_of(&db, 5052, "CATA", 9).await;
    assert!(ready_on(&db, DB).await.unwrap());
    assert!(!ready_on(&db, 5052).await.unwrap());
    assert_eq!(subtree(&db, site).await, set([site]));
}

#[tokio::test]
async fn the_footing_changes_whenever_a_task_starts_or_the_index_is_rebuilt() {
    let db = database().await;
    let (world, site) = (at(1, 0), at(2, 10));
    seed(
        &db,
        [pe_row(world, None, "WORL"), pe_row(site, Some(world), "SITE"),]
        .join("\n"),
    )
    .await;
    assert_eq!(
        Footing::read_on(&db).await.unwrap(),
        Some(Footing { libraries: Vec::new() }),
        "一个有数据的设计库都没有：拍得出来，但哪个库都不在里面"
    );
    assert!(!ready_on(&db, DB).await.unwrap());
    watermark(&db, "DESI", 5).await;
    assert_eq!(Footing::read_on(&db).await.unwrap(), None, "还没对账");
    done(&db).await;
    let first = Footing::read_on(&db).await.unwrap().expect("对齐了");
    assert!(first.covers(DB) && !first.covers(OTHER));
    assert_eq!(Footing::read_on(&db).await.unwrap().as_ref(), Some(&first), "什么都没发生，两张一样");
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 5, 5, WriteIntent::ModelOnly)).await;
    assert_eq!(Footing::read_on(&db).await.unwrap(), None);
    seed(&db, aios_increment::write_state::render_mark_finished(DB)).await;
    let second = Footing::read_on(&db).await.unwrap().expect("收尾后又对齐");
    assert_ne!(second, first);
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 5, 6, WriteIntent::ApplyWindow)).await;
    seed(&db, aios_increment::write_state::render_mark_finished(DB)).await;
    assert_eq!(Footing::read_on(&db).await.unwrap(), None);
    done(&db).await;
    let third = Footing::read_on(&db).await.unwrap().expect("重新对过");
    assert_ne!(third, second);
    assert_eq!(
        state_on(&db, DB).await.unwrap(),
        Some(IndexState { sesno: 5, rows: 2 })
    );
}

fn owner_edge(owner: RefU64, slot: usize, child: RefU64) -> String {
    format!(
        "INSERT RELATION INTO pe_owner [{{ id: pe_owner:[{owner}, {slot}], in: {child}, out: {owner} }}];",
        owner = owner.to_pe_key(),
        child = child.to_pe_key(),
    )
}

/// 库函数 `fn::tree_path` / `fn::subtree` 与后端算的是同一个键、同一棵子树。索引不能用时库函数沿 `pe_owner` 走，
/// 结果相同；`fn::tree_idx_ready` 与 [`ready_on`] 同一个判断。这条测试顺带钉住 common.surql 里那几句在这个引擎上解析得过。
#[tokio::test]
async fn the_database_functions_agree_with_the_backend() {
    let db = database().await;
    crate::store_ops::embedded_surql::define_embedded_functions_on(&db).await.unwrap();
    let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
    let (equi, pipe) = (at(3, 30), at(2, 40));
    let meta = at(1, 1);
    seed(
        &db,
        [
            meta_row(meta, "DBMETA"),
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(pipe, Some(site), "PIPE"),
            owner_edge(world, 0, site),
            owner_edge(site, 0, zone),
            owner_edge(site, 1, pipe),
            owner_edge(zone, 0, equi),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;

    async fn sql_path(db: &Surreal<Any>, refno: RefU64) -> Option<Vec<i64>> {
        let path: Vec<i64> = db
            .query(format!("RETURN fn::tree_path({}) ?? [];", refno.to_pe_key()))
            .await.unwrap().check().unwrap().take_serde(0).unwrap();
        (!path.is_empty()).then_some(path)
    }
    async fn sql_subtree(db: &Surreal<Any>, refno: RefU64) -> HashSet<RefU64> {
        let things: Vec<Thing> = db
            .query(format!("RETURN fn::subtree({});", refno.to_pe_key())).await.unwrap().check().unwrap().take_serde(0).unwrap();
        things.into_iter().filter_map(latest_refno).collect()
    }
    async fn sql_ready(db: &Surreal<Any>) -> bool {
        db.query(format!("RETURN fn::tree_idx_ready({DB});"))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take_serde::<Option<bool>>(0)
            .unwrap()
            .unwrap()
    }

    for refno in [world, site, zone, equi, pipe, meta] {
        assert_eq!(sql_path(&db, refno).await, path_on(&db, refno).await.unwrap(), "{refno}");
    }
    assert_eq!(sql_path(&db, world).await, Some(key(&[])));
    assert_eq!(sql_path(&db, equi).await, Some(key(&[site, zone, equi])));
    assert_eq!(sql_path(&db, meta).await, Some(key(&[meta])));
    assert_eq!(sql_path(&db, at(2, 999)).await, None);
    assert_eq!(path_on(&db, at(2, 999)).await.unwrap(), None);

    // 索引还没建：库函数沿 pe_owner 走。
    assert!(!sql_ready(&db).await);
    let whole = [world, site, zone, equi, pipe].into_iter().collect::<HashSet<_>>();
    let under_site = [site, zone, equi, pipe].into_iter().collect::<HashSet<_>>();
    assert_eq!(sql_subtree(&db, world).await, whole);
    assert_eq!(sql_subtree(&db, site).await, under_site);
    assert!(sql_subtree(&db, at(2, 999)).await.is_empty());
    async fn sql_typed(db: &Surreal<Any>, refno: RefU64, nouns: &str) -> HashSet<RefU64> {
        let things: Vec<Thing> = db
            .query(format!("RETURN fn::find_deep_children_types({}, [{nouns}]);", refno.to_pe_key()))
            .await.unwrap().check().unwrap().take_serde(0).unwrap();
        things.into_iter().filter_map(latest_refno).collect()
    }
    let typed = [equi, pipe].into_iter().collect::<HashSet<_>>();
    assert_eq!(sql_typed(&db, site, "'EQUI', 'PIPE'").await, typed, "沿 pe_owner 走");
    assert!(sql_typed(&db, at(2, 999), "'EQUI'").await.is_empty());

    // 建好之后：库函数走索引，结果与后端相同。拆掉一条 pe_owner 边来证明走的确实是索引。
    done(&db).await;
    assert!(sql_ready(&db).await);
    assert!(ready_on(&db, DB).await.unwrap());
    seed(&db, format!("DELETE {}->pe_owner;", equi.to_pe_key())).await;
    assert_eq!(sql_subtree(&db, world).await, whole, "和 WORL 并排的元数据元素不在 WORL 的子树里");
    assert_eq!(Some(sql_subtree(&db, world).await), subtree(&db, world).await);
    assert_eq!(sql_subtree(&db, site).await, under_site);
    assert_eq!(Some(sql_subtree(&db, zone).await), subtree(&db, zone).await);
    assert_eq!(sql_typed(&db, site, "'EQUI', 'PIPE'").await, typed, "走索引：拆掉的那条边不影响");
    assert_eq!(Some(sql_subtree(&db, meta).await), subtree(&db, meta).await);
    assert_eq!(subtree(&db, meta).await, set([meta]));

    // 键的规则版本不是现在这一版：两边都说不能用（`fn::tree_idx_ready` 里写的数要与 `LAYOUT` 一致）。
    seed(&db, format!("UPDATE {STATE_TABLE}:{DB} SET layout = {};", LAYOUT - 1)).await;
    assert!(!sql_ready(&db).await);
    assert!(!ready_on(&db, DB).await.unwrap());
    seed(&db, format!("UPDATE {STATE_TABLE}:{DB} SET layout = {LAYOUT};")).await;
    assert!(sql_ready(&db).await);
    assert!(ready_on(&db, DB).await.unwrap());
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 5, 5, WriteIntent::ModelOnly)).await;
    assert!(!sql_ready(&db).await);
    assert!(!ready_on(&db, DB).await.unwrap());
    seed(&db, aios_increment::write_state::render_mark_finished(DB)).await;
    assert!(sql_ready(&db).await);
    assert!(ready_on(&db, DB).await.unwrap());

    // 别的设计库没对齐：两边都说不能用，库函数退回沿 pe_owner 走（上面拆掉了 equi 的边，所以走不到它）。
    watermark_of(&db, OTHER, "DESI", 3).await;
    assert!(!sql_ready(&db).await);
    assert!(!ready_on(&db, DB).await.unwrap());
    assert_eq!(sql_subtree(&db, site).await, [site, zone, pipe].into_iter().collect::<HashSet<_>>());
    watermark_of(&db, OTHER, "CATA", 3).await;
    assert!(sql_ready(&db).await);
    assert!(ready_on(&db, DB).await.unwrap());
    assert_eq!(sql_subtree(&db, site).await, under_site);
}

/// WORL 的键是 `[dbnum]`，那一段是整个库。取它的子树时，和它并排的元素（库的元数据元素和它们底下的、属主那一行
#[tokio::test]
async fn the_world_subtree_leaves_out_whatever_sits_beside_the_world() {
    let db = database().await;
    let (world, site, zone, equi) = (at(1, 0), at(2, 10), at(2, 20), at(3, 30));
    let (number, meta, meta_child) = (at(1, 1), at(2, 70), at(2, 71));
    let (orphan, under_orphan) = (at(2, 90), at(2, 91));
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            meta_row(number, "MNUM"),
            meta_row(meta, "DBMETA"),
            pe_row(meta_child, Some(meta), "DBMDAT"),
            pe_row(orphan, Some(at(2, 999)), "ZONE"),
            pe_row(under_orphan, Some(orphan), "EQUI"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    let report = done(&db).await;
    assert_eq!((report.elements, report.rows), (9, 9), "每个没删的元素一行");
    assert_eq!(path_on(&db, world).await.unwrap(), Some(key(&[])));
    assert_eq!(path_on(&db, site).await.unwrap(), Some(key(&[site])));
    assert_eq!(path_on(&db, equi).await.unwrap(), Some(key(&[site, zone, equi])));
    assert_eq!(path_on(&db, meta_child).await.unwrap(), Some(key(&[meta, meta_child])));
    assert_eq!(path_on(&db, under_orphan).await.unwrap(), Some(key(&[orphan, under_orphan])));
    let under_world = set([world, site, zone, equi]);
    assert_eq!(subtree(&db, world).await, under_world);
    for page in [1, 2, 3, 4, 100] {
        let paged = world_targets_paged_on(&db, &key(&[]), world, page)
            .await.unwrap().into_iter().filter_map(latest_refno).collect::<HashSet<_>>();
        assert_eq!(Some(paged), under_world, "一页 {page} 行");
    }
    assert_eq!(existing_on(&db, DB).await.unwrap().len(), 9, "整个库的区间比 WORL 的子树多出并排的那几个");
    assert_eq!(subtree(&db, number).await, set([number]));
    assert_eq!(subtree(&db, meta).await, set([meta, meta_child]));
    assert_eq!(subtree(&db, orphan).await, set([orphan, under_orphan]));
    assert_eq!(subtree(&db, site).await, set([site, zone, equi]));
    seed(&db, format!("UPDATE {} SET deleted = true;", meta.to_pe_key())).await;
    watermark(&db, "DESI", 6).await;
    assert_eq!(done(&db).await.removed, 1);
    assert_eq!(subtree(&db, world).await, under_world);
    seed(&db, format!("UPDATE {} SET deleted = true;", world.to_pe_key())).await;
    watermark(&db, "DESI", 7).await;
    let report = done(&db).await;
    assert_eq!((report.written, report.removed), (0, 1));
    assert_eq!(subtree(&db, world).await, None);
    assert_eq!(subtree(&db, site).await, set([site, zone, equi]));
}

#[tokio::test]
async fn a_state_row_from_another_layout_does_not_count() {
    let db = database().await;
    let (world, site) = (at(1, 0), at(2, 10));
    seed(
        &db,
        [pe_row(world, None, "WORL"), pe_row(site, Some(world), "SITE"),]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    seed(
        &db,
        format!(
            "INSERT INTO {TABLE} [{{ id: [{DB}, {w}], target: {world_pe}, noun: 'WORL' }}, \
             {{ id: [{DB}, {w}, {s}], target: {site_pe}, noun: 'SITE' }}];\n\
             UPSERT {STATE_TABLE}:{DB} SET dbnum = {DB}, sesno = 5, rows = 2, built_at = time::now();",
            w = packed(world),
            s = packed(site),
            world_pe = world.to_pe_key(),
            site_pe = site.to_pe_key(),
        ),
    )
    .await;
    assert_eq!(state_on(&db, DB).await.unwrap(), None);
    assert!(!ready_on(&db, DB).await.unwrap());
    assert_eq!(subtree(&db, site).await, None);
    let report = done(&db).await;
    assert_eq!((report.rows, report.written, report.removed), (2, 2, 2));
    assert_eq!(
        state_on(&db, DB).await.unwrap(),
        Some(IndexState { sesno: 5, rows: 2 })
    );
    assert!(ready_on(&db, DB).await.unwrap());
    assert_eq!(subtree(&db, world).await, set([world, site]));
    let rows = existing_on(&db, DB).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.contains_key(&key(&[])) && rows.contains_key(&key(&[site])));
    seed(&db, format!("UPDATE {STATE_TABLE}:{DB} SET layout = {};", LAYOUT + 1)).await;
    assert!(!ready_on(&db, DB).await.unwrap());
    let again = done(&db).await;
    assert_eq!((again.written, again.removed), (0, 0));
    assert!(ready_on(&db, DB).await.unwrap());
}

#[test]
fn the_upkeep_switch_is_on_unless_switched_off_in_so_many_words() {
    for raw in [None, Some(""), Some("  "), Some("1"), Some("on")] {
        assert!(switch_is_on(raw), "{raw:?}");
    }
    for raw in ["0", "false", "OFF", " no "] {
        assert!(!switch_is_on(Some(raw)), "{raw:?}");
    }
}

fn moved(refno: RefU64, owner: RefU64) -> String {
    format!("UPDATE {} SET owner = {};", refno.to_pe_key(), owner.to_pe_key())
}

fn gone(refno: RefU64) -> String { format!("UPDATE {} SET deleted = true;", refno.to_pe_key()) }

fn retyped(refno: RefU64, noun: &str) -> String { format!("UPDATE {} SET noun = '{noun}';", refno.to_pe_key()) }

/// 改 `pe` 行 → 随手维护索引 → 推进水位的那一笔里写回状态行 → 任务收尾。回维护的结果；`None` = 这一窗没有随手维护。
async fn window(db: &Surreal<Any>, to: i32, changed: &[RefU64], pe_changes: String) -> Option<UpkeepReport> {
    let from = super::dbnum_state::read_on(db, DB).await.unwrap().expect("水位行").applied_sesno;
    seed(db, aios_increment::write_state::render_mark_writing(DB, from, to, WriteIntent::ApplyWindow)).await;
    let upkeep = match try_begin_window_on(db, DB, changed.iter().copied(), SERIAL_WAIT)
        .await
        .unwrap()
    {
        Ok(upkeep) => Some(upkeep),
        Err(reason) => {
            println!("这一窗开工时不随手维护：{reason}");
            None
        }
    };
    if !pe_changes.is_empty() {
        seed(db, pe_changes).await;
    }
    let kept = match upkeep {
        Some(upkeep) => upkeep.finish_on(db).await,
        None => None,
    };
    let restore = kept
        .as_ref()
        .map_or_else(String::new, |kept| render_restore_state(DB, kept.rows));
    seed(
        db,
        format!(
            "BEGIN TRANSACTION;\n\
             UPSERT dbnum_watermark:{DB} SET applied_sesno = {to}, sesno = {to};\n\
             {restore}\n\
             COMMIT TRANSACTION;"
        ),
    )
    .await;
    seed(db, aios_increment::write_state::render_mark_finished(DB)).await;
    kept
}

async fn assert_in_step(db: &Surreal<Any>, what: &str) {
    let parity = check_dbnum_on(db, DB).await.unwrap();
    assert_eq!((parity.missing, parity.extra), (0, 0), "{what}：缺 {:?}，多 {:?}", parity.missing_sample, parity.extra_sample);
    assert!(parity.ready, "{what}：索引现在就能用");
    assert_eq!(
        parity.state.map(|state| state.rows as usize),
        Some(parity.index_rows),
        "{what}：状态行上的行数"
    );
}

#[tokio::test]
async fn a_data_window_changes_only_the_index_rows_it_touched() {
    let db = database().await;
    let (world, site, yard, shed) = (at(1, 0), at(2, 10), at(2, 20), at(2, 21));
    let (equi, sube, pipe, bran) = (at(2, 30), at(2, 31), at(2, 40), at(3, 41));
    let meta = at(1, 1);
    seed(
        &db,
        [
            meta_row(meta, "MNUM"),
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(yard, Some(site), "ZONE"),
            pe_row(shed, Some(site), "ZONE"),
            pe_row(equi, Some(yard), "EQUI"),
            pe_row(sube, Some(equi), "SUBE"),
            pe_row(pipe, Some(yard), "PIPE"),
            pe_row(bran, Some(pipe), "BRAN"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    let built = done(&db).await;
    assert_eq!((built.rows, built.dangling), (9, 0));
    let new_box = at(3, 50);
    let kept = window(
        &db,
        6,
        &[new_box, equi, pipe, sube],
        [pe_row(new_box, Some(equi), "BOX"), retyped(pipe, "HVAC"), gone(sube),]
        .join("\n"),
    )
    .await.expect("开工时索引对齐着，随手维护");
    assert_eq!(
        (kept.changed, kept.written, kept.removed, kept.moved, kept.rows),
        (4, 2, 1, 0, 9),
        "写的是新增的 box 和换了类型的 pipe，删的是 sube"
    );
    assert_in_step(&db, "窗口一").await;
    assert_eq!(
        state_on(&db, DB).await.unwrap(),
        Some(IndexState { sesno: 6, rows: 9 })
    );
    assert!(aligned_on(&db, DB).await.unwrap(), "后台看一眼：对齐着，不用对账");
    assert_eq!(subtree(&db, yard).await, set([yard, equi, new_box, pipe, bran]));
    let kept = window(&db, 7, &[yard, site, shed], moved(yard, shed)).await.expect("随手维护");
    assert_eq!((kept.moved, kept.written, kept.removed, kept.rows), (1, 5, 5, 9), "yard 和它名下四个没变的子孙换了前缀");
    assert_in_step(&db, "窗口二").await;
    assert_eq!(path_on(&db, bran).await.unwrap(), Some(key(&[site, shed, yard, pipe, bran])));
    assert_eq!(subtree(&db, shed).await, set([shed, yard, equi, new_box, pipe, bran]));
    let tube = at(3, 60);
    let kept = window(
        &db,
        8,
        &[pipe, yard, equi, new_box, tube, site, shed, bran],
        [moved(pipe, site), moved(yard, site), gone(equi), gone(new_box), pe_row(tube, Some(bran), "TUBI"),]
        .join("\n"),
    )
    .await.expect("随手维护");
    assert_eq!((kept.written, kept.removed, kept.moved, kept.rows), (4, 5, 5, 8));
    assert_in_step(&db, "窗口三").await;
    assert_eq!(path_on(&db, tube).await.unwrap(), Some(key(&[site, pipe, bran, tube])));
    assert_eq!(subtree(&db, site).await, set([site, yard, shed, pipe, bran, tube]));
    assert_eq!(subtree(&db, world).await.map(|all| all.len()), Some(7));
    let kept = window(&db, 9, &[], String::new()).await.expect("随手维护");
    assert_eq!((kept.changed, kept.written, kept.removed, kept.rows), (0, 0, 0, 8));
    assert_in_step(&db, "窗口四").await;
    assert_eq!(
        state_on(&db, DB).await.unwrap(),
        Some(IndexState { sesno: 9, rows: 8 })
    );
}

/// 搬一棵大子树：它窗口前的那一段区间分几页读，删和写分几句发。页故意压到 100 行；
/// 1201 行过了一句写的上限（[`WRITE_ROWS`]）和两句删的上限（[`DELETE_KEYS`]）。
#[tokio::test]
async fn a_moved_subtree_bigger_than_a_page_goes_over_page_by_page() {
    const PAIRS: u32 = 600;
    const MOVED_ROWS: usize = 1 + 2 * PAIRS as usize;
    const PAGE: usize = 100;
    const _: () = assert!(MOVED_ROWS > WRITE_ROWS && MOVED_ROWS > 2 * DELETE_KEYS && MOVED_ROWS > 12 * PAGE);
    let db = database().await;
    let (world, near, far, zone) = (at(1, 0), at(2, 1), at(2, 2), at(2, 3));
    // zone 底下 600 个 EQUI，每个 EQUI 底下一个 BOX。
    let mut rows = vec![
        pe_row(world, None, "WORL"),
        pe_row(near, Some(world), "SITE"),
        pe_row(far, Some(world), "SITE"),
        pe_row(zone, Some(near), "ZONE"),
    ];
    let mut under_zone = HashSet::from([zone]);
    for index in 0..PAIRS {
        let (equi, boxe) = (at(3, 2 * index), at(3, 2 * index + 1));
        rows.push(pe_row(equi, Some(zone), "EQUI"));
        rows.push(pe_row(boxe, Some(equi), "BOX"));
        under_zone.extend([equi, boxe]);
    }
    seed(&db, rows.join("\n")).await;
    watermark(&db, "DESI", 5).await;
    let built = done(&db).await;
    assert_eq!((built.rows, built.dangling), (3 + MOVED_ROWS, 0));
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 5, 6, WriteIntent::ApplyWindow)).await;
    let mut upkeep = begin_window_on(&db, DB, [zone, near, far]).await.expect("开工时索引对齐着，随手维护");
    upkeep.page = PAGE;
    seed(&db, moved(zone, far)).await;
    let kept = upkeep.finish_on(&db).await.expect("随手维护");
    assert_eq!(
        (kept.moved, kept.written, kept.removed, kept.rows),
        (1, MOVED_ROWS, MOVED_ROWS, (3 + MOVED_ROWS) as u64),
        "zone 和它名下的每一行都换了前缀"
    );
    seed(
        &db,
        format!(
            "BEGIN TRANSACTION;\n\
             UPSERT dbnum_watermark:{DB} SET applied_sesno = 6, sesno = 6;\n\
             {}\n\
             COMMIT TRANSACTION;",
            render_restore_state(DB, kept.rows)
        ),
    )
    .await;
    seed(&db, aios_increment::write_state::render_mark_finished(DB)).await;
    assert_in_step(&db, "搬完大子树").await;
    assert_eq!(subtree(&db, near).await, set([near]));
    let mut under_far = under_zone.clone();
    under_far.insert(far);
    assert_eq!(subtree(&db, far).await, Some(under_far));
    assert_eq!(subtree(&db, zone).await, Some(under_zone));
}

#[tokio::test]
async fn windows_the_upkeep_cannot_follow_are_left_to_the_full_reconcile() {
    let db = database().await;
    let (world, site, zone, equi) = (at(1, 0), at(2, 10), at(2, 20), at(2, 30));
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    let first = at(2, 31);
    assert_eq!(window(&db, 6, &[first], pe_row(first, Some(zone), "EQUI")).await, None);
    assert!(!ready_on(&db, DB).await.unwrap(), "状态行没有写回");
    assert_eq!(done(&db).await.dangling, 0);
    assert_in_step(&db, "整库对过").await;
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 6, 6, WriteIntent::ModelOnly)).await;
    seed(&db, aios_increment::write_state::render_mark_finished(DB)).await;
    let second = at(2, 32);
    assert!(window(&db, 7, &[second], pe_row(second, Some(zone), "EQUI")).await.is_some());
    assert_in_step(&db, "模型任务之后的数据窗口").await;
    let third = at(2, 33);
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 7, 8, WriteIntent::ApplyWindow)).await;
    let abandoned = begin_window_on(&db, DB, [third]).await;
    assert!(abandoned.is_some());
    seed(&db, pe_row(third, Some(zone), "EQUI")).await;
    drop(abandoned);
    seed(&db, aios_increment::write_state::render_mark_finished(DB)).await;
    assert!(!ready_on(&db, DB).await.unwrap());
    assert_eq!(window(&db, 8, &[third], retyped(third, "BOX")).await, None);
    done(&db).await;
    assert_in_step(&db, "失败之后重来再整库对过").await;
    let stray = at(2, 40);
    assert_eq!(window(&db, 9, &[stray], pe_row(stray, Some(at(2, 999)), "ZONE")).await, None);
    assert_eq!(done(&db).await.dangling, 1);
    assert_in_step(&db, "有属主行缺失的元素").await;
    let fourth = at(2, 34);
    assert_eq!(window(&db, 10, &[fourth], pe_row(fourth, Some(zone), "EQUI")).await, None, "库里有属主行缺失的元素，不随手维护");
    seed(&db, pe_row(at(2, 999), Some(site), "ZONE")).await;
    let report = done(&db).await;
    assert_eq!(report.dangling, 0);
    assert_eq!((report.written, report.removed), (3, 1), "新入库的属主、上一窗新增的、换到属主名下的 stray");
    assert_in_step(&db, "属主入库之后").await;
    let abroad = at(2, 41);
    assert_eq!(window(&db, 11, &[abroad], pe_row(abroad, Some(other(5)), "ZONE")).await, None);
    assert_eq!(reconcile_dbnum_on(&db, DB).await.unwrap(), Reconciled::Skipped("这个库有元素的属主在别的库里"));
    seed(&db, moved(abroad, zone)).await;
    done(&db).await;
    assert_in_step(&db, "跨库的属主改回来之后").await;
    assert_eq!(window(&db, 12, &[zone], moved(zone, equi)).await, None);
    done(&db).await;
    seed(&db, moved(zone, site)).await;
    watermark(&db, "DESI", 13).await;
    done(&db).await;
    assert_in_step(&db, "环解开之后").await;
    let second_world = at(4, 0);
    assert_eq!(window(&db, 14, &[second_world], pe_row(second_world, None, "WORL")).await, None);
    assert_eq!(reconcile_dbnum_on(&db, DB).await.unwrap(), Reconciled::Skipped("这个库有不止一个 WORL"));
    seed(&db, gone(second_world)).await;
    done(&db).await;
    assert_eq!(window(&db, 15, &[world], gone(world)).await, None);
    done(&db).await;
    assert_in_step(&db, "WORL 删了之后").await;
    seed(&db, format!("UPDATE {} SET deleted = false;", world.to_pe_key())).await;
    watermark(&db, "DESI", 16).await;
    done(&db).await;
    assert!(window(&db, 17, &[world], String::new()).await.is_some());
    assert_in_step(&db, "WORL 只改了属性").await;
    assert_eq!(window(&db, 18, &[other(7)], String::new()).await, None);
    done(&db).await;
    assert_in_step(&db, "最后").await;
}

/// 全局对账互斥锁按 `dbnum` 隔离：持有邻库锁时不阻塞当前库窗口，仅持有同库锁时拒入 `Duration::ZERO` 窗口。
#[tokio::test]
async fn reconcile_lock_blocks_only_the_same_dbnum() {
    const LOCK_DB: u32 = 7995;
    let lock_at = |extent: u32, ref1: u32| RefU64::from_two_nums(LOCK_DB | (extent << 13), ref1);
    let db = database().await;
    let (world, site, zone, equi) = (lock_at(1, 0), lock_at(2, 10), lock_at(2, 20), lock_at(2, 30));
    seed(
        &db,
        [
            pe_row_in(LOCK_DB, world, None, "WORL"),
            pe_row_in(LOCK_DB, site, Some(world), "SITE"),
            pe_row_in(LOCK_DB, zone, Some(site), "ZONE"),
            pe_row_in(LOCK_DB, equi, Some(zone), "EQUI"),
        ]
        .join("\n"),
    )
    .await;
    watermark_of(&db, LOCK_DB, "DESI", 18).await;
    done_of(&db, LOCK_DB).await;

    seed(&db, aios_increment::write_state::render_mark_writing(LOCK_DB, 18, 19, WriteIntent::ApplyWindow)).await;
    let other_reconciling = reconcile_lock(LOCK_DB + 1).lock_owned().await;
    let window_with_other = begin_window_within_on(&db, LOCK_DB, [equi], Duration::ZERO).await;
    assert!(window_with_other.is_some());
    drop(window_with_other);
    drop(other_reconciling);
    seed(&db, aios_increment::write_state::render_mark_finished(LOCK_DB)).await;
    done_of(&db, LOCK_DB).await;

    seed(&db, aios_increment::write_state::render_mark_writing(LOCK_DB, 18, 19, WriteIntent::ApplyWindow)).await;
    let reconciling = reconcile_lock(LOCK_DB).lock_owned().await;
    assert!(begin_window_within_on(&db, LOCK_DB, [equi], Duration::ZERO).await.is_none());
    drop(reconciling);
    seed(&db, aios_increment::write_state::render_mark_finished(LOCK_DB)).await;
    done_of(&db, LOCK_DB).await;
}

#[tokio::test]
async fn random_windows_leave_the_index_as_a_full_rebuild_would() {
    struct Dice(u64);
    impl Dice {
        fn roll(&mut self, sides: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % sides as u64) as usize
        }
    }
    struct Node {
        owner: Option<RefU64>,
        deleted: bool,
    }
    fn is_under(nodes: &std::collections::BTreeMap<RefU64, Node>, refno: RefU64, ancestor: RefU64) -> bool {
        let mut current = Some(refno);
        while let Some(node) = current {
            if node == ancestor {
                return true;
            }
            current = nodes[&node].owner;
        }
        false
    }

    for start in [0x9E37_79B9_7F4A_7C15_u64, 0x2545_F491_4F6C_DD1D, 20_261_202] {
        let db = database().await;
        let mut dice = Dice(start);
        let world = at(1, 0);
        let mut nodes = std::collections::BTreeMap::new();
        nodes.insert(
            world,
            Node { owner: None, deleted: false, },
        );
        let mut serial = 0u32;
        let mut rows = vec![pe_row(world, None, "WORL")];
        for _ in 0..40 {
            let owners = nodes.keys().copied().collect::<Vec<_>>();
            let owner = owners[dice.roll(owners.len())];
            serial += 1;
            let refno = at(2, serial);
            nodes.insert(
                refno,
                Node { owner: Some(owner), deleted: false, },
            );
            rows.push(pe_row(refno, Some(owner), "ZONE"));
        }
        seed(&db, rows.join("\n")).await;
        watermark(&db, "DESI", 5).await;
        done(&db).await;
        for round in 0..25 {
            let mut changed = BTreeSet::new();
            let mut sql = Vec::new();
            for _ in 0..1 + dice.roll(6) {
                let all = nodes.keys().copied().collect::<Vec<_>>();
                let pick = all[dice.roll(all.len())];
                match dice.roll(6) {
                    0 | 1 => {
                        serial += 1;
                        let refno = at(3, serial);
                        nodes.insert(
                            refno,
                            Node { owner: Some(pick), deleted: false, },
                        );
                        sql.push(pe_row(refno, Some(pick), "EQUI"));
                        changed.extend([refno, pick]);
                    }
                    2 if pick != world => {
                        let whole_branch = dice.roll(2) == 0;
                        for refno in all {
                            if refno == pick || (whole_branch && is_under(&nodes, refno, pick))
                            {
                                nodes.get_mut(&refno).unwrap().deleted = true;
                                sql.push(gone(refno));
                                changed.insert(refno);
                            }
                        }
                    }
                    3 if pick != world => {
                        sql.push(retyped(pick, &format!("N{round}")));
                        changed.insert(pick);
                    }
                    4 if pick != world => {
                        let owner = all[dice.roll(all.len())];
                        if !is_under(&nodes, owner, pick) {
                            nodes.get_mut(&pick).unwrap().owner = Some(owner);
                            sql.push(moved(pick, owner));
                            changed.extend([pick, owner]);
                        }
                    }
                    5 if nodes[&pick].deleted => {
                        nodes.get_mut(&pick).unwrap().deleted = false;
                        sql.push(format!("UPDATE {} SET deleted = false;", pick.to_pe_key()));
                        changed.insert(pick);
                    }
                    _ => {}
                }
            }
            let what = format!("种子 {start:#x} 第 {round} 窗");
            let changed = changed.into_iter().collect::<Vec<_>>();
            let kept = window(&db, 6 + round, &changed, sql.join("\n")).await;
            assert!(kept.is_some(), "{what}：没有随手维护");
            assert_in_step(&db, &what).await;
        }
    }
}

#[tokio::test]
async fn subtree_rows_filters_by_noun_excludes_world_metadata_and_rejects_tombstone_root() {
    let db = database().await;
    let (world, site, equi, box1, box2, meta, meta_box) = (
        at(1, 0),
        at(2, 10),
        at(2, 20),
        at(2, 21),
        at(2, 22),
        at(1, 1),
        at(1, 2),
    );
    let dead_site = at(2, 99);
    seed(
        &db,
        [
            meta_row(meta, "MNUM"),
            pe_row(meta_box, Some(meta), "BOX"),
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(equi, Some(site), "EQUI"),
            pe_row(box1, Some(equi), "BOX"),
            pe_row(box2, Some(equi), "BOX"),
            pe_row(dead_site, Some(world), "SITE"),
            format!("UPDATE {} SET deleted = true;", dead_site.to_pe_key()),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    for page in [1usize, 2, 10] {
        let (_, boxes) = subtree_rows_with_depth_paged_on(&db, world, Some(&["BOX"]), page).await.unwrap().expect("indexed");
        let box_set: HashSet<RefU64> = boxes.into_iter().map(|(_, r, _)| r).collect();
        assert_eq!(box_set, HashSet::from([box1, box2]), "page={page}");
    }

    let empty = subtree_rows_on(&db, equi, Some(&[])).await.unwrap().expect("live root");
    assert!(empty.is_empty());
    assert!(subtree_rows_on(&db, dead_site, Some(&["BOX"])).await.unwrap().is_none());
}

#[tokio::test]
async fn visible_and_neg_inst_queries_match_bran_hang_and_geo_noun_semantics() {
    let db = database().await;
    let (world, site, equi, box1, bran, elbo, deep_under_elbo, nbox) = (
        at(1, 0),
        at(2, 10),
        at(2, 20),
        at(2, 21),
        at(2, 30),
        at(2, 31),
        at(2, 32),
        at(2, 22),
    );
    let dead_sub = at(2, 23);
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(equi, Some(site), "EQUI"),
            pe_row(box1, Some(equi), "BOX"),
            pe_row(nbox, Some(equi), "NBOX"),
            pe_row(dead_sub, Some(equi), "BOX"),
            format!("UPDATE {} SET deleted = true;", dead_sub.to_pe_key()),
            pe_row(bran, Some(site), "BRAN"),
            pe_row(elbo, Some(bran), "ELBO"),
            pe_row(deep_under_elbo, Some(elbo), "SPCO"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    let site_vis: HashSet<RefnoEnum> = visible_inst_refnos_on(&db, RefnoEnum::from(site))
        .await.unwrap().unwrap().into_iter().collect();
    assert_eq!(site_vis, HashSet::from([RefnoEnum::from(bran), RefnoEnum::from(elbo), RefnoEnum::from(box1),]));
    let bran_vis: HashSet<RefnoEnum> = visible_inst_refnos_on(&db, RefnoEnum::from(bran))
        .await.unwrap().unwrap().into_iter().collect();
    assert_eq!(bran_vis, HashSet::from([RefnoEnum::from(bran), RefnoEnum::from(elbo)]));
    let elbo_vis = visible_inst_refnos_on(&db, RefnoEnum::from(elbo)).await.unwrap().unwrap();
    assert_eq!(elbo_vis, vec![RefnoEnum::from(elbo)]);
    let site_negs: HashSet<RefnoEnum> = neg_inst_refnos_on(&db, RefnoEnum::from(site))
        .await.unwrap().unwrap().into_iter().collect();
    assert_eq!(site_negs, HashSet::from([RefnoEnum::from(nbox)]));
}

#[tokio::test]
async fn equip_targets_respects_max_depth_and_stops_descending_at_equi_valv_floor() {
    let db = database().await;
    let (
        world,
        site,
        zone,
        equi,
        nested_valve_in_equi,
        pipe,
        bran,
        valv,
        deeper_under_valv,
        sbfr,
        deep_equi,
    ) = (
        at(1, 0),
        at(2, 10),
        at(2, 20),
        at(2, 21),
        at(2, 22),
        at(2, 30),
        at(2, 31),
        at(2, 32),
        at(2, 33),
        at(2, 40),
        at(2, 41),
    );
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(nested_valve_in_equi, Some(equi), "VALV"),
            pe_row(pipe, Some(zone), "PIPE"),
            pe_row(bran, Some(pipe), "BRAN"),
            pe_row(valv, Some(bran), "VALV"),
            pe_row(deeper_under_valv, Some(valv), "EQUI"),
            pe_row(sbfr, Some(zone), "SBFR"),
            pe_row(deep_equi, Some(sbfr), "EQUI"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    let found: HashSet<(RefU64, String)> = equip_targets_on(&db, site, 4).await.unwrap().unwrap().into_iter().collect();
    assert_eq!(found, HashSet::from([(equi, "EQUI".to_owned()), (valv, "VALV".to_owned()), (deep_equi, "EQUI".to_owned()),]));
    let shallow: HashSet<(RefU64, String)> = equip_targets_on(&db, site, 2).await.unwrap().unwrap().into_iter().collect();
    assert_eq!(shallow, HashSet::from([(equi, "EQUI".to_owned())]));
}

#[tokio::test]
async fn deep_children_filter_inst_and_spre_match_predicate_with_and_without_skip_exist() {
    let db = database().await;
    let (world, site, equi, box_new, box_gen, valv_new, valv_gen, valv_spre_gen) = (
        at(1, 0),
        at(2, 10),
        at(2, 20),
        at(2, 21),
        at(2, 22),
        at(2, 30),
        at(2, 31),
        at(2, 32),
    );
    let box_new_pe = box_new.to_pe_key();
    let box_gen_pe = box_gen.to_pe_key();
    let valv_new_pe = valv_new.to_pe_key();
    let valv_gen_pe = valv_gen.to_pe_key();
    let valv_spre_gen_pe = valv_spre_gen.to_pe_key();
    seed(
        &db,
        format!(
            "{world_pe}\n{site_pe}\n{eq_pe}\n{bn}\n{bg}\n{vn}\n{vg}\n{vsg}\n\
             CREATE SPRE:⟨1_1⟩ SET noun = 'SPCO';\n\
             CREATE CATR:⟨1_2⟩ SET noun = 'SCOM';\n\
             CREATE BOX:{bn_id} SET SPRE = NONE;\n\
             CREATE BOX:{bg_id} SET SPRE = NONE;\n\
             CREATE VALV:{vn_id} SET SPRE = SPRE:⟨1_1⟩;\n\
             CREATE VALV:{vg_id} SET SPRE = NONE, CATR = CATR:⟨1_2⟩;\n\
             CREATE VALV:{vsg_id} SET SPRE = SPRE:⟨1_1⟩, CATR = NONE;\n\
             UPDATE {box_new_pe} SET refno = BOX:{bn_id};\n\
             UPDATE {box_gen_pe} SET refno = BOX:{bg_id};\n\
             UPDATE {valv_new_pe} SET refno = VALV:{vn_id};\n\
             UPDATE {valv_gen_pe} SET refno = VALV:{vg_id};\n\
             UPDATE {valv_spre_gen_pe} SET refno = VALV:{vsg_id};\n\
             RELATE {box_gen_pe}->inst_relate->inst_info:⟨g1⟩;\n\
             RELATE {valv_gen_pe}->inst_relate->inst_info:⟨g2⟩;\n\
             RELATE {valv_spre_gen_pe}->inst_relate->inst_info:⟨g3⟩;",
            world_pe = pe_row(world, None, "WORL"),
            site_pe = pe_row(site, Some(world), "SITE"),
            eq_pe = pe_row(equi, Some(site), "EQUI"),
            bn = pe_row(box_new, Some(equi), "BOX"),
            bg = pe_row(box_gen, Some(equi), "BOX"),
            vn = pe_row(valv_new, Some(site), "VALV"),
            vg = pe_row(valv_gen, Some(site), "VALV"),
            vsg = pe_row(valv_spre_gen, Some(site), "VALV"),
            bn_id = box_new.0,
            bg_id = box_gen.0,
            vn_id = valv_new.0,
            vg_id = valv_gen.0,
            vsg_id = valv_spre_gen.0,
        ),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    let boxes_all = deep_children_by_noun_filter_inst_on(&db, &[RefnoEnum::from(site)], &["BOX"], false).await.unwrap();
    assert_eq!(boxes_all, BTreeSet::from([RefnoEnum::from(box_new), RefnoEnum::from(box_gen)]));
    let boxes_unbuilt = deep_children_by_noun_filter_inst_on(&db, &[RefnoEnum::from(site)], &["BOX"], true).await.unwrap();
    assert_eq!(boxes_unbuilt, BTreeSet::from([RefnoEnum::from(box_new)]));
    let spre_all = deep_children_filter_spre_on(&db, &[RefnoEnum::from(site)], false).await.unwrap();
    assert_eq!(
        spre_all,
        HashSet::from([RefnoEnum::from(valv_new), RefnoEnum::from(valv_gen), RefnoEnum::from(valv_spre_gen),])
    );
    let spre_unbuilt = deep_children_filter_spre_on(&db, &[RefnoEnum::from(site)], true).await.unwrap();
    assert_eq!(spre_unbuilt, HashSet::from([RefnoEnum::from(valv_new)]));
    let all_deep = multi_filter_deep_children_on(&db, &[RefnoEnum::from(site)], &[]).await.unwrap();
    assert_eq!(
        all_deep,
        HashSet::from([
            RefnoEnum::from(site),
            RefnoEnum::from(equi),
            RefnoEnum::from(box_new),
            RefnoEnum::from(box_gen),
            RefnoEnum::from(valv_new),
            RefnoEnum::from(valv_gen),
            RefnoEnum::from(valv_spre_gen),
        ])
    );
}

#[tokio::test]
async fn resolve_nodes_for_generation_roots_scans_minimal_prefix_and_falls_back_on_tombstone_ancestor() {
    let db = database().await;
    let (world, site, zone, equi, box1, dead_zone, child_under_dead, mnum) = (
        at(1, 0),
        at(2, 10),
        at(2, 20),
        at(2, 30),
        at(2, 31),
        at(2, 40),
        at(2, 41),
        at(2, 50),
    );
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(box1, Some(equi), "BOX"),
            pe_row(dead_zone, Some(site), "ZONE"),
            format!("UPDATE {} SET deleted = true;", dead_zone.to_pe_key()),
            pe_row(child_under_dead, Some(dead_zone), "BOX"),
            pe_row(mnum, None, "MNUM"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    let map = resolve_nodes_for_generation_roots_on(
        &db,
        &[RefnoEnum::from(zone), RefnoEnum::from(equi), RefnoEnum::from(box1), RefnoEnum::from(mnum),],
    )
    .await.unwrap().expect("all live ancestors present");
    assert_eq!(map.get(&box1), Some(&(Some(equi), "BOX".to_owned())));
    assert_eq!(map.get(&equi), Some(&(Some(zone), "EQUI".to_owned())));
    assert_eq!(map.get(&zone), Some(&(Some(site), "ZONE".to_owned())));
    assert_eq!(map.get(&site), Some(&(Some(world), "SITE".to_owned())));
    assert_eq!(map.get(&world), Some(&(None, "WORL".to_owned())));
    assert_eq!(map.get(&mnum), Some(&(None, "MNUM".to_owned())));
    let fallback = resolve_nodes_for_generation_roots_on(&db, &[RefnoEnum::from(child_under_dead)]).await.unwrap();
    assert!(fallback.is_none(), "属主为墓碑时缺少树行，必须返回 None 交回 pe 链表核实");
}

#[tokio::test]
async fn incremental_window_upkeep_immediately_reflects_in_new_tree_idx_deep_queries_and_root_resolution() {
    let db = database().await;
    let (world, site, zone_a, zone_b, equi, box1, nbox1, bran, elbo) = (
        at(1, 0),
        at(2, 10),
        at(2, 20),
        at(2, 21),
        at(2, 30),
        at(2, 31),
        at(2, 32),
        at(2, 40),
        at(2, 41),
    );
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone_a, Some(site), "ZONE"),
            pe_row(zone_b, Some(site), "ZONE"),
            pe_row(equi, Some(zone_a), "EQUI"),
            pe_row(box1, Some(equi), "BOX"),
            pe_row(bran, Some(zone_a), "BRAN"),
            pe_row(elbo, Some(bran), "ELBO"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    let win_sql = [moved(equi, zone_b), pe_row(nbox1, Some(equi), "NBOX"), gone(elbo),]
    .join("\n");
    let kept = window(&db, 6, &[equi, zone_b, nbox1, elbo], win_sql).await;
    assert!(kept.is_some(), "增量窗口应随手维护 tree_idx");
    let zone_a_vis: HashSet<RefnoEnum> = visible_inst_refnos_on(&db, RefnoEnum::from(zone_a))
        .await.unwrap().unwrap().into_iter().collect();
    assert_eq!(zone_a_vis, HashSet::from([RefnoEnum::from(bran)]));
    let zone_b_vis: HashSet<RefnoEnum> = visible_inst_refnos_on(&db, RefnoEnum::from(zone_b))
        .await.unwrap().unwrap().into_iter().collect();
    assert_eq!(zone_b_vis, HashSet::from([RefnoEnum::from(box1)]));
    let zone_b_neg: HashSet<RefnoEnum> = neg_inst_refnos_on(&db, RefnoEnum::from(zone_b))
        .await.unwrap().unwrap().into_iter().collect();
    assert_eq!(zone_b_neg, HashSet::from([RefnoEnum::from(nbox1)]));
    let zone_b_eq = equip_targets_on(&db, zone_b, 4).await.unwrap().unwrap();
    assert_eq!(zone_b_eq, vec![(equi, "EQUI".to_owned())]);
    assert!(equip_targets_on(&db, zone_a, 4).await.unwrap().unwrap().is_empty());
    let nodes = resolve_nodes_for_generation_roots_on(&db, &[RefnoEnum::from(nbox1), RefnoEnum::from(box1)])
    .await.unwrap().unwrap();
    assert_eq!(nodes.get(&equi), Some(&(Some(zone_b), "EQUI".to_owned())));
    assert_eq!(nodes.get(&nbox1), Some(&(Some(equi), "NBOX".to_owned())));
}

#[tokio::test]
async fn subtree_with_generation_context_matches_edges_and_pe_across_world_site_branch_and_member() {
    let db = database().await;
    let (world, site, zone, equi, box1, bran, elbo, dead_zone, child_under_dead, mnum) = (
        at(1, 0),
        at(2, 10),
        at(2, 20),
        at(2, 30),
        at(2, 31),
        at(2, 40),
        at(2, 41),
        at(2, 50),
        at(2, 51),
        at(2, 60),
    );
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(box1, Some(equi), "BOX"),
            pe_row(bran, Some(zone), "BRAN"),
            pe_row(elbo, Some(bran), "ELBO"),
            pe_row(mnum, None, "MNUM"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    let world_ctx = subtree_with_generation_context_on(&db, world).await.unwrap().expect("WORL context");
    assert_eq!(
        world_ctx.subtree.into_iter().collect::<HashSet<_>>(),
        HashSet::from([world, site, zone, equi, box1, bran, elbo])
    );
    assert!(!world_ctx.nodes.contains_key(&mnum));
    assert_eq!(world_ctx.nodes.get(&site), Some(&(Some(world), "SITE".to_owned())));
    let site_ctx = subtree_with_generation_context_on(&db, site).await.unwrap().expect("SITE context");
    assert_eq!(site_ctx.subtree.into_iter().collect::<HashSet<_>>(), HashSet::from([site, zone, equi, box1, bran, elbo]));
    assert_eq!(site_ctx.nodes.get(&world), Some(&(None, "WORL".to_owned())));
    assert_eq!(site_ctx.nodes.get(&site), Some(&(Some(world), "SITE".to_owned())));
    assert_eq!(site_ctx.nodes.get(&box1), Some(&(Some(equi), "BOX".to_owned())));
    let equi_ctx = subtree_with_generation_context_on(&db, equi).await.unwrap().expect("EQUI context");
    assert_eq!(equi_ctx.subtree.into_iter().collect::<HashSet<_>>(), HashSet::from([equi, box1]));
    assert_eq!(equi_ctx.nodes.get(&zone), Some(&(Some(site), "ZONE".to_owned())));
    assert_eq!(equi_ctx.nodes.get(&equi), Some(&(Some(zone), "EQUI".to_owned())));
    let elbo_ctx = subtree_with_generation_context_on(&db, elbo).await.unwrap().expect("ELBO context");
    assert_eq!(elbo_ctx.subtree, vec![elbo]);
    assert_eq!(elbo_ctx.nodes.get(&bran), Some(&(Some(zone), "BRAN".to_owned())));
    assert_eq!(elbo_ctx.nodes.get(&zone), Some(&(Some(site), "ZONE".to_owned())));
    assert_eq!(elbo_ctx.nodes.get(&site), Some(&(Some(world), "SITE".to_owned())));
    assert_eq!(elbo_ctx.nodes.get(&world), Some(&(None, "WORL".to_owned())));
    let db_tomb = database().await;
    seed(
        &db_tomb,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(dead_zone, Some(site), "ZONE"),
            format!("UPDATE {} SET deleted = true;", dead_zone.to_pe_key()),
            pe_row(child_under_dead, Some(dead_zone), "BOX"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db_tomb, "DESI", 5).await;
    done(&db_tomb).await;
    assert!(subtree_with_generation_context_on(&db_tomb, dead_zone).await.unwrap().is_none());
    assert!(subtree_with_generation_context_on(&db_tomb, child_under_dead).await.unwrap().is_none());
    let tomb_site_ctx = subtree_with_generation_context_on(&db_tomb, site)
        .await.unwrap().expect("live site prunes unreachable descendants under tombstones");
    assert_eq!(tomb_site_ctx.subtree.into_iter().collect::<HashSet<_>>(), HashSet::from([site, zone, equi]));
    assert!(!tomb_site_ctx.nodes.contains_key(&dead_zone));
    assert!(!tomb_site_ctx.nodes.contains_key(&child_under_dead));
    assert_eq!(tomb_site_ctx.nodes.get(&world), Some(&(None, "WORL".to_owned())));
    let tomb_world_ctx = subtree_with_generation_context_on(&db_tomb, world)
        .await.unwrap().expect("live world prunes unreachable descendants under tombstones");
    assert_eq!(tomb_world_ctx.subtree.into_iter().collect::<HashSet<_>>(), HashSet::from([world, site, zone, equi]));
    assert!(!tomb_world_ctx.nodes.contains_key(&dead_zone));
    assert!(!tomb_world_ctx.nodes.contains_key(&child_under_dead));
    let tomb_equi_ctx = subtree_with_generation_context_on(&db_tomb, equi).await.unwrap().expect("live equi under live zone");
    assert_eq!(tomb_equi_ctx.subtree, vec![equi]);
}

#[tokio::test]
async fn subtree_owner_noun_fast_falls_back_to_paged_when_full() {
    let db = database().await;
    let (world, site, zone, equi, box1, box2) = (at(1, 0), at(2, 10), at(2, 20), at(2, 30), at(2, 31), at(2, 32));
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(zone, Some(site), "ZONE"),
            pe_row(equi, Some(zone), "EQUI"),
            pe_row(box1, Some(equi), "BOX"),
            pe_row(box2, Some(equi), "BOX"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    let path = path_on(&db, site).await.unwrap().expect("site path");
    let fast = subtree_owner_noun_fast_on(&db, &path, Some(world), 100, 10).await.unwrap();
    let fallback = subtree_owner_noun_fast_on(&db, &path, Some(world), 2, 2).await.unwrap();
    assert_eq!(fast.len(), 5);
    assert_eq!(fast.into_iter().collect::<HashSet<_>>(), fallback.into_iter().collect::<HashSet<_>>());
}

#[tokio::test]
async fn resolve_nodes_for_generation_roots_bails_early_on_scattered_leaves() {
    let db = database().await;
    let world = at(1, 0);
    let site = at(2, 10);
    let zone = at(2, 20);
    let mut sql = vec![pe_row(world, None, "WORL"), pe_row(site, Some(world), "SITE"), pe_row(zone, Some(site), "ZONE"),];
    let mut leaves = Vec::new();
    for idx in 0..9u32 {
        let equi = at(2, 100 + idx * 2);
        let leaf = at(2, 101 + idx * 2);
        sql.push(pe_row(equi, Some(zone), "EQUI"));
        sql.push(pe_row(leaf, Some(equi), "BOX"));
        leaves.push(RefnoEnum::from(leaf));
    }
    seed(&db, sql.join("\n")).await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    assert!(
        resolve_nodes_for_generation_roots_on(&db, &leaves).await.unwrap().is_none(),
        "9+ scattered leaves without shared ancestor in input should abort early to fallback"
    );
}

#[tokio::test]
async fn equip_targets_excludes_orphan_under_deleted_container_and_path_skips_tombstone_root() {
    let db = database().await;
    let (world, site, live_zone, dead_zone, live_equi, orphan_equi) = (
        at(1, 0),
        at(2, 10),
        at(2, 20),
        at(2, 21),
        at(2, 30),
        at(2, 31),
    );
    seed(
        &db,
        [
            pe_row(world, None, "WORL"),
            pe_row(site, Some(world), "SITE"),
            pe_row(live_zone, Some(site), "ZONE"),
            pe_row(dead_zone, Some(site), "ZONE"),
            format!("UPDATE {} SET deleted = true;", dead_zone.to_pe_key()),
            pe_row(live_equi, Some(live_zone), "EQUI"),
            pe_row(orphan_equi, Some(dead_zone), "EQUI"),
        ]
        .join("\n"),
    )
    .await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    assert!(path_on(&db, dead_zone).await.unwrap().is_none(), "deleted root should short-circuit at hop 0");
    let found = equip_targets_on(&db, site, 4).await.unwrap().unwrap();
    assert_eq!(found, vec![(live_equi, "EQUI".to_owned())]);
    let (batch_hits, batch_fallback) = equip_targets_batch_on(
        &db,
        &[RefnoEnum::from(live_zone), RefnoEnum::from(dead_zone)],
        4,
        8,
    )
    .await.unwrap();
    assert_eq!(batch_hits, vec![(live_equi, "EQUI".to_owned())]);
    assert_eq!(batch_fallback, vec![RefnoEnum::from(dead_zone)]);
    let (sub_hits, sub_fallback) = subtrees_on(&db, &[RefnoEnum::from(live_zone), RefnoEnum::from(dead_zone)], 8)
    .await.unwrap();
    assert_eq!(sub_hits.into_iter().collect::<HashSet<_>>(), HashSet::from([live_zone, live_equi]));
    assert_eq!(sub_fallback, vec![RefnoEnum::from(dead_zone)]);
}

#[tokio::test]
async fn paths_on_batches_multi_hop_and_matches_deep_chain_edge_cases() {
    let db = database().await;
    let world = at(1, 0);
    let site = at(2, 10);
    let orphan_child = at(2, 20);
    let missing_owner = at(2, 999);
    let cyc_a = at(2, 30);
    let cyc_b = at(2, 31);
    let mut sql = vec![
        pe_row(world, None, "WORL"),
        pe_row(site, Some(world), "SITE"),
        pe_row(orphan_child, Some(missing_owner), "ZONE"),
        pe_row(cyc_a, Some(cyc_b), "ZONE"),
        pe_row(cyc_b, Some(cyc_a), "EQUI"),
    ];

    // 构造一条 22 层链（跨 16 跳边界，测试多轮续爬）以及一条 66 层链（超过 64 层上限必须回 None）。
    let mut prev = site;
    let mut chain_22 = Vec::new();
    for idx in 0..22u32 {
        let node = at(2, 100 + idx);
        sql.push(pe_row(node, Some(prev), if idx == 21 { "EQUI" } else { "ZONE" }));
        chain_22.push(node);
        prev = node;
    }

    let mut deep_prev = site;
    for idx in 0..66u32 {
        let node = at(2, 500 + idx);
        sql.push(pe_row(node, Some(deep_prev), "ZONE"));
        deep_prev = node;
    }

    seed(&db, sql.join("\n")).await;
    watermark(&db, "DESI", 7).await;
    done(&db).await;
    let leaf_22 = *chain_22.last().unwrap();
    let leaf_66 = at(2, 565);
    let missing_node = at(2, 888);
    let batch = paths_on(&db, &[world, site, orphan_child, cyc_a, leaf_22, leaf_66, missing_node]).await.unwrap();
    assert_eq!(batch.get(&world), Some(&vec![i64::from(DB)]));
    assert_eq!(batch.get(&site), Some(&vec![i64::from(DB), packed(site)]));
    assert_eq!(batch.get(&orphan_child), Some(&vec![i64::from(DB), packed(orphan_child)]));
    assert_eq!(batch.get(&cyc_a), Some(&vec![i64::from(DB), packed(cyc_b), packed(cyc_a)]));
    let mut expected_22 = vec![i64::from(DB), packed(site)];
    expected_22.extend(chain_22.iter().copied().map(packed));
    assert_eq!(batch.get(&leaf_22), Some(&expected_22));
    assert!(!batch.contains_key(&leaf_66), ">64 hops must bail out");
    assert!(!batch.contains_key(&missing_node), "missing node omitted");
    let zone_under_site = chain_22[0];
    let (hits, fallback) = equip_targets_batch_on(&db, &[RefnoEnum::from(leaf_22), RefnoEnum::from(zone_under_site)], 4, 100)
    .await.unwrap();
    assert!(fallback.is_empty());
    assert_eq!(hits, vec![(leaf_22, "EQUI".to_owned())]);
    seed(&db, format!("UPSERT {}:{} SET dbnum = {DB};", aios_increment::write_state::WRITE_STATE_TABLE, DB)).await;
    let footing = Footing::read_on(&db).await.unwrap().expect("footing ready");
    assert!(footing.covers(DB));
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 7, 8, WriteIntent::ApplyWindow)).await;
    assert!(Footing::read_on(&db).await.unwrap().is_none());
}

/// `fn::ancestors` / `fn::find_ancestor_type` / `fn::find_ancestor_types` / `fn::default_full_name`
/// 常规路径优先走 `tree_idx`（不受 `fn::ancestor` 9 跳截断，且破坏 `pe.owner` 仍能查出），
/// 仅历史版本记录或显式请求 `WORL` 时才退回备用 `fn::ancestor`。
#[tokio::test]
async fn ancestor_db_functions_prefer_tree_idx_and_fallback_only_when_needed() {
    let db = database().await;
    crate::store_ops::embedded_surql::define_embedded_functions_on(&db).await.unwrap();
    let (world, site, zone) = (at(1, 0), at(2, 10), at(2, 20));
    let mut stmts = vec![
        format!(
            "CREATE {} SET dbnum = {DB}, noun = 'WORL', name = '/*', deleted = false;",
            world.to_pe_key()
        ),
        format!(
            "CREATE {} SET dbnum = {DB}, noun = 'SITE', name = '/SITE-A', owner = {}, deleted = false;",
            site.to_pe_key(),
            world.to_pe_key()
        ),
        format!(
            "CREATE {} SET dbnum = {DB}, noun = 'ZONE', name = '/ZONE-A', owner = {}, deleted = false;",
            zone.to_pe_key(),
            site.to_pe_key()
        ),
    ];
    // 14 层深链（同时超过 9 跳 fn::ancestor 与 12 跳 fn::tree_path 上限）
    let mut prev = zone;
    let mut deep_chain = Vec::new();
    for i in 1..=13u32 {
        let node = at(2, 100 + i);
        let noun = if i == 13 { "ELBO" } else { "SUBS" };
        stmts.push(format!(
            "CREATE {} SET dbnum = {DB}, noun = '{noun}', name = '', owner = {}, deleted = false;",
            node.to_pe_key(),
            prev.to_pe_key()
        ));
        stmts.push(owner_edge(prev, 0, node));
        deep_chain.push(node);
        prev = node;
    }
    let deep_leaf = *deep_chain.last().unwrap();
    // name 字段缺失（NONE，而非 ''）的无名子树，验证 fn::default_full_name 不会拼出前导 " OF ..."
    let none_parent = at(2, 301);
    let none_leaf = at(2, 302);
    stmts.push(format!(
        "CREATE {} SET dbnum = {DB}, noun = 'SUBS', owner = {}, deleted = false;",
        none_parent.to_pe_key(),
        zone.to_pe_key()
    ));
    stmts.push(format!(
        "CREATE {} SET dbnum = {DB}, noun = 'ELBO', owner = {}, deleted = false;",
        none_leaf.to_pe_key(),
        none_parent.to_pe_key()
    ));
    stmts.push(owner_edge(zone, 1, none_parent));
    stmts.push(owner_edge(none_parent, 0, none_leaf));
    let deleted_leaf = at(2, 303);
    stmts.push(format!(
        "CREATE {} SET dbnum = {DB}, noun = 'ELBO', name = '', owner = {}, deleted = true;",
        deleted_leaf.to_pe_key(),
        deep_leaf.to_pe_key()
    ));
    seed(&db, stmts.join("\n")).await;
    watermark(&db, "DESI", 5).await;
    done(&db).await;
    assert!(ready_on(&db, DB).await.unwrap());

    // 历史版本记录（record::id 为数组），验证仅此场景退回备用 fn::ancestor 保留历史 id
    let hist_owner = format!("pe:['{}', 3]", zone);
    let hist_leaf = format!("pe:['{}', 3]", deep_leaf);
    seed(
        &db,
        format!(
            "CREATE {hist_owner} SET dbnum = {DB}, noun = 'ZONE', name = '/HIST-ZONE', deleted = false;\n\
             CREATE {hist_leaf} SET dbnum = {DB}, noun = 'ELBO', name = '', owner = {hist_owner}, deleted = false;"
        ),
    )
    .await;
    let found_site: Option<Thing> = db
        .query(format!("RETURN fn::find_ancestor_type({}, 'SITE');", deep_leaf.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(found_site.and_then(latest_refno), Some(site));
    let found_types: Vec<Thing> = db
        .query(format!("RETURN fn::find_ancestor_types({}, ['ZONE', 'SITE']);", deep_leaf.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(found_types.into_iter().filter_map(latest_refno).collect::<Vec<_>>(), vec![zone, site]);

    // 2) 破坏深链上层 pe.owner 证明走的是 tree_idx 而非备用 fn::ancestor
    seed(&db, format!("UPDATE {} SET owner = pe:0_0;", deep_chain[0].to_pe_key())).await;
    let ancestors: Vec<Thing> = db
        .query(format!("RETURN fn::ancestors({});", deep_leaf.to_pe_key())).await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(ancestors.first().cloned().and_then(latest_refno), Some(deep_leaf));
    assert_eq!(ancestors.last().cloned().and_then(latest_refno), Some(site));
    let found_site_after_break: Option<Thing> = db
        .query(format!("RETURN fn::find_ancestor_type({}, 'SITE');", deep_leaf.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(found_site_after_break.and_then(latest_refno), Some(site));
    let full_name: String = db
        .query(format!("RETURN fn::default_full_name({});", deep_leaf.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde::<Option<String>>(0).unwrap().unwrap_or_default();
    assert!(full_name.contains("/SITE-A"), "default_full_name 应走 tree_idx 拿到被破坏 owner 之上的 SITE: {full_name}");
    seed(&db, format!("UPDATE {} SET owner = {};", deep_chain[0].to_pe_key(), zone.to_pe_key())).await;
    let found_world: Option<Thing> = db
        .query(format!("RETURN fn::find_ancestor_type({}, 'WORL');", zone.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(found_world.and_then(latest_refno), Some(world));
    let hist_owner_ref = RefnoEnum::SesRef(aios_core::RefnoSesno::new(zone, 3));
    let hist_leaf_ref = RefnoEnum::SesRef(aios_core::RefnoSesno::new(deep_leaf, 3));
    let hist_ancestors: Vec<Thing> = db
        .query(format!("RETURN fn::ancestors({hist_leaf});")).await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(hist_ancestors.into_iter().map(RefnoEnum::from).collect::<Vec<_>>(), vec![hist_leaf_ref, hist_owner_ref]);
    let hist_zone: Option<Thing> = db
        .query(format!("RETURN fn::find_ancestor_type({hist_leaf}, 'ZONE');"))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(hist_zone.map(RefnoEnum::from), Some(hist_owner_ref));
    let hist_types: Vec<Thing> = db
        .query(format!("RETURN fn::find_ancestor_types({hist_leaf}, ['ELBO', 'ZONE']);"))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(hist_types.into_iter().map(RefnoEnum::from).collect::<Vec<_>>(), vec![hist_leaf_ref, hist_owner_ref]);

    //    而向下 fn::tree_idx_ready 仍保持全设计库口径为 false
    watermark_of(&db, OTHER, "DESI", 3).await;
    let db_ready: bool = db
        .query(format!("RETURN fn::tree_idx_db_ready({DB});"))
        .await.unwrap().check().unwrap().take_serde::<Option<bool>>(0).unwrap().unwrap();
    let all_ready: bool = db
        .query(format!("RETURN fn::tree_idx_ready({DB});"))
        .await.unwrap().check().unwrap().take_serde::<Option<bool>>(0).unwrap().unwrap();
    assert!(db_ready);
    assert!(!all_ready);
    let site_while_other_behind: Option<Thing> = db
        .query(format!("RETURN fn::find_ancestor_type({}, 'SITE');", deep_leaf.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(site_while_other_behind.and_then(latest_refno), Some(site));

    // 5) name 缺失（NONE）的无名链，fn::default_full_name 必须正常定位到具名祖先且无前导 " OF "
    let none_full_name: String = db
        .query(format!("RETURN fn::default_full_name({});", none_leaf.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde::<Option<String>>(0).unwrap().unwrap_or_default();
    assert!(
        !none_full_name.starts_with(" OF ") && none_full_name.contains("/SITE-A"),
        "name=NONE 时不应拼出前导 OF 或丢失具名祖先: {none_full_name}"
    );
    let deleted_anc: Vec<Thing> = db
        .query(format!("RETURN fn::ancestors({});", deleted_leaf.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert!(!deleted_anc.is_empty());
    let _deleted_find: Option<Thing> = db
        .query(format!("RETURN fn::find_ancestor_type({}, 'SITE');", deleted_leaf.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();

    // 7) 哨兵 pe:0_0 存在且自环、以及 dbnum = NULL / 自环节点在索引不可用时均不得抛错
    let null_db_node = at(2, 304);
    let self_cycle = at(2, 305);
    seed(
        &db,
        format!(
            "CREATE pe:0_0 SET owner = pe:0_0, noun = 'NONE';\n\
             CREATE {} SET dbnum = NULL, noun = 'ELBO', owner = {}, deleted = false;\n\
             CREATE {} SET dbnum = {DB}, noun = 'SUBS', owner = {}, deleted = false;\n\
             UPDATE {} SET owner = pe:0_0;",
            null_db_node.to_pe_key(),
            zone.to_pe_key(),
            self_cycle.to_pe_key(),
            self_cycle.to_pe_key(),
            world.to_pe_key(),
        ),
    )
    .await;
    let null_db_site: Option<Thing> = db
        .query(format!("RETURN fn::find_ancestor_type({}, 'SITE');", null_db_node.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(null_db_site.and_then(latest_refno), Some(site));
    let path_without_zero: Vec<i64> = db
        .query(format!("RETURN fn::tree_path({});", zone.to_pe_key())).await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(path_without_zero, key(&[site, zone]));

    // 8) 索引不可用时（写标记置位）：深链（>12 跳）与自环节点均退回不抛错的备用 fn::ancestor
    seed(&db, aios_increment::write_state::render_mark_writing(DB, 5, 6, WriteIntent::ApplyWindow)).await;
    assert!(!ready_on(&db, DB).await.unwrap());
    let unready_site: Option<Thing> = db
        .query(format!("RETURN fn::find_ancestor_type({}, 'SITE');", deep_chain[0].to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(unready_site.and_then(latest_refno), Some(site));
    let _unready_deep_no_throw: Option<Thing> = db
        .query(format!("RETURN fn::find_ancestor_type({}, 'SITE');", deep_leaf.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    let cycle_anc: Vec<Thing> = db
        .query(format!("RETURN fn::ancestors({});", self_cycle.to_pe_key())).await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(cycle_anc.first().cloned().and_then(latest_refno), Some(self_cycle));
    let unready_types: Vec<Thing> = db
        .query(format!("RETURN fn::find_ancestor_types({}, ['ZONE', 'SITE']);", deep_chain[0].to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(unready_types.into_iter().filter_map(latest_refno).collect::<Vec<_>>(), vec![zone, site]);

    // 批量 SELECT 场景（含哨兵、墓碑、正常行）不得整句中止
    let bulk_sites: Vec<Option<Thing>> = db
        .query(format!(
            "SELECT VALUE fn::find_ancestor_type(id, 'SITE') FROM [{}, {}, pe:0_0];",
            deep_chain[0].to_pe_key(),
            deleted_leaf.to_pe_key(),
        ))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(bulk_sites[0].clone().and_then(latest_refno), Some(site));
    assert!(bulk_sites[2].is_none());
    let missing_one: Option<Thing> = db
        .query("RETURN fn::find_ancestor_type(pe:2_999999, 'SITE');").await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert!(missing_one.is_none());
    let missing_many: Vec<Thing> = db
        .query("RETURN fn::find_ancestor_types(pe:2_999999, ['SITE']);").await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert!(missing_many.is_empty());
}

#[tokio::test]
async fn v4_surql_multihop_functions_use_tree_idx_and_match_fallback() {
    let db = database().await;
    super::super::embedded_surql::define_embedded_functions_on(&db).await.unwrap();
    let world = at(2, 0);
    let site = at(2, 10);
    let zone = at(2, 20);
    let equi = at(2, 30);
    let sube = at(2, 40);
    let box1 = at(2, 50);
    let pane1 = at(2, 60);
    let beside = at(2, 70);
    let mut deep_chain = Vec::new();
    for i in 0..14u32 {
        deep_chain.push(at(2, 100 + i));
    }

    let mut stmts = vec![
        pe_row(world, None, "WORL"),
        pe_row(site, Some(world), "SITE"),
        pe_row(zone, Some(site), "ZONE"),
        pe_row(equi, Some(zone), "EQUI"),
        pe_row(sube, Some(equi), "SUBE"),
        pe_row(box1, Some(sube), "BOX"),
        pe_row(pane1, Some(zone), "PANE"),
        pe_row(beside, Some(at(2, 999)), "SITE"),
        owner_edge(world, 0, site),
        owner_edge(site, 0, zone),
        owner_edge(zone, 0, equi),
        owner_edge(equi, 0, sube),
        owner_edge(sube, 0, box1),
        owner_edge(zone, 1, pane1),
        owner_edge(zone, 2, deep_chain[0]),
    ];
    for i in 0..deep_chain.len() {
        let owner = if i == 0 { zone } else { deep_chain[i - 1] };
        stmts.push(pe_row(deep_chain[i], Some(owner), "BRAN"));
        if i > 0 {
            stmts.push(owner_edge(deep_chain[i - 1], 0, deep_chain[i]));
        }
    }
    seed(&db, stmts.join("\n")).await;

    // 仅写旧版 sesno（不写 applied_sesno）验证 legacy 水位兼容。
    seed(&db, format!("UPSERT dbnum_watermark:{DB} SET dbnum = {DB}, db_type = 'DESI', sesno = 10;")).await;
    let _ = done(&db).await;
    let ready: Vec<bool> = db
        .query(format!("RETURN [fn::tree_idx_db_ready({DB}), fn::tree_idx_ready({DB})];"))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(ready, vec![true, true]);
    let deep_leaf = *deep_chain.last().unwrap();
    let with_world: Vec<Thing> = db
        .query(format!("RETURN fn::ancestors_with_world({});", deep_leaf.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    let with_world_refnos: Vec<RefU64> = with_world.into_iter().filter_map(latest_refno).collect();
    let mut expected_anc: Vec<RefU64> = deep_chain.iter().copied().rev().collect();
    expected_anc.extend([zone, site, world]);
    assert_eq!(with_world_refnos, expected_anc);
    let world_anc: Vec<Thing> = db
        .query(format!("RETURN fn::ancestors({});", world.to_pe_key())).await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(world_anc.into_iter().filter_map(latest_refno).collect::<Vec<_>>(), vec![world]);

    // fn::subtree 对 >12 跳子树走 tree_idx 不抛错，且 WORL 剔除 beside。
    let deep_sub: Vec<Thing> = db
        .query(format!("RETURN fn::subtree({});", zone.to_pe_key())).await.unwrap().check().unwrap().take_serde(0).unwrap();
    let deep_sub_set: BTreeSet<RefU64> = deep_sub.into_iter().filter_map(latest_refno).collect();
    assert!(deep_sub_set.contains(&deep_leaf));
    assert!(deep_sub_set.contains(&box1));
    let world_boxes: Vec<Thing> = db
        .query(format!("RETURN fn::find_deep_children_type({}, 'BOX');", world.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(world_boxes.into_iter().filter_map(latest_refno).collect::<Vec<_>>(), vec![box1]);
    let world_sites: Vec<Thing> = db
        .query(format!("RETURN fn::find_deep_children_types({}, ['SITE']);", world.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(world_sites.into_iter().filter_map(latest_refno).collect::<Vec<_>>(), vec![site]);
    let no_match: Vec<Thing> = db
        .query(format!("RETURN fn::find_deep_children_types({}, ['NO_SUCH_NOUN']);", equi.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert!(no_match.is_empty());
    let d12_indexed: Vec<Thing> = db
        .query(format!("RETURN fn::subtree_depth({}, 1, 2);", equi.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(d12_indexed.into_iter().filter_map(latest_refno).collect::<BTreeSet<_>>(), BTreeSet::from([sube, box1]));
    let missing_d0: Vec<Thing> = db
        .query("RETURN fn::subtree_depth(pe:2_999999, 0, 2);").await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert!(missing_d0.is_empty());

    // 已删中间容器下的孤儿孙件在 tree_idx 路径也不得混入 fn::subtree_depth。
    let dead_sube = at(2, 42);
    let orphan_box = at(2, 52);
    seed(
        &db,
        format!(
            "CREATE {} SET dbnum = {DB}, noun = 'SUBE', owner = {}, deleted = true;\n\
             {}\n\
             UPSERT dbnum_watermark:{DB} SET dbnum = {DB}, db_type = 'DESI', sesno = 11;",
            dead_sube.to_pe_key(),
            equi.to_pe_key(),
            pe_row(orphan_box, Some(dead_sube), "BOX"),
        ),
    )
    .await;
    let _ = done(&db).await;
    let d12_no_orphan: Vec<Thing> = db
        .query(format!("RETURN fn::subtree_depth({}, 1, 2);", equi.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(
        d12_no_orphan.into_iter().filter_map(latest_refno).collect::<BTreeSet<_>>(),
        BTreeSet::from([sube, box1]),
        "已删 SUBE 下的孤儿 BOX 不得进入 fn::subtree_depth"
    );
    let d3_indexed: Vec<Thing> = db
        .query(format!("RETURN fn::subtree_depth({}, 3, 3);", site.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(
        d3_indexed.into_iter().filter_map(latest_refno).collect::<BTreeSet<_>>(),
        BTreeSet::from([sube, deep_chain[1]])
    );

    // 撤销 tree_idx_state 后回退路径与索引路径结果一致。
    seed(&db, format!("DELETE tree_idx_state:{DB};")).await;
    let d12_fallback: Vec<Thing> = db
        .query(format!("RETURN fn::subtree_depth({}, 1, 2);", equi.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(d12_fallback.into_iter().filter_map(latest_refno).collect::<BTreeSet<_>>(), BTreeSet::from([sube, box1]));
    let d3_fallback: Vec<Thing> = db
        .query(format!("RETURN fn::subtree_depth({}, 3, 3);", site.to_pe_key()))
        .await.unwrap().check().unwrap().take_serde(0).unwrap();
    assert_eq!(
        d3_fallback.into_iter().filter_map(latest_refno).collect::<BTreeSet<_>>(),
        BTreeSet::from([sube, deep_chain[1]])
    );
}

#[tokio::test]
async fn step3_batch_helpers_and_staging_isolation() {
    let db = database().await;
    let world = at(2, 0);
    let site = at(2, 10);
    let frmw = at(2, 20);
    let cwall = at(2, 30);
    let pane_direct = at(2, 31);
    let pane_nested = at(2, 41);
    let equi = at(2, 50);
    let live_sube = at(2, 51);
    let live_box = at(2, 52);
    let dead_sube = at(2, 53);
    let orphan_box = at(2, 54);
    let stmts = [
        pe_row(world, None, "WORL"),
        pe_row(site, Some(world), "SITE"),
        pe_row(frmw, Some(site), "FRMW"),
        pe_row(cwall, Some(frmw), "CWALL"),
        pe_row(pane_direct, Some(frmw), "PANE"),
        pe_row(pane_nested, Some(cwall), "PANE"),
        pe_row(equi, Some(site), "EQUI"),
        pe_row(live_sube, Some(equi), "SUBE"),
        pe_row(live_box, Some(live_sube), "BOX"),
        format!(
            "CREATE {} SET dbnum = {DB}, noun = 'SUBE', owner = {}, deleted = true;",
            dead_sube.to_pe_key(),
            equi.to_pe_key()
        ),
        pe_row(orphan_box, Some(dead_sube), "BOX"),
        owner_edge(world, 0, site),
        owner_edge(site, 0, frmw),
        owner_edge(frmw, 0, cwall),
        owner_edge(frmw, 1, pane_direct),
        owner_edge(cwall, 0, pane_nested),
        owner_edge(site, 1, equi),
        owner_edge(equi, 0, live_sube),
        owner_edge(live_sube, 0, live_box),
    ];
    seed(&db, stmts.join("\n")).await;
    watermark(&db, "DESI", 10).await;
    done(&db).await;
    assert_eq!(indexed_ancestor_refnos_on(&db, live_box).await.unwrap(), Some(vec![live_box, live_sube, equi, site]));
    let (ancs, rest) = batch_ancestors_on(&db, &[RefnoEnum::from(live_box), RefnoEnum::from(dead_sube)], 100).await.unwrap();
    assert_eq!(rest, vec![RefnoEnum::from(dead_sube)]);
    assert_eq!(
        ancs.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([
            RefnoEnum::from(live_box),
            RefnoEnum::from(live_sube),
            RefnoEnum::from(equi),
            RefnoEnum::from(site),
            RefnoEnum::from(world),
        ])
    );
    let (room_panels, room_rest) = subtree_depth_nouns_batch_on(
        &db,
        &[RefnoEnum::from(frmw)],
        SubtreeDepthQuery {
            min_depth: 1,
            max_depth: 2,
            nouns: Some(&["PANE"]),
            max_roots: 100,
            respect_staging: false,
            require_live_depth1_parent: false,
        },
    )
    .await.unwrap();
    assert!(room_rest.is_empty());
    assert_eq!(
        room_panels[&RefnoEnum::from(frmw)].iter().copied().collect::<BTreeSet<_>>(),
        BTreeSet::from([pane_direct, pane_nested])
    );
    let (equip_children, equip_rest) = subtree_depth_nouns_batch_on(
        &db,
        &[RefnoEnum::from(equi)],
        SubtreeDepthQuery {
            min_depth: 1,
            max_depth: 2,
            nouns: None,
            max_roots: 100,
            respect_staging: true,
            require_live_depth1_parent: true,
        },
    )
    .await.unwrap();
    assert!(equip_rest.is_empty());
    assert_eq!(
        equip_children[&RefnoEnum::from(equi)].iter().copied().collect::<BTreeSet<_>>(),
        BTreeSet::from([live_sube, live_box]),
        "已删 SUBE 下的孤儿 BOX 不得混入设备子孙"
    );
    let stage_db = database().await;
    let ctx = aios_core::rs_surreal::staging::StagingReadContext::new(stage_db, "test_stage");
    aios_core::rs_surreal::staging::with_staging_reads(ctx, async {
        assert_eq!(indexed_ancestors_on(&db, live_box).await.unwrap(), None);
        assert_eq!(indexed_ancestor_refnos_on(&db, live_box).await.unwrap(), None);
        assert_eq!(visible_inst_refnos_on(&db, RefnoEnum::from(equi)).await.unwrap(), None);
        let (hits, fb) = equip_targets_batch_on(&db, &[RefnoEnum::from(site)], 4, 100).await.unwrap();
        assert!(hits.is_empty());
        assert_eq!(fb, vec![RefnoEnum::from(site)]);
        let (sub_hits, sub_fb) = subtrees_on(&db, &[RefnoEnum::from(frmw)], 100).await.unwrap();
        assert!(sub_fb.is_empty());
        assert!(sub_hits.contains(&pane_nested));
    })
    .await;
}
