use super::*;
use super::super::*;


/// 分支重置必须**连盒带变换一起删**，而且删在关系行之前。
///
/// 管身的 `aabb` / `trans` 按身份做键（`GeometryId::ImpliedTube` 的 SHA-256），插入又一律
/// `INSERT IGNORE`：只删关系行的话，同一条槽位下一轮插出来的关系仍指向那条没被覆盖的旧
/// 变换，几何永远停在第一次发布的值。2026-09-18 实测就是这样——库里那条 `trans` 被手工
/// 改成 999mm 之后，`/model/ensure force=true` 整根重生成也没把它写回来。
#[test]
fn a_branch_reset_clears_the_tube_boxes_and_transforms_before_the_relations() {
    let sql = render_tube_branch_resets(&[RefNo::new(24381, 103320)]);
    let pointers = sql
        .find("DELETE $tube_reset_24381_103320.map(|$row| $row.aabb);")
        .expect(&format!("盒要顺指针删: {sql}"));
    let transforms = sql
        .find("DELETE $tube_reset_24381_103320.map(|$row| $row.world_trans);")
        .expect(&format!("变换要顺指针删: {sql}"));
    let relations = sql
        .find("DELETE (SELECT VALUE id FROM tubi_relate WHERE in = pe:⟨24381_103320⟩);")
        .expect(&format!(
            "关系行按 id 点删，连没登记成边的历史行一起走: {sql}"
        ));
    assert!(
        pointers < relations && transforms < relations,
        "指针要在关系行之前捞出来删，否则读到的是空集: {sql}"
    );
    assert!(
        sql.contains(
            "FROM tubi_relate WHERE in = pe:⟨24381_103320⟩ AND aabb != NONE AND world_trans != NONE"
        ),
        "指针查询走 idx_tubi_relate_in，并挡住没有指针的历史行: {sql}"
    );
    assert!(
        !sql.contains("->tubi_relate"),
        "图遍历漏掉没登记成边的历史行，INSERT RELATION IGNORE 会把旧槽位留下: {sql}"
    );
}


/// 普通 `INSERT` 写下的 `tubi_relate` 不是图边。按 `pe->tubi_relate` 删会漏掉它，
/// 同槽位的 `INSERT RELATION IGNORE` 再把旧 mesh 留下——BRAN 上 HSTU / HPOS 重算了，
/// 画面仍是第一次发布的管。没有指针的历史行也要能删掉，且不能因 `DELETE NONE` 把事务打失败。
#[tokio::test]
async fn a_branch_reset_deletes_tubi_rows_that_were_not_graph_edges() {
    let db = surreal_mem().await;
    db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
        .await
        .unwrap()
        .check()
        .unwrap();
    db.query(
        "INSERT INTO aabb [{id:aabb:oldbox,d:1},{id:aabb:edgebox,d:1},{id:aabb:keepbox,d:1}];\n\
         INSERT INTO trans [{id:trans:oldtrans,d:1},{id:trans:edgetrans,d:1},{id:trans:keeptrans,d:1}];\n\
         INSERT INTO tubi_relate [\
           {id:tubi_relate:[pe:⟨24381_103320⟩,0],in:pe:⟨24381_103320⟩,out:inst_geo:mesh1,\
            aabb:aabb:oldbox,world_trans:trans:oldtrans},\
           {id:tubi_relate:[pe:⟨24381_103320⟩,1],in:pe:⟨24381_103320⟩,out:inst_geo:mesh1}];\n\
         INSERT RELATION INTO tubi_relate [\
           {id:tubi_relate:[pe:⟨24381_103320⟩,2],in:pe:⟨24381_103320⟩,out:inst_geo:edgemesh,\
            aabb:aabb:edgebox,world_trans:trans:edgetrans},\
           {id:tubi_relate:[pe:⟨24381_999⟩,0],in:pe:⟨24381_999⟩,out:inst_geo:mesh1,\
            aabb:aabb:keepbox,world_trans:trans:keeptrans}];",
    )
    .await
    .unwrap()
    .check()
    .unwrap();

    let sql = render_tube_branch_resets(&[RefNo::new(24381, 103320)]);
    let predicated = assert_delete_block_never_iterates_a_table(&db, &sql, &[]).await;
    assert_eq!(
        predicated.len(),
        2,
        "指针查询与按 id 删关系各走一次 idx_tubi_relate_in: {predicated:?}"
    );

    db.query(publication_transaction(&sql))
        .await
        .unwrap()
        .check()
        .unwrap();

    let ids: Vec<String> = db
        .query("SELECT VALUE <string>id FROM aabb, trans, tubi_relate;")
        .await
        .unwrap()
        .check()
        .unwrap()
        .take(0)
        .unwrap();
    let survivors = ids.into_iter().collect::<BTreeSet<_>>();
    assert!(
        survivors.iter().all(|id| !id.contains("24381_103320")),
        "这根分支的非边行、缺指针行、图边行都要消失: {survivors:?}"
    );
    assert!(
        survivors.iter().any(|id| id.contains("24381_999")),
        "邻支的管不动: {survivors:?}"
    );
    assert!(
        !survivors.iter().any(|id| {
            id.contains("oldbox")
                || id.contains("oldtrans")
                || id.contains("edgebox")
                || id.contains("edgetrans")
        }),
        "旧盒与旧变换要在关系行之前删掉: {survivors:?}"
    );
    assert!(
        survivors.iter().any(|id| id.contains("keepbox"))
            && survivors.iter().any(|id| id.contains("keeptrans")),
        "邻支指着的盒与变换留下: {survivors:?}"
    );
}


/// 整片删也顺着 `tubi_relate` 行上的指针删管身的盒与变换，所以它必须排在分支重置**之前**：
/// 重置先把关系行删光，整片删读到的就是空集，三句 `DELETE $slice_tubes.map(…)` 全落空。
#[test]
fn the_slice_delete_is_emitted_before_the_branch_resets() {
    // 只看生产那一半：本测试自己也写着这几个字面量，连测试一起数会多出两处。
    let production = include_str!("../../model_db_adapter.rs")
        .split_once("\n#[cfg(test)]\nmod tests")
        .expect("测试模块的起点")
        .0;
    let prelude_sites = production
        .match_indices("let mut prelude = String::new();")
        .count();
    assert_eq!(prelude_sites, 2, "两条落库路径各一处 prelude");
    for (start, _) in production.match_indices("let mut prelude = String::new();") {
        let block = &production[start..];
        let slice = block
            .find("render_slice_delete(&sliced_roots)")
            .expect("prelude 必须发整片删");
        let reset = block
            .find("append_tube_branch_reset(")
            .expect("prelude 必须发分支重置");
        assert!(
            slice < reset,
            "整片删要排在分支重置之前，否则它读不到管身行上的 aabb / world_trans 指针"
        );
    }
}


/// 整片删圈模型面写下的行（`model_sesno != NONE`），外加同根带几何指针的老行（`model_sesno = NONE`，关系行连同键的
/// `inst_info` / `aabb` / `trans` 槽位一起删、不顺它自己的摘要键指针删，ADR-088 D1 / D2）；
/// 没有几何指针的属性面行碰不到；多根一条 `CONTAINSANY`，不随根数展开成一堆语句。
#[test]
fn slice_delete_is_one_predicate_block_guarded_by_the_model_column() {
    assert!(render_slice_delete(&[]).is_empty());
    let sql = render_slice_delete(&[42, 43]);
    assert_eq!(
        sql.matches("model_sesno != NONE").count(),
        2,
        "两张关系表各一道护栏: {sql}"
    );
    assert_eq!(
        sql.matches("anc CONTAINSANY [42,43]").count(),
        3,
        "多根合成一条谓词（模型面两张表 + 老行一句）: {sql}"
    );
    assert!(
        sql.contains(
            "LET $slice_legacy_keys = SELECT VALUE record::id(id) FROM inst_relate WHERE anc CONTAINSANY [42,43] \
             AND model_sesno = NONE AND aabb != NONE AND world_trans != NONE;"
        ) && sql.contains("LET $slice_keys = array::union($slice_model_keys, $slice_legacy_keys);"),
        "同根带几何指针的老行的键要并进 $slice_keys，与模型面的键同一套点删: {sql}"
    );
    assert!(
        !sql.contains("$slice_legacy_keys.map")
            && !sql.contains("SELECT id, aabb, world_trans FROM inst_relate"),
        "老行自己指着的盒 / 变换 / inst_info 按摘要另键、可能共用，不许顺指针删: {sql}"
    );
    assert!(
        !sql.contains("inst_geo"),
        "内容寻址的共享网格不分区、只增不删（ADR-060 D2）: {sql}"
    );
    // 删的那几句一律点名记录。列上套函数的谓词形态会丢索引退回全表扫，
    // 然后对每一行再去几千项的数组里线性找一遍——AMS 8000 上就是这一句把
    // 一次发布从 13 s 拖到 51 s。
    assert!(
        !sql.contains("DELETE aabb WHERE") && !sql.contains("DELETE trans WHERE"),
        "aabb / trans 必须按记录点删，不许下谓词: {sql}"
    );
    for target in [
        "DELETE $slice_infos;",
        "type::thing('inst_relate', $key)",
        "type::thing('aabb', $key)",
        "type::thing('trans', $key)",
        // 管身的盒与变换按几何摘要另键，只能顺指针删，不能从槽位 id 拼。
        "DELETE $slice_tubes.map(|$row| $row.id);",
        "DELETE $slice_tubes.map(|$row| $row.aabb);",
        "DELETE $slice_tubes.map(|$row| $row.world_trans);",
    ] {
        assert!(sql.contains(target), "{target} 也要跟着整片走: {sql}");
    }
    assert!(
        !sql.contains("type::thing('aabb', record::id(") && !sql.contains("$slice_tube_keys"),
        "管身的 aabb / trans 不能从 tubi_relate 的槽位 id 拼——那不是它们的键: {sql}"
    );
}


/// 整片删在库里到底删了什么：六张表里这一片的**全部表示**都要没，别的一行不动。
///
/// 三种行形状各放一条——标准图元（`inst_relate` + `inst_info` + `geo_relate` + 同键
/// `aabb` / `trans`）、烘焙实体（没有 `out`，只有 `inst_relate` + 同键 `aabb` / `trans`）、
/// 隐式管身（`tubi_relate:[pe, 槽位]`，盒与变换按几何摘要另键）；再放三样不许动的——
/// 邻根的行、没有几何指针的属性面行（`model_sesno = NONE`）、内容寻址的 `inst_geo` 与它的本地盒。
/// 管身那一对是这条测试的由头：按槽位 id 拼 `aabb:[pe, n]` 删的是不存在的记录，
/// 六张表里会剩两行孤儿，只看语句形状看不出来。
///
/// 2026-10-24 多一条老生成链的行（`inst_relate:oldgeo`：与模型面同根、没有 `model_sesno`、带按摘要另键的
/// `aabb` / `world_trans` 指针）：关系行要走（不走就是夹具 8023 那根 FTUBE 永远停在 2900），它指着的盒、变换、
/// `inst_info` 可能被别的实例共用、不许跟着走；而模型面同键槽位里的孤儿（`aabb:oldgeo` / `trans:oldgeo` / `inst_info:oldgeo`，
/// 老行在时被 `INSERT IGNORE` 插进去、关系行却没落成的那些）必须一起走，不然新关系行指的就是第一轮的几何。
#[tokio::test]
async fn slice_delete_removes_every_representation_of_the_slice_and_nothing_else() {
    let db = surreal_mem().await;
    let packed = packed_refno(RefNo::new(7997, 10));
    let other = packed_refno(RefNo::new(7997, 20));
    db.query(format!(
        "INSERT INTO aabb [{{id:aabb:c1,d:1}},{{id:aabb:b1,d:1}},{{id:aabb:tube1digest,d:1}},\
                          {{id:aabb:n1,d:1}},{{id:aabb:mesh1,d:1}},{{id:aabb:olddigest,d:1}},{{id:aabb:oldgeo,d:1}}];\n\
         INSERT INTO trans [{{id:trans:c1,d:1}},{{id:trans:b1,d:1}},{{id:trans:tube1digest,d:1}},\
                           {{id:trans:n1,d:1}},{{id:trans:olddigest,d:1}},{{id:trans:oldgeo,d:1}}];\n\
         INSERT INTO inst_geo [{{id:inst_geo:mesh1,aabb:aabb:mesh1}}];\n\
         INSERT INTO inst_info [{{id:inst_info:c1,model_sesno:5}},{{id:inst_info:n1,model_sesno:5}},\
                               {{id:inst_info:oldshared}},{{id:inst_info:oldgeo,model_sesno:4}}];\n\
         INSERT RELATION INTO geo_relate [\
            {{id:geo_relate:[inst_info:c1,inst_geo:mesh1],in:inst_info:c1,out:inst_geo:mesh1}},\
            {{id:geo_relate:[inst_info:n1,inst_geo:mesh1],in:inst_info:n1,out:inst_geo:mesh1}}];\n\
         INSERT INTO inst_relate [\
            {{id:inst_relate:c1,in:pe:⟨7997_11⟩,out:inst_info:c1,anc:[{packed}],\
              aabb:aabb:c1,world_trans:trans:c1,model_sesno:5}},\
            {{id:inst_relate:b1,in:pe:⟨7997_12⟩,booled_id:'mesh1',booled:true,anc:[{packed}],\
              aabb:aabb:b1,world_trans:trans:b1,model_sesno:5}},\
            {{id:inst_relate:n1,in:pe:⟨7997_21⟩,out:inst_info:n1,anc:[{other}],\
              aabb:aabb:n1,world_trans:trans:n1,model_sesno:5}},\
            {{id:inst_relate:legacy,in:pe:⟨7997_13⟩,anc:[{packed}],generic:'EQUI'}},\
            {{id:inst_relate:oldgeo,in:pe:⟨7997_15⟩,out:inst_info:oldshared,anc:[{packed}],\
              generic:'PIPE',aabb:aabb:olddigest,world_trans:trans:olddigest}}];\n\
         INSERT RELATION INTO tubi_relate [\
            {{id:tubi_relate:[pe:⟨7997_14⟩,0],in:pe:⟨7997_14⟩,out:inst_geo:mesh1,\
              aabb:aabb:tube1digest,world_trans:trans:tube1digest,anc:[{packed}],model_sesno:5}}];"
    ))
    .await
    .unwrap()
    .check()
    .unwrap();

    db.query(publication_transaction(&render_slice_delete(&[packed])))
        .await
        .unwrap()
        .check()
        .unwrap();

    let survivors: Vec<String> = db
        .query(
            "SELECT VALUE <string>id FROM aabb, trans, inst_geo, inst_info, geo_relate, \
             inst_relate, tubi_relate;",
        )
        .await
        .unwrap()
        .check()
        .unwrap()
        .take(0)
        .unwrap();
    let survivors = survivors.into_iter().collect::<BTreeSet<_>>();
    let expected = [
        "aabb:n1",
        "aabb:mesh1",
        "aabb:olddigest",
        "trans:n1",
        "trans:olddigest",
        "inst_geo:mesh1",
        "inst_info:n1",
        "inst_info:oldshared",
        "geo_relate:[inst_info:n1, inst_geo:mesh1]",
        "inst_relate:n1",
        "inst_relate:legacy",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<BTreeSet<_>>();
    assert_eq!(
        survivors, expected,
        "整片删之后只许剩下邻根、没有几何指针的属性面行、内容寻址的网格，以及老行按摘要另键的盒 / 变换 / inst_info（老关系行本身必须走）"
    );
}


/// 整片删之前读「库里有过的来源」：模型面的行和同根带几何指针的老行都算，没有指针的属性面行和邻根不算——
/// 老行被整片删掉之后，它的来源要进清边 / 摘树的名单，不然树里留一只幽灵盒。
#[tokio::test]
async fn slice_sources_include_legacy_geometry_rows_under_the_root() {
    let db = surreal_mem().await;
    let packed = packed_refno(RefNo::new(7997, 10));
    let other = packed_refno(RefNo::new(7997, 20));
    db.query(format!(
        "INSERT INTO inst_relate [\
            {{id:inst_relate:c1,in:pe:⟨7997_11⟩,anc:[{packed}],aabb:aabb:c1,world_trans:trans:c1,model_sesno:5}},\
            {{id:inst_relate:legacy,in:pe:⟨7997_13⟩,anc:[{packed}],generic:'EQUI'}},\
            {{id:inst_relate:oldgeo,in:pe:⟨7997_15⟩,anc:[{packed}],aabb:aabb:old,world_trans:trans:old}},\
            {{id:inst_relate:n1,in:pe:⟨7997_21⟩,anc:[{other}],aabb:aabb:n1,world_trans:trans:n1}}];"
    ))
    .await
    .unwrap()
    .check()
    .unwrap();
    let sources = slice_sources_on(&db, &[packed]).await.unwrap();
    assert_eq!(
        sources,
        vec![
            refno_from_e3d(RefNo::new(7997, 11)),
            refno_from_e3d(RefNo::new(7997, 15)),
        ],
        "模型面的 7997/11 和老行的 7997/15 都是来源；没指针的 7997/13 和邻根的 7997/21 不是"
    );
    assert!(slice_sources_on(&db, &[]).await.unwrap().is_empty());
}


/// 整片删掉之后，本次投影里还在的来源不清房间边（重算自己先清后写），
/// 只剩下的那些才清。
#[test]
fn room_edges_clear_only_the_sources_that_lost_their_geometry() {
    let kept = GeometryId::Element {
        refno: "24383/1".into(),
    };
    let kept_refno = RefNo::new(24383, 1);
    let gone = refno_from_e3d(RefNo::new(24383, 2));
    let cleared = room_edges_to_clear(
        [(&kept, kept_refno, "EQUI")],
        &[refno_from_e3d(kept_refno), gone],
        &BTreeSet::new(),
    );
    assert_eq!(cleared, vec![gone]);
}


#[tokio::test]
async fn oversized_local_publication_is_blocked_before_database_io() {
    let mut record = baked_record();
    record.mesh_id = "x".repeat(PUBLICATION_STATEMENT_HARD_CAP + 1);
    let shares = vec![RootShare {
        root: BRANCH,
        records: vec![record],
        receipt: Some(test_receipt(BRANCH, 1).1),
        point_sets: None,
        lines: None,
    }];
    let (live, failed) = room_stage(&shares, None);
    assert!(failed.is_empty());
    let db = Surreal::<Any>::init();
    let error = persist_group(&db, &live, "").await.err().unwrap();
    assert_eq!(
        publication_failure_kind(&error),
        PersistFailureKind::Blocked
    );
    assert_eq!(
        publication_failure_kind(&anyhow::anyhow!("unknown database failure")),
        PersistFailureKind::Retryable
    );
}


/// 共享原型行（`inst_geo:<mesh id>`）与发布顺序无关；而且它**只增不删、已有行赢**
/// （ADR-060 N2 / N3 第一种前提；plan 2026-09-06 Q4 把此前那条修旧描述符的
/// `ON DUPLICATE KEY UPDATE` 降成了 `INSERT IGNORE`）——一行被手改过之后再次发布
/// 同一原型，不会被"修回来"，读侧也不消费被改的那几个字段。
#[tokio::test]
async fn shared_prototype_is_identical_in_both_publication_orders_and_existing_rows_win() {
    let mut tube = tube_record(0, TUBE_A);
    tube.mesh_id = canonical_record().mesh_id;
    tube.shape = canonical_record().shape;
    let mut states = Vec::new();
    for reverse in [false, true] {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("prototype_order").use_db("test").await.unwrap();
        let mut records = vec![canonical_record(), tube.clone()];
        if reverse {
            records.reverse();
        }
        for record in &records {
            db.query(render_records(&[record.clone()], WriteMode::Initial).unwrap())
                .await
                .unwrap()
                .check()
                .unwrap();
        }
        let value:Vec<serde_json::Value>=db.query("SELECT <string>id AS id, <string>aabb AS aabb, meshed, visible, bad FROM inst_geo;").await.unwrap().check().unwrap().take(0).unwrap();
        states.push(value);
        db.query("UPDATE inst_geo:⟨123456789⟩ SET visible=false,aabb=NONE;")
            .await
            .unwrap()
            .check()
            .unwrap();
        db.query(render_records(&[tube.clone()], WriteMode::Initial).unwrap())
            .await
            .unwrap()
            .check()
            .unwrap();
        let kept: Vec<serde_json::Value> = db
            .query("SELECT visible, aabb != NONE AS has_aabb FROM inst_geo:⟨123456789⟩;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take(0)
            .unwrap();
        assert_eq!(kept.len(), 1, "再次发布不得复制或删掉共享原型行");
        assert_eq!(kept[0]["visible"], false);
        assert_eq!(
            kept[0]["has_aabb"], false,
            "INSERT IGNORE 撞上已有 id 必须原样保留旧行：{}",
            kept[0]
        );
    }
    assert_eq!(states[0], states[1]);
    assert_eq!(states[0].len(), 1);
}


/// 值那条路（[`bind_records`]）与文本那条路渲的必须是**同一批行**：表与表序对得上，
/// 真写进两个库之后逐行逐字段相同。`--bindbench` 量的是这两条路的耗时差，而差值只有在
/// 「落下去的东西一模一样」这个前提下才读得出意思——这一条钉的就是那个前提。
#[tokio::test]
async fn bound_rows_land_exactly_what_the_rendered_text_lands() {
    let records = vec![
        canonical_record(),
        other_canonical_record(),
        nested_root_record(),
        tube_record(0, TUBE_A),
        tube_record(1, TUBE_B),
    ];
    let text = render_records(&records, WriteMode::Initial).expect("render");
    let bound = bind_records(&records).expect("bind");
    let text_tables = text
        .lines()
        .filter_map(|line| {
            let relation = line.starts_with("INSERT RELATION IGNORE INTO ");
            line.strip_prefix("INSERT RELATION IGNORE INTO ")
                .or_else(|| line.strip_prefix("INSERT IGNORE INTO "))
                .and_then(|rest| rest.split(' ').next())
                .map(|table| (table, relation))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        text_tables,
        bound
            .iter()
            .map(|table| (table.table, table.relation))
            .collect::<Vec<_>>(),
        "两条路的表、表序与 RELATION 关键字必须一致"
    );

    let mut dumps = Vec::new();
    for bind in [false, true] {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("bound_rows")
            .use_db(if bind { "bind" } else { "text" })
            .await
            .unwrap();
        if bind {
            let statements = bound
                .iter()
                .enumerate()
                .map(|(index, table)| table.statement(&format!("p{index}")))
                .collect::<String>();
            let mut query = db.query(publication_transaction(&statements));
            for (index, table) in bound.iter().enumerate() {
                query = query.bind((
                    format!("p{index}"),
                    SurValue::Array(SurArray::from(table.rows.clone())),
                ));
            }
            query.await.unwrap().check().unwrap();
        } else {
            db.query(publication_transaction(&text))
                .await
                .unwrap()
                .check()
                .unwrap();
        }
        let mut tables = Vec::new();
        for table in &bound {
            // 取成 SurrealDB 自己的值（不是 JSON）：两条路的差可能只在类型上
            // （同一个 `0.1` 一边是 Float 一边是 Decimal），JSON 会把它抹平。
            let dumped = db
                .query(format!("SELECT * FROM {} ORDER BY id;", table.table))
                .await
                .unwrap()
                .check()
                .unwrap()
                .take::<surrealdb::Value>(0)
                .unwrap()
                .into_inner();
            let SurValue::Array(rows) = dumped else {
                panic!("{} 的查询结果不是数组", table.table);
            };
            assert!(!rows.0.is_empty(), "{} 一行都没落下去", table.table);
            tables.push(rows.0);
        }
        dumps.push(tables);
    }
    for (table, (left, right)) in bound.iter().zip(dumps[0].iter().zip(&dumps[1])) {
        assert_eq!(left.len(), right.len(), "{} 行数不一致", table.table);
        for (index, (left, right)) in left.iter().zip(right).enumerate() {
            assert_eq!(
                left, right,
                "{} 第 {index} 行：文本与参数两条路落下去的不是同一行",
                table.table
            );
        }
    }
}


/// 初始化那一档整段钉死：**没有 UPDATE / UPSERT**，一张表一条批量 `INSERT IGNORE`，
/// 烘焙实体的 `booled_id` 直接指内容寻址的网格，`anc` 是打包祖先链。
#[test]
fn an_initial_batch_is_insert_ignore_only() {
    let sql = render_records(&[baked_record()], WriteMode::Initial).expect("render");
    let world = sql_value(&transform_value(DMat4::IDENTITY));
    let expected = format!(
        "INSERT IGNORE INTO aabb [{{id:type::thing('aabb','24383_73948'),d:{{mins:[0.0,0.0,0.0],maxs:[1.0,2.0,3.0]}}}}];\n\
         INSERT IGNORE INTO trans [{{id:type::thing('trans','24383_73948'),d:{world}}}];\n\
         INSERT IGNORE INTO inst_relate [{{id:type::thing('inst_relate','24383_73948'),in:type::thing('pe','24383_73948'),booled_id:'e3d_baked_v2_deadbeef',booled:true,bad_bool:false,solid:true,generic:'EQUI',dbnum:7997,anc:[104724187652316,104724187578369],aabb:type::thing('aabb','24383_73948'),world_trans:type::thing('trans','24383_73948'),aabb_d:{{mins:[0.0,0.0,0.0],maxs:[1.0,2.0,3.0]}},world_trans_d:{world},insts_flat:[{{geo_hash:'e3d_baked_v2_deadbeef'}}],model_sesno:42}}];\n"
    );
    assert_eq!(sql, expected.replace("];\n", "] RETURN NONE;\n"));
}


/// 增量那一档在同一批前面多一组按 id 的删除——`INSERT IGNORE` 撞上已有 id 会保留旧行，
/// 不删就等于把上一轮的几何留在库里。
#[test]
fn an_incremental_batch_deletes_the_ids_first() {
    let sql = render_records(&[baked_record()], WriteMode::Incremental).expect("render");
    let expected_head = "DELETE (SELECT VALUE id FROM geo_relate WHERE in=type::thing('inst_info','24383_73948'));\n\
         DELETE type::thing('inst_info','24383_73948');\n\
         DELETE type::thing('inst_relate','24383_73948');\n\
         DELETE type::thing('aabb','24383_73948');\n\
         DELETE type::thing('trans','24383_73948');\n";
    assert!(sql.starts_with(expected_head), "{sql}");
    assert_eq!(
        &sql[expected_head.len()..],
        render_records(&[baked_record()], WriteMode::Initial).expect("render"),
        "删除之后的那一半与初始化逐字相同"
    );
}


/// 共享图元走的是另一条老协议：网格挂 `inst_geo`（本地盒按 mesh 做键，多个元素共用
/// 一份），元素侧留 `inst_info + geo_relate`，本地变换在边上，`insts_flat` 里也带一份。
#[test]
fn a_canonical_record_keeps_the_shared_mesh_contract() {
    let sql = render_records(&[canonical_record()], WriteMode::Initial).expect("render");
    let local = sql_value(&transform_value(DMat4::IDENTITY));
    assert!(sql.contains(
        "{id:type::thing('aabb','123456789'),d:{mins:[-1.0,-1.0,0.0],maxs:[1.0,1.0,2.0]}}"
    ));
    assert_eq!(
        sql.matches("INSERT IGNORE INTO trans [").count(),
        1,
        "trans 表一个元素只占一行：本地变换写在 geo_relate 边上"
    );
    assert!(sql.contains(
        "{id:inst_geo:⟨123456789⟩,meshed:true,visible:true,bad:false,aabb:type::thing('aabb','123456789')}"
    ));
    assert!(sql.contains(&format!(
        "{{id:geo_relate:[type::thing('inst_info','24383_73948'),inst_geo:⟨123456789⟩],in:type::thing('inst_info','24383_73948'),out:inst_geo:⟨123456789⟩,geom_refno:type::thing('pe','24383_73948'),transform:{local},visible:true,geo_type:'Pos'}}"
    )));
    assert!(sql.contains(&format!(
        "insts_flat:[{{geo_hash:'123456789',transform:{local}}}]"
    )));
    assert!(sql.contains("booled_id:NONE,booled:false"));
}


/// 管身不经 `inst_relate`：一条 `pe → inst_geo` 的关系边自带两端。
#[test]
fn an_implied_tube_renders_the_legacy_tubi_contract() {
    let sql = render_records(&[tube_record(0, TUBE_A)], WriteMode::Initial).expect("render");
    assert!(sql.contains("INSERT RELATION IGNORE INTO tubi_relate ["));
    assert!(sql.contains("id:tubi_relate:[pe:⟨24383_73948⟩,0]"));
    assert!(sql.contains("leave:pe:⟨24383_10⟩"));
    assert!(sql.contains("arrive:pe:⟨24383_20⟩"));
    // 2026-09-22（方案 B T2）：直段身份四元组的序号随行落盘，冷读不再按出现序补号
    assert!(
        sql.contains("arrive:pe:⟨24383_20⟩,route_ordinal:0,aabb:"),
        "{sql}"
    );
    assert!(sql.contains("out:inst_geo:⟨e3d_baked_v2_deadbeef⟩"));
    assert!(sql.contains(&format!(
        "aabb:aabb:⟨{TUBE_A}⟩,world_trans:trans:⟨{TUBE_A}⟩"
    )));
    assert!(!sql.contains("INSERT IGNORE INTO inst_relate"));
}


#[test]
fn an_invalid_implied_tube_is_persisted_for_dashed_rendering() {
    let mut record = tube_record(0, TUBE_A);
    record.tube.as_mut().unwrap().invalid = true;
    let sql = render_records(&[record], WriteMode::Initial).expect("render");
    assert!(sql.contains("invalid:true"), "{sql}");
}


/// 关系 id 的槽位是分支全局的：同一对 `(from, to)` 的两段都带 0 也不会撞，
/// 而且两段进同一条批量语句。
#[test]
fn tube_slots_are_branch_global_not_route_local() {
    let sql = render_records(
        &[tube_record(0, TUBE_A), tube_record(0, TUBE_B)],
        WriteMode::Initial,
    )
    .expect("render");
    assert!(sql.contains("id:tubi_relate:[pe:⟨24383_73948⟩,0]"));
    assert!(sql.contains("id:tubi_relate:[pe:⟨24383_73948⟩,1]"));
    assert_eq!(
        sql.matches("INSERT RELATION IGNORE INTO tubi_relate [")
            .count(),
        1
    );
}


/// 模型面零 UPDATE（plan 2026-09-06 Q4）：`inst_geo` 与别的表一样只 `INSERT IGNORE`，
/// 渲染出来的整段正文里不许再有 `ON DUPLICATE KEY UPDATE`，也不许有 `UPSERT`。
#[test]
fn model_rows_render_without_any_update_verb() {
    let sql = render_records(
        &[baked_record(), other_canonical_record()],
        WriteMode::Incremental,
    )
    .unwrap();
    assert!(sql.contains("INSERT IGNORE INTO inst_geo ["), "{sql}");
    assert!(!sql.contains("ON DUPLICATE KEY"), "{sql}");
    assert!(!sql.contains("UPSERT "), "{sql}");
    assert!(
        !sql.contains("UPDATE "),
        "几何行渲染不许出现 UPDATE（凭证栅栏与回执另有出处）: {sql}"
    );
}


/// 删一条几何不碰共享网格：`inst_geo` 与盘上的 `.mesh` 都是内容寻址的，
/// 别的元素可能正指着同一份。
#[test]
fn a_removal_never_deletes_a_shared_mesh() {
    let sql = render_removals(&[TUBE_A.into()]);
    assert!(sql.contains(&format!("DELETE type::thing('inst_relate','{TUBE_A}');")));
    assert!(sql.contains(&format!("DELETE type::thing('inst_info','{TUBE_A}');")));
    assert!(sql.contains(&format!("DELETE type::thing('aabb','{TUBE_A}');")));
    assert!(sql.contains(&format!("DELETE type::thing('trans','{TUBE_A}');")));
    assert!(!sql.contains("DELETE inst_geo"));
    assert!(!sql.contains(".mesh"));
}


/// 行 id 一律就是记录 id。这一条盯的是渲染出来的整段正文：五种旧前缀一个都不许出现。
#[test]
fn no_row_id_carries_a_prefix() {
    let sql = render_records(
        &[
            baked_record(),
            other_canonical_record(),
            tube_record(0, TUBE_A),
        ],
        WriteMode::Incremental,
    )
    .expect("render");
    for marker in [
        "'direct_",
        "⟨direct_",
        "direct_world_",
        "direct_shared_",
        "_local",
        "derived_",
        "hist_",
        "snapshot_key",
    ] {
        assert!(!sql.contains(marker), "行 id 里还留着 {marker}");
    }
}


#[tokio::test]
async fn durable_root_probe_never_hydrates_the_incremental_overlay() {
    let db = surreal_mem().await;
    let requested_root = RefNo::new(7997, 73948);
    let other_root = RefNo::new(7997, 70000);
    let mut requested = baked_record();
    requested.ancestors = vec![packed_refno(requested_root)];
    let mut unrelated = other_canonical_record();
    unrelated.ancestors = vec![packed_refno(other_root)];
    db.query(render_records(&[requested.clone(), unrelated], WriteMode::Initial).unwrap())
        .await
        .unwrap()
        .check()
        .unwrap();
    // 库里没有逐根凭证行（ADR-079）：可用性探针问的是这根名下有没有几何行。
    let probe: Vec<Value> = db
        .query(format!(
            "SELECT anc,dbnum,model_sesno != NONE AS structured FROM inst_relate WHERE anc CONTAINS {};",
            packed_refno(requested_root)
        ))
        .await
        .unwrap()
        .check()
        .unwrap()
        .take(0)
        .unwrap();
    assert_eq!(probe.len(), 1, "root lookup fixture: {probe:?}");

    let store = ModelMemoryStore::default();
    assert!(
        ensure_root_cached_on(&db, &store, requested_root)
            .await
            .unwrap()
    );
    assert!(
        store.records(ProjectionScope::Current).is_empty(),
        "a RocksDB availability probe must not hydrate kv-mem"
    );
    assert!(
        store
            .receipt(ProjectionScope::Current, requested_root)
            .is_none()
    );
    assert!(
        store
            .receipt(ProjectionScope::Current, other_root)
            .is_none()
    );
}


#[tokio::test]
async fn a_missing_durable_root_is_not_negative_cached() {
    let db = surreal_mem().await;
    let store = ModelMemoryStore::default();
    let root = RefNo::new(7997, 999);
    assert!(!ensure_root_cached_on(&db, &store, root).await.unwrap());
    assert!(!ensure_root_cached_on(&db, &store, root).await.unwrap());
    assert_eq!(store.current_counts(), (0, 0));
}


/// 整片删的**每一条**语句都不许扫表——它是这次改动的全部依仗：读侧的作用域从「整库」
/// 收成「这一片」之后，走不走索引决定它是 O(片) 还是 O(库)。回退成 `Iterate Table`
/// 就等于把刚拆掉的 O(N²) 原样装了回来，只是从「传回客户端」换成「库端扫」。
///
/// 索引用生产那份 [`INST_RELATE_INDEX_SQL`]，测的是启动序列真会建出来的那组。
/// 带谓词的只许四条：三条 `anc CONTAINSANY` 读（模型面两张表 + 同根带几何指针的老行，2026-10-24）与 `geo_relate` 按 `in` 的那句。
///
/// [`INST_RELATE_INDEX_SQL`]: crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL
#[tokio::test]
async fn slice_predicates_are_planned_through_ancestor_indexes() {
    let db = surreal_mem().await;
    db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
        .await
        .unwrap()
        .check()
        .unwrap();

    let sql = render_slice_delete(&[
        packed_refno(RefNo::new(7997, 1)),
        packed_refno(RefNo::new(7997, 2)),
    ]);
    assert_eq!(
        sql.lines().filter(|line| !line.trim().is_empty()).count(),
        13,
        "块的形状变了就来更新这条测试: {sql}"
    );
    let predicated = assert_delete_block_never_iterates_a_table(
        &db,
        &sql,
        &[("$slice_infos", "[inst_info:a, inst_info:b]")],
    )
    .await;
    assert_eq!(
        predicated.len(),
        4,
        "exactly the three anc reads and the geo_relate lookup carry predicates: {predicated:?}"
    );
    assert!(
        predicated[1]
            .contains("LET $slice_legacy_keys = SELECT VALUE record::id(id) FROM inst_relate"),
        "老行那一句也得走 anc 索引: {predicated:?}"
    );
    assert!(
        predicated[3].contains("FROM geo_relate WHERE in IN $slice_infos"),
        "{predicated:?}"
    );
}


/// 镜像 spool / 墓碑那一路的整片删（[`render_spooled_scope_cleanup`]）同一条纪律。
/// 它的作用域多一路 `in = $mirror_owner`（兜 `anc` 缺失的历史行），必须与 `anc` 那一路
/// **分开读**各走各的索引再并——写成一条 `anc CONTAINS … OR in = $参数` 时优化器整条退回
/// `Iterate Table`（改写前这条测试就是这样红的），那是 spool 回放里的整表扫。
#[tokio::test]
async fn spooled_cleanup_predicates_are_planned_through_indexes() {
    let db = surreal_mem().await;
    db.query(crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL)
        .await
        .unwrap()
        .check()
        .unwrap();

    let sql = render_spooled_scope_cleanup(RefNo::new(7997, 1));
    assert_eq!(
        sql.lines().filter(|line| !line.trim().is_empty()).count(),
        18,
        "块的形状变了就来更新这条测试: {sql}"
    );
    assert!(
        !sql.contains(" OR "),
        "两路作用域不许合成一条 OR 谓词——优化器会整条退回扫表: {sql}"
    );
    let predicated = assert_delete_block_never_iterates_a_table(
        &db,
        &sql,
        &[
            ("$mirror_owner", "type::thing('pe','7997_1')"),
            ("$mirror_infos", "[inst_info:a, inst_info:b]"),
        ],
    )
    .await;
    assert_eq!(
        predicated.len(),
        7,
        "three anc reads, three owner reads and the geo_relate lookup carry predicates: {predicated:?}"
    );
    assert_eq!(
        predicated
            .iter()
            .filter(|statement| statement.contains("WHERE in = $mirror_owner"))
            .count(),
        3,
        "the spool scope must keep the anc-less fallback by owner on both relation tables and the legacy sweep: {predicated:?}"
    );
}


#[tokio::test]
async fn publication_error_retains_the_cause_after_rollback_errors() {
    let db = surreal_mem().await;
    let response = db.query("BEGIN TRANSACTION; CREATE publication_probe:one; THROW 'specific-publication-cause'; COMMIT TRANSACTION;")
        .await.expect("transaction response");
    let error = check_publication_response(response).expect_err("must fail");
    assert!(
        error.to_string().contains("specific-publication-cause"),
        "{error}"
    );
    assert!(error.to_string().contains("statement"), "{error}");

    // 回滚本身也钉住：`BEGIN … COMMIT` 里一句报错——显式 `THROW` 或表达式算不出（F3 落库
    // epilogue 当初就是数组 `+` 报的错）——前面已执行的几句一并作废。写库路径「随本组的行
    // 同一笔事务」（房间边跟着几何走、stray 那一句跟着最后一笔）全靠这一条；memory 与
    // rocksdb 是同一台执行器在管（2026-09-19 用 bin/surreal.exe 2.1.4+45013fc9 两边都核过）。
    let response = db
        .query(
            "BEGIN TRANSACTION; CREATE publication_probe:two; \
             UPDATE publication_probe:two SET x = [] + ['a']; COMMIT TRANSACTION;",
        )
        .await
        .expect("transaction response");
    let error = check_publication_response(response).expect_err("must fail");
    assert!(error.to_string().contains("addition"), "{error}");
    let mut response = db
        .query("SELECT * FROM publication_probe;")
        .await
        .expect("probe rows");
    let rows = response.take::<Vec<Value>>(0).expect("probe rows");
    assert!(
        rows.is_empty(),
        "a failed transaction must commit nothing, not even the statements before the failing one: {rows:?}"
    );
}


/// Plant UI 的平表快路要的三件（`aabb_d` / `world_trans_d` / `insts_flat`）都在
/// `inst_relate` 行上：缺任一件那一行就整行退回 slim 现值兜底，只慢不错。
#[tokio::test]
async fn the_flat_fast_path_finds_all_three_inline_copies() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let sql = render_records(&[baked_record()], WriteMode::Initial).expect("render");
    db.query(publication_transaction(&sql))
        .await
        .expect("publish")
        .check()
        .expect("publish statements");

    // 与 `rs-core::rs_surreal::inst::query_insts_flat` 的投影同一形状。
    let mut response = db
        .query(
            "SELECT <string>in AS refno, anc[1] AS owner_packed, generic, \
             aabb != NONE AS has_aabb, aabb_d, world_trans_d, insts_flat, booled_id \
             FROM type::thing('inst_relate','24383_73948');",
        )
        .await
        .expect("flat")
        .check()
        .expect("flat statement");
    let rows = response.take::<Vec<Value>>(0).expect("flat rows");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row["has_aabb"], json!(true));
    assert_eq!(
        row["aabb_d"],
        json!({"mins":[0.0,0.0,0.0],"maxs":[1.0,2.0,3.0]})
    );
    assert_eq!(row["world_trans_d"], transform_value(DMat4::IDENTITY));
    assert_eq!(
        row["insts_flat"][0]["geo_hash"],
        json!("e3d_baked_v2_deadbeef")
    );
    assert_eq!(
        row["owner_packed"],
        json!(packed_refno(RefNo::new(24383, 1))),
        "owner 从 anc[1] 还原，写入侧的祖先链顺序得对得上"
    );
}


/// Plant UI 的实例子查询照旧取得到本地变换与 mesh 身份——本地变换现在是 `geo_relate`
/// 边上的 `transform` 字段，读侧写成 `transform ?? trans.d`，旧的链接行同样能读。
#[tokio::test]
async fn the_plant_ui_instance_subquery_still_resolves_the_local_transform() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let sql = render_records(&[other_canonical_record()], WriteMode::Initial).expect("render");
    db.query(publication_transaction(&sql))
        .await
        .expect("publish")
        .check()
        .expect("publish statements");

    // 与 `rs-core::rs_surreal::inst::query_insts` 的 insts 子查询同一形状。
    let mut response = db
        .query(
            "SELECT (select (transform ?? trans.d) as transform, record::id(out) as geo_hash \
             from out->geo_relate \
             where visible && out.meshed && (transform ?? trans.d) != none && geo_type='Pos') \
             AS insts FROM type::thing('inst_relate','24383_500');",
        )
        .await
        .expect("insts")
        .check()
        .expect("insts statement");
    let rows = response.take::<Vec<Value>>(0).expect("insts rows");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let insts = rows[0]["insts"].as_array().expect("insts array");
    assert_eq!(insts.len(), 1, "{rows:?}");
    assert_eq!(insts[0]["geo_hash"], json!("123456789"));
    assert_eq!(insts[0]["transform"], transform_value(DMat4::IDENTITY));
}


/// 切换之后旧命名空间的悬空行要能一次扫掉，且不碰新行。
#[tokio::test]
async fn the_one_shot_sweep_takes_the_old_namespace_and_leaves_the_new_rows() {
    let db = surreal_mem().await;
    db.query(
        "CREATE type::thing('inst_info','direct_24383_73948');\
         CREATE type::thing('aabb','direct_world_24383_73948');\
         CREATE type::thing('trans','direct_world_24383_73948');\
         CREATE type::thing('trans','direct_local_24383_73948');\
         CREATE type::thing('inst_info','24383_73948');\
         CREATE type::thing('aabb','24383_73948');\
         CREATE type::thing('trans','24383_73948_local');",
    )
    .await
    .expect("seed")
    .check()
    .expect("seed statements");

    db.query(publication_transaction(&render_legacy_prefix_cleanup()))
        .await
        .expect("sweep")
        .check()
        .expect("sweep statements");

    assert_eq!(count(&db, "inst_info").await, 1);
    assert_eq!(count(&db, "aabb").await, 1);
    assert_eq!(count(&db, "trans").await, 1);
}


/// 回执不再落库（ADR-079）：一根提交成功之后进的是进程内账本，noun 取根元素自己那条记录的
/// noun；库里模型面的行只剩几何行本身，没有任何一句 `gen_root` / `root_dependency`。
#[test]
fn a_receipt_settles_the_root_in_the_process_ledger_not_in_a_table() {
    use crate::data_interface::model_root_ledger as ledger;
    let root = RefNo::new(24384, 1);
    let dbnum = root.dbno();
    ledger::forget_dbnum(dbnum);
    let mut own = baked_record();
    own.source_refno = root;
    own.noun = "BRAN".into();
    record_root_generated(root, &[own], &receipt());
    let entry = ledger::entry(dbnum, refno_from_e3d(root)).expect("ledger entry");
    assert!(entry.is_settled());
    assert_eq!(entry.noun, "BRAN");
    assert_eq!(entry.source_end_sesno, 26);
    ledger::forget_dbnum(dbnum);

    let source = include_str!("../../model_db_adapter.rs");
    let production = source
        .split(concat!("#[cfg(test)]\n", "mod tests"))
        .next()
        .expect("production half");
    for forbidden in [
        "type::thing('gen_root'",
        "type::thing('root_dependency'",
        "publication_status='ready'",
    ] {
        assert!(
            !production.contains(forbidden),
            "落库适配器不许再写逐根凭证行: {forbidden}"
        );
    }
}


#[test]
fn a_spooled_root_is_a_complete_idempotent_replacement() {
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
    assert!(sql.starts_with("BEGIN TRANSACTION;"));
    assert!(
        sql.contains("LET $mirror_keys_by_anc = SELECT VALUE record::id(id) FROM inst_relate")
    );
    assert!(sql.contains(
        "LET $mirror_keys = array::union(array::union($mirror_keys_by_anc, $mirror_keys_by_owner), \
         array::union($mirror_legacy_by_anc, $mirror_legacy_by_owner));"
    ));
    assert!(
        !sql.contains("$mirror_legacy_by_anc.map")
            && !sql.contains("$mirror_legacy_by_owner.map"),
        "老行自己的摘要键盒 / 变换不许顺指针删: {sql}"
    );
    assert!(sql.contains("DELETE $mirror_keys.map(|$key| type::thing('inst_relate', $key));"));
    assert!(
        !sql.contains("DELETE inst_relate WHERE") && !sql.contains("DELETE aabb WHERE"),
        "spool 清理与整片删同一套纪律：点名删，不下谓词: {sql}"
    );
    assert!(sql.contains("INSERT IGNORE INTO inst_relate"));
    assert!(
        !sql.contains("gen_root"),
        "spool 里没有逐根凭证行可写（ADR-079）: {sql}"
    );
    assert!(sql.ends_with("COMMIT TRANSACTION;\n"));
}


#[tokio::test]
async fn a_spooled_root_replays_idempotently() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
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
    for _ in 0..2 {
        db.query(&sql)
            .await
            .expect("submit spool transaction")
            .check()
            .expect("commit spool transaction");
    }
    assert_eq!(count(&db, "inst_relate").await, 1);
}


#[tokio::test]
async fn a_spooled_tombstone_replays_idempotently() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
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
    db.query(render_spooled_root(&store, root).unwrap())
        .await
        .unwrap()
        .check()
        .unwrap();
    let tombstone = render_spooled_scope_deletion(root, &[root], &[]);
    for _ in 0..2 {
        db.query(&tombstone).await.unwrap().check().unwrap();
    }
    assert_eq!(count(&db, "inst_relate").await, 0);
    assert!(!tombstone.contains("gen_root"), "{tombstone}");
}


/// 并发直写库的那一份墓碑（ADR-110）与进 spool 的那一份只差一句空间版本号递增：正文同一份，
/// 递增由写库的那一头在同一段空间串行锁内前后各提交一次。
#[test]
fn the_bracketed_tombstone_is_the_spooled_one_without_the_epoch_bump() {
    let root = RefNo::new(24383, 1);
    let branch = RefNo::new(24383, 2);
    let spooled = render_spooled_scope_deletion(root, &[root], &[branch]);
    let bracketed = render_bracketed_scope_deletion(root, &[root], &[branch]);
    let bump = format!(
        "{}\n",
        crate::fast_model::aabb_tree::render_spatial_epoch_bump()
    );
    assert_eq!(spooled.matches(&bump).count(), 1, "{spooled}");
    assert!(!bracketed.contains("spatial_epoch"), "{bracketed}");
    assert_eq!(spooled.replace(&bump, ""), bracketed);
}


#[tokio::test]
async fn a_spooled_tombstone_deletes_durable_rows_of_the_whole_slice() {
    let db = surreal_mem().await;
    let root = RefNo::new(24383, 1);
    let packed = packed_refno(root);
    db.query(format!(
        "CREATE inst_relate:durable_only SET in=pe:durable_only, anc=[{packed}], \
         out=inst_info:durable_only, model_sesno=42;"
    ))
    .await
    .unwrap()
    .check()
    .unwrap();

    let tombstone = render_spooled_scope_deletion(root, &[root], &[]);
    assert!(tombstone.contains("DELETE $mirror_tubes.map(|$row| $row.id);"));
    db.query(tombstone).await.unwrap().check().unwrap();

    assert_eq!(count(&db, "inst_relate").await, 0);
}


/// 墓碑那一路与整片删同一套点名删：三种行形状（标准图元、无 `out` 的烘焙行、按摘要另键
/// 盒与变换的管身）连同 `anc` 缺失、只靠 `in = 根` 兜住的历史行一起没；邻根、属性面独有
/// 的行与内容寻址的网格不动。
#[tokio::test]
async fn a_spooled_tombstone_removes_every_representation_of_the_root_and_nothing_else() {
    let db = surreal_mem().await;
    let root = RefNo::new(7997, 10);
    let packed = packed_refno(root);
    let other = packed_refno(RefNo::new(7997, 20));
    db.query(format!(
        "INSERT INTO aabb [{{id:aabb:c1,d:1}},{{id:aabb:b1,d:1}},{{id:aabb:tube1digest,d:1}},\
                          {{id:aabb:own,d:1}},{{id:aabb:n1,d:1}},{{id:aabb:mesh1,d:1}}];\n\
         INSERT INTO trans [{{id:trans:c1,d:1}},{{id:trans:b1,d:1}},{{id:trans:tube1digest,d:1}},\
                           {{id:trans:own,d:1}},{{id:trans:n1,d:1}}];\n\
         INSERT INTO inst_geo [{{id:inst_geo:mesh1,aabb:aabb:mesh1}}];\n\
         INSERT INTO inst_info [{{id:inst_info:c1,model_sesno:5}},{{id:inst_info:n1,model_sesno:5}}];\n\
         INSERT RELATION INTO geo_relate [\
            {{id:geo_relate:[inst_info:c1,inst_geo:mesh1],in:inst_info:c1,out:inst_geo:mesh1}},\
            {{id:geo_relate:[inst_info:n1,inst_geo:mesh1],in:inst_info:n1,out:inst_geo:mesh1}}];\n\
         INSERT INTO inst_relate [\
            {{id:inst_relate:c1,in:pe:⟨7997_11⟩,out:inst_info:c1,anc:[{packed}],\
              aabb:aabb:c1,world_trans:trans:c1,model_sesno:5}},\
            {{id:inst_relate:b1,in:pe:⟨7997_12⟩,booled_id:'mesh1',booled:true,anc:[{packed}],\
              aabb:aabb:b1,world_trans:trans:b1,model_sesno:5}},\
            {{id:inst_relate:own,in:pe:⟨7997_10⟩,booled_id:'mesh1',booled:true,\
              aabb:aabb:own,world_trans:trans:own,model_sesno:5}},\
            {{id:inst_relate:n1,in:pe:⟨7997_21⟩,out:inst_info:n1,anc:[{other}],\
              aabb:aabb:n1,world_trans:trans:n1,model_sesno:5}},\
            {{id:inst_relate:legacy,in:pe:⟨7997_13⟩,anc:[{packed}],generic:'EQUI'}}];\n\
         INSERT RELATION INTO tubi_relate [\
            {{id:tubi_relate:[pe:⟨7997_14⟩,0],in:pe:⟨7997_14⟩,out:inst_geo:mesh1,\
              aabb:aabb:tube1digest,world_trans:trans:tube1digest,anc:[{packed}],model_sesno:5}}];"
    ))
    .await
    .unwrap()
    .check()
    .unwrap();

    db.query(render_spooled_scope_deletion(root, &[root], &[]))
        .await
        .unwrap()
        .check()
        .unwrap();

    let survivors: Vec<String> = db
        .query(
            "SELECT VALUE <string>id FROM aabb, trans, inst_geo, inst_info, geo_relate, \
             inst_relate, tubi_relate;",
        )
        .await
        .unwrap()
        .check()
        .unwrap()
        .take(0)
        .unwrap();
    let survivors = survivors.into_iter().collect::<BTreeSet<_>>();
    let expected = [
        "aabb:n1",
        "aabb:mesh1",
        "trans:n1",
        "inst_geo:mesh1",
        "inst_info:n1",
        "geo_relate:[inst_info:n1, inst_geo:mesh1]",
        "inst_relate:n1",
        "inst_relate:legacy",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect::<BTreeSet<_>>();
    assert_eq!(
        survivors, expected,
        "墓碑之后只许剩下邻根、属性面独有的行与内容寻址的网格"
    );
}


/// 渲染出来的语句真能在库里跑通，落进的是旧那几张表：烘焙实体只占 `inst_relate`，
/// 共享图元多带一组 `inst_info + geo_relate + inst_geo`，管身只走 `tubi_relate`。
#[tokio::test]
async fn the_rendered_rows_land_in_the_legacy_tables() {
    let db = surreal_mem().await;
    seed_pe(&db).await;

    let sql = render_records(
        &[
            baked_record(),
            other_canonical_record(),
            tube_record(0, TUBE_A),
        ],
        WriteMode::Initial,
    )
    .expect("render");
    db.query(publication_transaction(&sql))
        .await
        .expect("publish")
        .check()
        .expect("publish statements");

    assert_eq!(count(&db, "inst_relate").await, 2);
    assert_eq!(count(&db, "tubi_relate").await, 1);
    assert_eq!(count(&db, "inst_info").await, 1);
    assert_eq!(count(&db, "geo_relate").await, 1);
    assert_eq!(count(&db, "inst_geo").await, 2);
}


/// 同一个元素从烘焙换成共享图元，库里只剩新表示：`booled_id` 那半边先被清掉，
/// 否则 Plant UI 会同时看见一个 booled 实体和一个共享实例。
#[tokio::test]
async fn switching_a_representation_leaves_only_the_new_one() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    for record in [baked_record(), canonical_record()] {
        let sql = render_records(&[record], WriteMode::Incremental).expect("render");
        db.query(publication_transaction(&sql))
            .await
            .expect("publish")
            .check()
            .expect("publish statements");
    }

    assert_eq!(count(&db, "inst_relate").await, 1);
    let mut response = db
        .query("SELECT VALUE booled FROM inst_relate;")
        .await
        .expect("booled")
        .check()
        .expect("booled statement");
    assert_eq!(
        response.take::<Vec<bool>>(0).expect("booled rows"),
        vec![false]
    );
}


/// 对账：库里那条存储已经没有的几何被删掉，管身分支整段重写，剩下的行照旧。
#[tokio::test]
async fn persisting_a_root_drops_what_the_projection_no_longer_holds() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);

    let store = ModelMemoryStore::default();
    let stale = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element {
            refno: "24383/9999".into(),
        },
        source_refno: RefNo::new(24383, 9999),
        ..baked_record()
    };
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), stale.clone(), tube_record(0, TUBE_A)],
            receipt: Some(test_receipt(root, 3)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let first = persist_root_on(target, &store, root)
        .await
        .expect("persist");
    assert_eq!(first.upserted, 3);
    assert_eq!(first.removed, 0);
    assert_eq!(first.commits, 1, "三条记录装得下一块，就只发一笔");
    assert_eq!(first.medium, PersistMedium::Mem);
    assert!(!first.medium.is_durable(), "内存模式的行活不过进程重启");
    assert_eq!(count(&db, "inst_relate").await, 2);
    assert_eq!(count(&db, "tubi_relate").await, 1);

    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec![stale.record_id.clone()],
            tube_branch_resets: vec![BRANCH],
            receipt: Some(test_receipt(root, 1)),
            ..ProjectionCommit::default()
        }],
    );
    let second = persist_root_on(target, &store, root)
        .await
        .expect("persist");
    assert_eq!(second.upserted, 1);
    assert_eq!(
        second.removed, 1,
        "掉了几何的来源只有陈旧那一件；管身那一段的来源 BRAN 自己还有几何，不算"
    );
    assert_eq!(count(&db, "inst_relate").await, 1);
    assert_eq!(
        count(&db, "tubi_relate").await,
        0,
        "上一轮的管身行跟着整片一起没"
    );
}


/// 2026-09-18 现场（BRAN 103320 / 145128 / 159862）：HPOS 沿管轴挪了，头段管**该不该有**判对了、
/// **多长**却还是基线那个值，停服务重启、`force` 重生成都不动。机理：管身的 `aabb` / `trans`
/// 按身份做键（身份在几何变了之后也不变），插入是 `INSERT IGNORE`，而 HEAD 的分支重置只删关系行、
/// 整片删又排在重置之后读到空集——第一次发布的那条 `trans` 从此没人删得到，每一轮的新变换都落空。
/// 这里钉的就是那一根管：同一条身份、第二次发布换了长度，库里读回来必须是新长度，且旧行不留。
#[tokio::test]
async fn a_regenerated_tube_overwrites_its_previous_transform_under_the_same_identity() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    let target = PersistTarget::new(&db, PersistMedium::Mem);

    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), tube_of_length(144.875)],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &store, root)
        .await
        .expect("first persist");
    assert_eq!(tube_scale_z(&db).await, vec![144.875]);

    // HPOS 退了 94.875mm：容器、序号、两端都没变，身份（记录 id）一字不变，只有长度变了。
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            tube_branch_resets: vec![BRANCH],
            upserts: vec![tube_of_length(50.0)],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &store, root)
        .await
        .expect("second persist");
    assert_eq!(
        tube_scale_z(&db).await,
        vec![50.0],
        "同一条身份第二次发布，库里必须是新长度，不许被第一次发布的那条 trans 钉住"
    );
    assert_eq!(
        count(&db, "trans").await,
        2,
        "元素一条 + 管身一条：旧变换要被删掉，不许留成孤儿"
    );
    assert_eq!(count(&db, "aabb").await, 2, "盒同理");
}


/// 修法之前的分支重置只删关系行，库里已经留下一批**没人指着**的旧 `trans` / `aabb`
/// （身份消失过一轮——缝退化成 0、成员被删——之后又建回来的那种，E1→E2）。重置沿指针捞不到
/// 它们，所以本轮要插的管身还得按身份把同 id 的旧行先删一遍（[`render_tube_identity_sweep`]），
/// 否则 `INSERT IGNORE` 撞上孤儿，建回来的管又是旧长度。
#[tokio::test]
async fn an_orphaned_identity_row_does_not_pin_a_returning_tube() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    let target = PersistTarget::new(&db, PersistMedium::Mem);

    // 孤儿：同一条身份上一世的变换，关系行早没了。
    let stale = sql_value(&transform_value(DMat4::from_scale(glam::DVec3::new(
        1.0, 1.0, 144.875,
    ))));
    db.query(format!("CREATE trans:⟨{TUBE_A}⟩ SET d = {stale};"))
        .await
        .expect("seed orphan")
        .check()
        .expect("seed orphan statement");

    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), tube_of_length(50.0)],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &store, root)
        .await
        .expect("persist");
    assert_eq!(
        tube_scale_z(&db).await,
        vec![50.0],
        "建回来的管身要带自己的长度，不许被没人指着的旧 trans 钉住"
    );
    assert_eq!(count(&db, "trans").await, 2);
}


/// spool 重放那一路同样先按身份清管身的盒 / 变换，再插 `Initial` 那批行。
#[test]
fn a_spooled_root_sweeps_tube_identities_before_inserting() {
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), tube_record(0, TUBE_A)],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    let sql = render_spooled_root(&store, root).expect("render");
    let sweep = sql
        .find(&format!(
            "LET $tube_sweep_trans = [trans:⟨{TUBE_A}⟩];\nDELETE $tube_sweep_trans;"
        ))
        .expect(&format!("管身变换按身份先删: {sql}"));
    assert!(
        sql.contains(&format!(
            "LET $tube_sweep_aabb = [aabb:⟨{TUBE_A}⟩];\nDELETE $tube_sweep_aabb;"
        )),
        "盒同理: {sql}"
    );
    let insert = sql.find("INSERT IGNORE INTO trans [").expect("插变换");
    assert!(sweep < insert, "先删后插: {sql}");
}


/// 不完整投影没有根回执时，缺席不能被解释成孤儿。
///
/// 两种走法落到这里——有人把「生成是整棵子树的」优化成「祖先根跳过嵌套根省重复计算」
/// （core 的 R10 干的正是这件事），或者进程重启后存储是空的、只重投影了一根
/// （`ModelMemoryStore` 是进程内的，**没有从库回灌的路径**）。
///
/// 背景见 `docs/specs/core3d-partial-update-conformance.md` §8 与 R22。
#[tokio::test]
async fn an_unreceipted_partial_projection_does_not_delete_nested_root_rows() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let ancestor_root = RefNo::new(24383, 1);

    let full = ModelMemoryStore::default();
    full.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), nested_root_record()],
            receipt: Some(test_receipt(ancestor_root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    persist_root_on(target, &full, ancestor_root)
        .await
        .expect("persist ancestor");
    assert_eq!(count(&db, "inst_relate").await, 2);

    // 换一份只覆盖祖先根自己那一件的投影。
    let partial = ModelMemoryStore::default();
    partial.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record()],
            ..ProjectionCommit::default()
        }],
    );
    let rows = persist_root_on(target, &partial, ancestor_root)
        .await
        .expect("persist ancestor");
    assert_eq!(rows.removed, 0, "没有完整回执时不得把缺席解释成删除");
    assert_eq!(count(&db, "inst_relate").await, 2);
}


#[tokio::test]
async fn reconciliation_requires_a_matching_receipt_and_accepts_a_complete_empty_projection() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let target = PersistTarget::new(&db, PersistMedium::Mem);

    let full = ModelMemoryStore::default();
    full.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), nested_root_record()],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &full, root).await.unwrap();

    let mismatched = ModelMemoryStore::default();
    mismatched.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record()],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    assert!(persist_root_on(target, &mismatched, root).await.is_err());
    assert_eq!(
        count(&db, "inst_relate").await,
        2,
        "failed validation is non-mutating"
    );

    let empty = ModelMemoryStore::default();
    empty.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            receipt: Some(test_receipt(root, 0)),
            ..ProjectionCommit::default()
        }],
    );
    let rows = persist_root_on(target, &empty, root).await.unwrap();
    assert_eq!(rows.removed, 2);
    assert_eq!(count(&db, "inst_relate").await, 0);
}


/// ADR-080 D3 / A1：回执之下的记录**可以停在更早的会话**，比回执新的仍然是错。
///
/// 单元级发布（ADR-080）只重建变了的那几件，没动的记录留在上一次真正生成它的会话上，
/// 而回执整根前移到 T。这一条钉住那道对账从 `==` 放宽成 `<=` 之后的两端。两次都逐字核
/// 错误文本：陈旧那次若哪天又被拦下，错误会落在「incomplete」而不是「outside its receipt
/// scope」上，只判 `is_err()` 看不出差别。
#[tokio::test]
async fn a_record_may_lag_its_root_receipt_but_never_lead_it() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let target = PersistTarget::new(&db, PersistMedium::Mem);

    // 陈旧：回执在 42，没动的那件还停在 41——单元级发布之后的常态，必须放行。
    let lagging = ModelMemoryStore::default();
    lagging.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![
                baked_record(),
                ProjectedGeometry {
                    source_sesno: 41,
                    ..nested_root_record()
                },
            ],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &lagging, root)
        .await
        .expect("落后于回执的记录是单元级发布的正常产物");
    assert_eq!(count(&db, "inst_relate").await, 2);

    // 超前：记录比回执新 = 有人把几何投进来却没盖章，这根的全集不再是回执说的那一份。
    let leading = ModelMemoryStore::default();
    leading.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![
                baked_record(),
                ProjectedGeometry {
                    source_sesno: 43,
                    ..nested_root_record()
                },
            ],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    let error = persist_root_on(target, &leading, root)
        .await
        .expect_err("记录比回执新必须拦下")
        .to_string();
    assert!(
        error.contains("outside its receipt scope"),
        "拦是拦下了，但理由不对：{error}"
    );
    assert_eq!(count(&db, "inst_relate").await, 2, "被拦下的那轮不得改库");
}


/// ADR-080 A5：`Partial` 之后整根落盘（D7）过得了 D3 那道对账，库里的几何行与 regen 路逐字相同。
///
/// 两条路从同一份 S=42 基线出发（烘焙件 + 共享图元件 + 一段管身，各自先落一次库），T=43 只有
/// 烘焙件换了网格：regen 路整根重投三件、全部盖 43；unit 路只以 `Partial` 投那一件，另两件停在 42，
/// 回执由存储在写锁里盖到 43（D5）。两边各再 `persist_root` 一次——unit 路**不得**报「outside its
/// receipt scope」（D3 放宽成 `<=` 之前它必撞这条）；七张表按 id 回读，除 `model_sesno` 之外
/// **逐字相同**。`model_sesno` 那一列正是 D3 放宽的地方，单独核：regen 路三件都是 43，unit 路只有
/// 换了网格的那件是 43、另两件停在 42。D7 的账顺手钉住：`Partial` 之后落盘仍写整根三条
/// （`upserted == 3`），不是只写变了的那一件。
#[tokio::test]
async fn a_partial_commit_persists_the_same_rows_as_a_regen_commit_and_only_model_sesno_lags() {
    const TABLES: [&str; 7] = [
        "inst_relate",
        "inst_info",
        "geo_relate",
        "inst_geo",
        "aabb",
        "trans",
        "tubi_relate",
    ];
    const SESNO_TABLES: [&str; 3] = ["inst_relate", "inst_info", "tubi_relate"];
    let root = RefNo::new(24383, 1);
    let baseline = || {
        vec![
            baked_record(),
            other_canonical_record(),
            tube_record(0, TUBE_A),
        ]
    };
    let rebaked = ProjectedGeometry {
        source_sesno: 43,
        mesh_id: "e3d_baked_v2_cafef00d".into(),
        world_bounds: [[0.0, 0.0, 0.0], [1.5, 2.5, 3.5]],
        ..baked_record()
    };
    let receipt_at = |source_sesno: u32, geometry_count: usize, via: &str| RootReceipt {
        source_sesno,
        model_target: None,
        manifest_hash: format!("test-{geometry_count}"),
        geometry_count,
        published_line_count: 0,
        published_via: via.into(),
        room: None,
    };

    async fn rows_without_model_sesno(db: &Surreal<Any>, table: &str) -> Vec<SurValue> {
        let dumped = db
            .query(format!("SELECT * FROM {table} ORDER BY id;"))
            .await
            .expect("dump")
            .check()
            .expect("dump statement")
            .take::<surrealdb::Value>(0)
            .expect("dump rows")
            .into_inner();
        let SurValue::Array(rows) = dumped else {
            panic!("{table} 的查询结果不是数组");
        };
        rows.0
            .into_iter()
            .map(|mut row| {
                if let SurValue::Object(object) = &mut row {
                    object.remove("model_sesno");
                }
                row
            })
            .collect()
    }
    async fn model_sesno_by_id(db: &Surreal<Any>, table: &str) -> Vec<(String, i64)> {
        let rows: Vec<serde_json::Value> = db
            .query(format!(
                "SELECT <string>id AS id, model_sesno FROM {table} ORDER BY id;"
            ))
            .await
            .expect("model_sesno")
            .check()
            .expect("model_sesno statement")
            .take(0)
            .expect("model_sesno rows");
        rows.iter()
            .map(|row| {
                (
                    row["id"].as_str().expect("id").to_owned(),
                    row["model_sesno"].as_i64().expect("model_sesno"),
                )
            })
            .collect()
    }

    let mut dumps = Vec::new();
    let mut sesnos = Vec::new();
    for unit in [false, true] {
        let path = if unit { "unit" } else { "regen" };
        let db = surreal_mem().await;
        seed_pe(&db).await;
        let target = PersistTarget::new(&db, PersistMedium::Mem);
        let store = ModelMemoryStore::default();
        store.commit(
            ProjectionScope::Current,
            vec![ProjectionCommit {
                upserts: baseline(),
                receipt: Some((root, receipt_at(42, 3, "regen"))),
                ..ProjectionCommit::default()
            }],
        );
        persist_root_on(target, &store, root)
            .await
            .expect("S 端基线整根落库");

        if unit {
            // 只投换了网格的那一件；回执两格是占位，存储在写锁里按整根重算（D5）。
            let stamped = store.commit(
                ProjectionScope::Current,
                vec![ProjectionCommit {
                    scope: CommitScope::Partial,
                    upserts: vec![rebaked.clone()],
                    receipt: Some((root, receipt_at(43, 0, "unit"))),
                    ..ProjectionCommit::default()
                }],
            );
            assert_eq!(stamped.len(), 1);
            assert_eq!(stamped[0].1.source_sesno, 43);
            assert_eq!(stamped[0].1.geometry_count, 3, "局部回执由存储按整根盖章");
            assert_eq!(stamped[0].1.published_via, "unit");
        } else {
            store.commit(
                ProjectionScope::Current,
                vec![ProjectionCommit {
                    tube_branch_resets: vec![BRANCH],
                    upserts: baseline()
                        .into_iter()
                        .map(|record| {
                            if record.record_id == rebaked.record_id {
                                rebaked.clone()
                            } else {
                                ProjectedGeometry {
                                    source_sesno: 43,
                                    ..record
                                }
                            }
                        })
                        .collect(),
                    receipt: Some((root, receipt_at(43, 3, "regen"))),
                    ..ProjectionCommit::default()
                }],
            );
        }

        let rows = persist_root_on(target, &store, root)
            .await
            .unwrap_or_else(|error| panic!("{path} 路 T 端落库被拦：{error}"));
        assert_eq!(rows.upserted, 3, "{path} 路：D7 第一版仍按整根刷，三条都写");
        assert_eq!(rows.removed, 0, "{path} 路：没有来源掉了几何");
        assert_eq!(rows.commits, 1, "{path} 路：一根一笔事务");
        assert_eq!(count(&db, "inst_relate").await, 2);
        assert_eq!(count(&db, "tubi_relate").await, 1);

        let mut tables = Vec::new();
        for table in TABLES {
            tables.push((table, rows_without_model_sesno(&db, table).await));
        }
        dumps.push(tables);
        let mut by_table = Vec::new();
        for table in SESNO_TABLES {
            by_table.push((table, model_sesno_by_id(&db, table).await));
        }
        sesnos.push(by_table);
    }

    for ((table, regen), (_, unit)) in dumps[0].iter().zip(&dumps[1]) {
        assert!(!regen.is_empty(), "{table} 一行都没落下去");
        assert_eq!(regen.len(), unit.len(), "{table} 行数不一致");
        for (index, (regen, unit)) in regen.iter().zip(unit).enumerate() {
            assert_eq!(
                regen, unit,
                "{table} 第 {index} 行：`Partial` 之后落下去的与 regen 路不是同一行"
            );
        }
    }

    for (table, rows) in &sesnos[0] {
        assert!(!rows.is_empty(), "{table} 没有带 model_sesno 的行");
        for (id, sesno) in rows {
            assert_eq!(*sesno, 43, "regen 路整根重投，{table} {id} 该盖 43");
        }
    }
    let mut lagging = 0;
    let mut advanced = 0;
    for (table, rows) in &sesnos[1] {
        for (id, sesno) in rows {
            let is_rebaked = *table == "inst_relate" && id.contains("24383_73948");
            if is_rebaked {
                assert_eq!(*sesno, 43, "unit 路换了网格的那件要盖 43：{table} {id}");
                advanced += 1;
            } else {
                assert_eq!(
                    *sesno, 42,
                    "unit 路没动的记录停在上一次真正生成它的会话上（D3）：{table} {id}"
                );
                lagging += 1;
            }
        }
    }
    assert_eq!(
        (advanced, lagging),
        (1, 3),
        "一件前移、三行（两件 + 一段管身）停在 42"
    );
}


/// 一根一笔事务：三条记录（一件几何 + 同一分支的两段管身）与回执一起进同一笔，
/// 分支重置排在插入之前、管身槽位在这一笔里连号。切块退役之前这三条是靠「重置只进
/// 第一块、发号表跨块延续、回执在最后一块」维持的，现在由事务本身维持。
#[tokio::test]
async fn one_root_is_one_transaction_with_its_tubes_and_receipt() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);

    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![
                baked_record(),
                tube_record(0, TUBE_A),
                tube_record(0, TUBE_B),
            ],
            receipt: Some(test_receipt(root, 3)),
            ..ProjectionCommit::default()
        }],
    );

    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let rows = persist_root_on(target, &store, root)
        .await
        .expect("persist");
    assert_eq!(rows.upserted, 3);
    assert_eq!(rows.receipts, 1);
    assert_eq!(rows.commits, 1, "一根就是一笔事务，多少条记录都不拆");

    assert_eq!(count(&db, "inst_relate").await, 1);
    assert_eq!(
        count(&db, "tubi_relate").await,
        2,
        "同分支两段共用一张发号表，后一段不能盖掉前一段"
    );
    assert!(
        !table_exists(&db, "gen_root").await,
        "落库不再建任何逐根凭证行（ADR-079）"
    );
}


/// 嵌套根与祖先根各自携带完整记录、每根各自盖章；重复 id 由幂等写收敛。
/// 未提交的跨根认领会让前一根失败时后一根静默缺行，因此这里的发送账允许重复。
#[tokio::test]
async fn batched_persist_shares_chunks_across_roots_and_stamps_every_receipt() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let ancestor_root = RefNo::new(24383, 1);

    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), nested_root_record(), tube_record(0, TUBE_A)],
            receipt: Some(test_receipt(ancestor_root, 3)),
            ..ProjectionCommit::default()
        }],
    );
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            receipt: Some(test_receipt(NESTED_ROOT, 1)),
            ..ProjectionCommit::default()
        }],
    );

    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let batched = persist_roots_batched(
        target,
        &store,
        BATCH_DBNUM,
        &[ancestor_root, NESTED_ROOT],
        None,
    )
    .await
    .expect("batched persist");
    assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    assert_eq!(batched.groups, 1);
    let rows = batched.rows.expect("rows");
    assert_eq!(rows.medium, PersistMedium::Mem);
    assert_eq!(
        rows.upserted, 4,
        "祖先根 3 条 + 嵌套根自己的 1 条；重复 id 由库内幂等收敛"
    );
    assert_eq!(rows.removed, 0);
    assert_eq!(rows.receipts, 2);
    assert_eq!(
        rows.commits, 1,
        "多根的几何、房间边与回执应合成一笔原子事务"
    );
    assert_eq!(count(&db, "inst_relate").await, 2);
    assert_eq!(count(&db, "tubi_relate").await, 1);
    assert_eq!(publication_status_of(&store, ancestor_root).await, "ready");
    assert_eq!(publication_status_of(&store, NESTED_ROOT).await, "ready");
}


/// 对账只读一次库：库里挂在根名下、存储里已经没有的几何在下一批里被删掉，
/// 上一轮的管身随分支重置一起清。
#[tokio::test]
async fn batched_persist_reconciles_stale_rows_from_one_database_read() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);

    let store = ModelMemoryStore::default();
    let stale = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element {
            refno: "24383/9999".into(),
        },
        source_refno: RefNo::new(24383, 9999),
        ..baked_record()
    };
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), stale.clone(), tube_record(0, TUBE_A)],
            receipt: Some(test_receipt(root, 3)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let first = persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None)
        .await
        .expect("first batch");
    assert!(first.failed.is_empty());
    assert_eq!(first.rows.expect("rows").upserted, 3);
    assert_eq!(count(&db, "inst_relate").await, 2);
    assert_eq!(count(&db, "tubi_relate").await, 1);

    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec![stale.record_id.clone()],
            tube_branch_resets: vec![BRANCH],
            receipt: Some(test_receipt(root, 1)),
            ..ProjectionCommit::default()
        }],
    );
    let second = persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None)
        .await
        .expect("second batch");
    assert!(second.failed.is_empty());
    let rows = second.rows.expect("rows");
    assert_eq!(rows.upserted, 1);
    assert_eq!(
        rows.removed, 1,
        "掉了几何的来源只有陈旧那一件；管身那一段的来源 BRAN 自己还有几何，不算"
    );
    assert_eq!(count(&db, "inst_relate").await, 1);
    assert_eq!(
        count(&db, "tubi_relate").await,
        0,
        "上一轮的管身行跟着整片一起没"
    );
    assert_eq!(publication_status_of(&store, root).await, "ready");
}


/// 连落两批：第二批把上一批的一件几何从投影里拿掉，库里那一行必须跟着消失——
/// **而且整个过程一次对账读都没有**。
///
/// 旧写法靠「整库对账读 + 任务级快照」找出这一行，2026-09-10 那次 O(N²) 修复
/// （7997 实测 68 组累计读 180 万行、单笔事务从 400 ms 涨到 1,280 ms）就是在给那个读
/// 做性能抢救。现在整片删掉再整片插回，陈旧行没有机会存活，那个读也就不必存在。
#[tokio::test]
async fn a_second_batch_clears_the_rows_the_projection_dropped() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);

    let store = ModelMemoryStore::default();
    let stale = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element {
            refno: "24383/9999".into(),
        },
        source_refno: RefNo::new(24383, 9999),
        ..baked_record()
    };
    let target = PersistTarget::new(&db, PersistMedium::Mem);

    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), stale.clone(), tube_record(0, TUBE_A)],
            receipt: Some(test_receipt(root, 3)),
            ..ProjectionCommit::default()
        }],
    );
    persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None)
        .await
        .expect("first batch");
    assert_eq!(count(&db, "inst_relate").await, 2);
    assert_eq!(count(&db, "tubi_relate").await, 1);

    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec![stale.record_id.clone()],
            tube_branch_resets: vec![BRANCH],
            receipt: Some(test_receipt(root, 1)),
            ..ProjectionCommit::default()
        }],
    );
    persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None)
        .await
        .expect("second batch");
    assert_eq!(
        count(&db, "inst_relate").await,
        1,
        "投影里没有的行跟着整片一起消失，不需要先读出来点名"
    );
    assert_eq!(count(&db, "tubi_relate").await, 0);
}


/// ADR-072 D4（验收 ③）：合块落库提交之后，全局空间树**就地**追上投影——每条非管身记录
/// 在树上恰有一条条目、盒逐位等于它的 `world_bounds`、noun 逐字相同；管身不进树；
/// 被对账掉的来源从树上消失；再落一次换了盒的记录，树上换新不堆叠。全程不回读库：
/// 树里的盒来自 `ProjectedGeometry`，库里的 `aabb.d` 只是同一份值的落盘副本。
///
/// 本用例独占来源 `24383/73948`、`24383/500`、`24383/600`、`24383/9999` 在全局树上的条目，
/// 结束时清掉，不影响同进程其它用例。
#[tokio::test]
async fn batched_persist_converges_the_spatial_tree_from_projected_world_bounds() {
    use aios_core::room::room::GLOBAL_AABB_TREE;

    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);

    let stale = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element {
            refno: "24383/9999".into(),
        },
        source_refno: RefNo::new(24383, 9999),
        world_bounds: [[-9.0, -9.0, -9.0], [-8.0, -8.0, -8.0]],
        ..baked_record()
    };
    let mut moved = other_canonical_record();
    moved.world_bounds = [[10.0, 20.0, 30.0], [11.0, 22.0, 33.0]];
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![
                baked_record(),
                moved.clone(),
                stale.clone(),
                tube_record(0, TUBE_A),
            ],
            receipt: Some(test_receipt(root, 4)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::converging_for_test(&db, PersistMedium::Mem);
    let sources = [
        refno_from_e3d(BRANCH),
        refno_from_e3d(RefNo::new(24383, 500)),
        refno_from_e3d(RefNo::new(24383, 9999)),
    ];
    crate::fast_model::aabb_tree::evict_tree_entries_for_test(&sources).await;

    let first = persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None)
        .await
        .expect("first batch");
    assert!(first.failed.is_empty(), "{:?}", first.failed);

    let entries_of = |tree: &aios_core::accel_tree::acceleration_tree::AccelerationTree,
                      source: aios_core::RefnoEnum| {
        tree.iter()
            .filter(|entry| entry.refno == source.refno())
            .cloned()
            .collect::<Vec<_>>()
    };
    let expect_box = |record: &ProjectedGeometry| {
        parry3d::bounding_volume::Aabb::new(
            record.world_bounds[0].into(),
            record.world_bounds[1].into(),
        )
    };
    {
        let tree = GLOBAL_AABB_TREE.read().await;
        for record in [&baked_record(), &moved, &stale] {
            let entries = entries_of(&tree, refno_from_e3d(record.source_refno));
            assert_eq!(
                entries.len(),
                1,
                "{} 在树上恰一条: {entries:?}",
                record.record_id
            );
            assert_eq!(
                entries[0].aabb,
                expect_box(record),
                "盒 = 投影 world_bounds"
            );
            assert_eq!(entries[0].noun, record.noun, "noun 逐字进树");
        }
        assert!(
            tree.iter().all(|entry| entry.refno
                != refno_from_e3d(RefNo::new(24383, 10)).refno()
                && entry.refno != refno_from_e3d(RefNo::new(24383, 20)).refno()),
            "隐式管身不进树"
        );
    }

    // 第二批：9999 从投影里消失（被对账掉），500 的盒换了。
    let mut moved_again = moved.clone();
    moved_again.world_bounds = [[100.0, 200.0, 300.0], [101.0, 202.0, 303.0]];
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec![stale.record_id.clone()],
            upserts: vec![moved_again.clone()],
            receipt: Some(test_receipt(root, 3)),
            ..ProjectionCommit::default()
        }],
    );
    let second = persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None)
        .await
        .expect("second batch");
    assert!(second.failed.is_empty(), "{:?}", second.failed);
    // 9999 掉了几何；夹具管身的来源 BRAN 自己还有几何，不算进这个数
    //（与 `batched_persist_reconciles_stale_rows_from_one_database_read` 同一口径）。
    assert_eq!(second.rows.expect("rows").removed, 1, "9999 掉了几何");
    assert_eq!(count(&db, "inst_relate").await, 2, "库里只剩 73948 与 500");
    {
        let tree = GLOBAL_AABB_TREE.read().await;
        assert!(
            entries_of(&tree, refno_from_e3d(RefNo::new(24383, 9999))).is_empty(),
            "被对账掉的来源必须从树上消失"
        );
        let entries = entries_of(&tree, refno_from_e3d(RefNo::new(24383, 500)));
        assert_eq!(entries.len(), 1, "换盒不堆叠: {entries:?}");
        assert_eq!(entries[0].aabb, expect_box(&moved_again), "树上是新盒");
        assert_eq!(
            entries_of(&tree, refno_from_e3d(BRANCH))[0].aabb,
            expect_box(&baked_record()),
            "没动的记录原盒不变"
        );
    }
    // 树上的盒与库里落下的 aabb.d 是同一份值。
    let mut response = db
        .query("SELECT VALUE aabb.d FROM type::thing('inst_relate', '24383_500');")
        .await
        .expect("aabb query")
        .check()
        .expect("aabb statement");
    let landed: Option<parry3d::bounding_volume::Aabb> = response.take(0).expect("aabb row");
    assert_eq!(landed, Some(expect_box(&moved_again)));

    crate::fast_model::aabb_tree::evict_tree_entries_for_test(&sources).await;
}


/// ADR-072 D4 的源码钉（验收 ②）：`persist_roots_batched` / `persist_root_chunks_impl` 提交之后的
/// 空间收敛**不带**数据窗口（`file_round` / `active_data_window`）条件，也不再往
/// `spatial_reconcile` 意图行或 `task_effects` 内存账里寄名单；清边不再按窗口分叉；
/// 收敛的盒来自投影记录（`projected_tree_entry`），不回读库。回退即红。
#[test]
fn spatial_convergence_after_persist_is_unconditional_and_takes_projected_boxes() {
    let source = include_str!("../../model_db_adapter.rs");
    let production = source
        .split(concat!("#[cfg(test)]\n", "mod tests"))
        .next()
        .expect("production half");
    for retired in [
        "file_round.is_none()",
        "render_file_spatial_reconcile_upsert",
        "task_effects::record",
        "render_spatial_fragment",
        concat!("sync_tree_from_", "committed_pointers"),
    ] {
        assert!(
            !production.contains(retired),
            "落库路径不得再按窗口分叉 / 寄意图行（{retired}）"
        );
    }
    let batched = production
        .split_once("async fn persist_roots_batched_unacked_impl(")
        .expect("batched persist exists")
        .1
        .split_once("struct GroupOutcome")
        .expect("group outcome follows")
        .0;
    let converge = batched
        .split_once("if target.converge_spatial && total.commits > 0")
        .expect("合块落库提交后必须收敛空间树")
        .1;
    assert!(
        converge.contains("converge_tree_after_persist(") && converge.contains("boxes_all"),
        "收敛喂的是各组攒下的投影盒: {converge}"
    );
    assert!(
        !batched.contains("active_data_window().is_none()")
            && !batched.contains("baseline_window.is_none()"),
        "数据窗口只给对账基线当作用域键，不得门控收敛: {batched}"
    );
    let group = production
        .split_once("async fn persist_group(")
        .expect("persist_group exists")
        .1
        .split_once("/// The WS router can retain a pending response until reconnection.")
        .expect("publication request helpers follow")
        .0;
    assert!(
        group.contains("filter_map(crate::fast_model::aabb_tree::projected_tree_entry)"),
        "组内记录直接折成树条目: {group}"
    );
    assert!(
        !group.contains("file_round"),
        "persist_group 不再认识数据窗口: {group}"
    );
    let per_root = production
        .split_once("async fn persist_root_impl(")
        .expect("per-root persist exists")
        .1
        .split_once("/// 写入口径：**没有 UPDATE，也没有 UPSERT**。")
        .expect("write mode follows")
        .0;
    assert!(
        per_root.contains("if target.converge_spatial && commits > 0 {")
            && per_root.contains("tree_boxes,"),
        "逐根落库提交后同样无条件按投影盒收敛: {per_root}"
    );
    assert!(
        !per_root.contains("file_round"),
        "逐根落库不再认识数据窗口: {per_root}"
    );
}


/// 合块那一路同样是一笔：几何、房间边和回执不许分开提交。
#[tokio::test]
async fn batched_persist_keeps_one_root_in_one_transaction() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);

    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![
                baked_record(),
                tube_record(0, TUBE_A),
                tube_record(0, TUBE_B),
            ],
            receipt: Some(test_receipt(root, 3)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let batched = persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None)
        .await
        .expect("batched persist");
    assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    let rows = batched.rows.expect("rows");
    assert_eq!(rows.upserted, 3);
    assert_eq!(rows.commits, 1, "一组就是一笔事务");
    assert_eq!(count(&db, "inst_relate").await, 1);
    assert_eq!(
        count(&db, "tubi_relate").await,
        2,
        "同分支两段共用一张发号表，后一段不能盖掉前一段"
    );
    assert_eq!(publication_status_of(&store, root).await, "ready");
}


/// 一批只属于一个 dbnum（任务是隔离单元）；混进别的库的根整批拒收、一行不写。
#[tokio::test]
async fn batched_persist_refuses_roots_of_another_dbnum() {
    let db = surreal_mem().await;
    let store = ModelMemoryStore::default();
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let error = persist_roots_batched(
        target,
        &store,
        BATCH_DBNUM,
        &[RefNo::new(24383, 1), RefNo::new(1, 1)],
        None,
    )
    .await
    .expect_err("foreign root must be refused");
    assert!(error.to_string().contains("dbnum"), "{error}");
    assert_eq!(count(&db, "inst_relate").await, 0);
}


/// PDMS 的文本不许从字符串字面量里跑出来。`noun` 是库里读回来的，四字母代码撞上
/// 引号的概率约等于零——但这是口径不是概率，裸插值只要留一处，下一个加字段的人
/// 就会照抄。转义之后语句照旧跑得通，行上的值也一字不差。
#[tokio::test]
async fn a_quote_in_a_pdms_noun_never_escapes_its_string_literal() {
    let record = ProjectedGeometry {
        noun: "IT'S\\BAD".into(),
        ..baked_record()
    };
    let sql = render_records(&[record], WriteMode::Initial).expect("render");
    assert!(sql.contains(r"generic:'IT\'S\\BAD'"), "{sql}");

    let db = surreal_mem().await;
    seed_pe(&db).await;
    db.query(publication_transaction(&sql))
        .await
        .expect("publish")
        .check()
        .expect("publish statements");
    let mut response = db
        .query("SELECT VALUE generic FROM type::thing('inst_relate','24383_73948');")
        .await
        .expect("generic")
        .check()
        .expect("generic statement");
    assert_eq!(
        response.take::<Vec<String>>(0).expect("generic rows"),
        vec!["IT'S\\BAD".to_string()]
    );
}


/// `⟨⟩` 之间没有转义序列可用，所以那一档只能拒绝。铸 id 的地方一旦漏出别的字符，
/// 宁可整块渲染失败，也不要发出一条能被从中间拆开的语句。
#[test]
fn a_record_id_outside_the_machine_alphabet_is_refused() {
    let bad = ProjectedGeometry {
        record_id: "24383_1⟩,x:1".into(),
        ..baked_record()
    };
    let error = render_records(&[bad], WriteMode::Initial).expect_err("must refuse");
    assert!(format!("{error:#}").contains("字母表"), "{error:#}");

    let bad_mesh = ProjectedGeometry {
        mesh_id: "mesh⟩'".into(),
        ..baked_record()
    };
    assert!(render_records(&[bad_mesh], WriteMode::Initial).is_err());
}


/// 旧命名空间**还有人指着的时候一个字都不许删**。
///
/// 这不是防御性代码：切换之前写下的 `inst_relate` 用的就是不带前缀的 id，所以它们还活着，
/// 而 `out` / `aabb` / `world_trans` 三个指针一直指着 `direct_*`。AMS 7997 现场 22,040 行
/// 全是这个形状——那时候扫，等于把整库的包围盒与世界变换连根删掉。
#[tokio::test]
async fn the_legacy_sweep_refuses_while_anything_still_points_at_the_old_namespace() {
    let db = surreal_mem().await;
    seed_legacy_namespace(&db).await;
    db.query(
        "CREATE type::thing('inst_relate','24383_73948') SET \
         aabb=type::thing('aabb','direct_world_24383_73948');",
    )
    .await
    .expect("seed live pointer")
    .check()
    .expect("seed live pointer statements");

    let target = PersistTarget::new(&db, PersistMedium::Mem);
    sweep_legacy_prefixes(target).await.expect("sweep");
    assert_eq!(count(&db, "aabb").await, 1, "还有人指着，不许删");
    assert_eq!(count(&db, "inst_info").await, 1);

    // 指针改指新命名空间（= 这一根被重生成过了），旧行这才真的悬空。
    db.query(
        "UPDATE type::thing('inst_relate','24383_73948') SET \
         aabb=type::thing('aabb','24383_73948');",
    )
    .await
    .expect("repoint")
    .check()
    .expect("repoint statements");
    sweep_legacy_prefixes(target).await.expect("sweep");
    assert_eq!(count(&db, "aabb").await, 0);
    assert_eq!(count(&db, "inst_info").await, 0);
}


/// 旧共享本地盒（`aabb:direct_shared_<mesh>`）**留着**：活着的 `inst_geo` 行还指着它们，
/// 而 `inst_geo` 按 N2 只增不删——新一轮生成铸的是新 mesh id，旧那几行永远在库里。
///
/// 同一条也钉住反面：旧 `geo_relate`（`in` 指着旧 `inst_info`）**不是**活引用，它自己就是
/// 被删的那一批。把它算进守卫，清扫就永远拦住自己——7997 真库上正是这 7,908 行拦住了它。
#[tokio::test]
async fn the_legacy_sweep_keeps_the_shared_boxes_that_inst_geo_still_points_at() {
    let db = surreal_mem().await;
    db.query(
        "CREATE type::thing('aabb','direct_shared_123456789');\
         CREATE type::thing('aabb','direct_world_24383_73948');\
         CREATE inst_geo:⟨123456789⟩ SET aabb=type::thing('aabb','direct_shared_123456789');\
         CREATE type::thing('inst_info','direct_24383_73948');\
         CREATE type::thing('trans','direct_local_24383_73948');\
         INSERT RELATION IGNORE INTO geo_relate [{id:geo_relate:[type::thing('inst_info','direct_24383_73948'),inst_geo:⟨123456789⟩],in:type::thing('inst_info','direct_24383_73948'),out:inst_geo:⟨123456789⟩}];",
    )
    .await
    .expect("seed")
    .check()
    .expect("seed statements");

    let target = PersistTarget::new(&db, PersistMedium::Mem);
    sweep_legacy_prefixes(target).await.expect("sweep");

    assert_eq!(count(&db, "geo_relate").await, 0, "旧关系行不该拦住自己");
    assert_eq!(count(&db, "inst_info").await, 0);
    assert_eq!(count(&db, "trans").await, 0);
    assert_eq!(count(&db, "inst_geo").await, 1, "共享网格只增不删");
    let mut response = db
        .query("SELECT VALUE record::id(id) FROM aabb;")
        .await
        .expect("aabb")
        .check()
        .expect("aabb statement");
    assert_eq!(
        response.take::<Vec<String>>(0).expect("aabb rows"),
        vec!["direct_shared_123456789".to_string()],
        "世界盒扫走，inst_geo 还指着的共享本地盒留着"
    );
}


/// 清扫**按库一次**：扫完在库上盖标记，之后再调都不再全表扫。标记没盖住的话，
/// 每一次整库落库都要把三张表从头扫一遍。
#[tokio::test]
async fn the_legacy_sweep_runs_once_per_database() {
    let db = surreal_mem().await;
    seed_legacy_namespace(&db).await;
    let target = PersistTarget::new(&db, PersistMedium::Mem);

    sweep_legacy_prefixes(target).await.expect("sweep");
    assert_eq!(count(&db, "inst_info").await, 0, "旧命名空间该被扫走");

    // 再摆一行旧格式的：标记已经盖上，这一次不该再扫。
    db.query("CREATE type::thing('inst_info','direct_24383_500');")
        .await
        .expect("reseed legacy")
        .check()
        .expect("reseed legacy statements");
    sweep_legacy_prefixes(target).await.expect("sweep");
    assert_eq!(count(&db, "inst_info").await, 1, "扫过的库不再重扫");
}


/// 一根一笔事务之后就没有「写了一半」这回事了：中途失败 = 一行都没落、凭证一个字
/// 没动。此前这里要靠 `publication_status='publishing'` 把中间态标出来给读侧避让，
/// 现在中间态根本不存在，栅栏跟着切块一起退役。
#[tokio::test]
async fn a_failed_publication_leaves_neither_rows_nor_a_touched_credential() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);

    // 这一笔里有一条会被库拒收，整笔事务因此回滚。
    db.query("DEFINE EVENT reject_row ON TABLE inst_relate WHEN $after.generic = 'REJECT' THEN { THROW 'injected publication failure'; };").await.unwrap().check().unwrap();
    let doomed = ProjectedGeometry {
        record_id: "zzbad".into(),
        noun: "REJECT".into(),
        ..baked_record()
    };
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), doomed],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    assert!(persist_root_on(target, &store, root).await.is_err());
    assert_eq!(count(&db, "inst_relate").await, 0, "整笔回滚，一行都不留");
    assert!(
        !table_exists(&db, "gen_root").await,
        "失败的那一笔不许在库里留下任何逐根痕迹（ADR-079：库里本就没有凭证行）"
    );

    // 换成两条都渲染得出来的记录重跑：行落了，回执只进账（不落库）。
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), other_canonical_record()],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    let rows = persist_root_on(target, &store, root)
        .await
        .expect("persist");
    assert_eq!(rows.receipts, 1);
    assert_eq!(count(&db, "inst_relate").await, 2);
}


/// 没有回执的落库只 upsert 自己那几行，账上 `receipts = 0`（不整片删、不进账本）。
#[tokio::test]
async fn a_publish_without_a_receipt_never_touches_the_credential() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);

    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), other_canonical_record()],
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let rows = persist_root_on(target, &store, root)
        .await
        .expect("persist");
    assert_eq!(rows.receipts, 0);
    assert_eq!(count(&db, "inst_relate").await, 2);
}


/// 房间派生面与空间版本号回到发布事务上（ADR-060 P3）：被对账掉的来源两个方向的
/// 房间边一并清掉，拿到新几何的来源排一次房间重算，动过几何的每一块顺手把
/// `spatial_epoch` +1——少这一下，崩溃重启会按 sidecar 复用一棵停在旧盒上的树。
#[tokio::test]
async fn room_edges_and_the_spatial_epoch_ride_the_publication_transaction() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let stale = ProjectedGeometry {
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
            upserts: vec![baked_record(), stale.clone()],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    persist_root_on(target, &store, root)
        .await
        .expect("persist");

    // 陈旧几何的来源在房间里有一条归属边，一条面板边。
    db.query(
        "CREATE room:⟨1⟩;\
         RELATE pe:⟨24383_9999⟩->room_relate->room:⟨1⟩;\
         RELATE pe:⟨24383_9999⟩->room_panel_relate->room:⟨1⟩;\
         RELATE pe:⟨24383_73948⟩->room_relate->room:⟨1⟩;",
    )
    .await
    .expect("seed room")
    .check()
    .expect("seed room statements");
    let epoch_before = spatial_epoch(&db).await;

    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec![stale.record_id.clone()],
            receipt: Some(test_receipt(root, 1)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &store, root)
        .await
        .expect("persist");

    let mut response = db
        .query("SELECT VALUE <string>in FROM room_relate;")
        .await
        .expect("room edges")
        .check()
        .expect("room edge statement");
    assert_eq!(
        response.take::<Vec<String>>(0).expect("room edge rows"),
        vec!["pe:24383_73948".to_string()],
        "被移除的来源清边，拿到新几何的来源留着（重算自己会先清后写）"
    );
    assert_eq!(count(&db, "room_panel_relate").await, 0);
    assert!(
        spatial_epoch(&db).await > epoch_before,
        "动过几何的事务必须把 spatial_epoch 推高"
    );
    // 「留下来的那条几何要排一次房间重算」那一半随 pending 表退了（ADR-072 D5）；房间归属
    // 如今随每根的模型行同事务写（ADR-073 D1，见下面 `room_*` 一族用例）。
}


/// B/T4 三道闸（纯函数）：代号相等 + 构件集相等 + 回执带了边 → 用带来的；代号不等 / 少一个构件 /
/// 多一个构件 / 没带 → `None`（现算）。
#[test]
fn carried_edges_pass_only_when_generation_and_element_set_both_match() {
    use crate::fast_model::room_model::{RoomInput, carry_root_edges};
    let dir = tempfile::tempdir().unwrap();
    let calculator = room_calculator(dir.path());
    let records = vec![
        room_record(ROOM_ROOT_A, 100., 200.),
        room_record(RefNo::new(24383, 11), 300., 400.),
    ];
    let edges = calculator.calculate_for_root(&records).unwrap();
    assert!(!edges.is_empty(), "夹具前提：两件都在 R1 里");
    let carried = carry_root_edges(
        calculator.resident_generation(),
        records.iter().map(RoomInput::element),
        edges.clone(),
    );
    let generation = calculator.resident_generation();

    assert_eq!(
        carried_edges_for(Some(&carried), generation, &records).as_deref(),
        Some(edges.as_slice()),
        "三道闸都过 → 带来的边逐字回来"
    );
    assert!(
        carried_edges_for(None, generation, &records).is_none(),
        "没带"
    );
    assert!(
        carried_edges_for(Some(&carried), "other-generation", &records).is_none(),
        "代号不等（常驻中途换代 / 重启后旧产物）"
    );
    assert!(
        carried_edges_for(Some(&carried), generation, &records[..1]).is_none(),
        "回执覆盖的构件比本根记录多（局部发布后的整根形状）→ 现算"
    );
    let mut more = records.clone();
    more.push(room_record(RefNo::new(24383, 12), 700., 800.));
    assert!(
        carried_edges_for(Some(&carried), generation, &more).is_none(),
        "本根记录比回执覆盖的多（嵌套根共享记录）→ 现算，否则没动的构件的边会被删而不补"
    );
}


/// B/T4：`room_stage` 对带边的回执只渲染（`Carried`），渲出的语句与现算（`Recomputed`）**逐字相同**；
/// 任一道闸没过就现算；没有计算器 `NotComputed`。
#[test]
fn room_stage_renders_carried_edges_and_recomputes_when_a_gate_fails() {
    use crate::fast_model::room_model::{RoomInput, carry_root_edges};
    let dir = tempfile::tempdir().unwrap();
    let calculator = room_calculator(dir.path());
    let records = vec![
        room_record(ROOM_ROOT_A, 100., 200.),
        room_record(RefNo::new(24383, 11), 600., 700.),
    ];
    let edges = calculator.calculate_for_root(&records).unwrap();
    let carried = carry_root_edges(
        calculator.resident_generation(),
        records.iter().map(RoomInput::element),
        edges,
    );
    let share = |room: Option<crate::fast_model::model_memory_store::CarriedRoomEdges>| {
        let mut receipt = test_receipt(ROOM_ROOT_A, records.len()).1;
        receipt.room = room;
        RootShare {
            root: ROOM_ROOT_A,
            records: records.clone(),
            receipt: Some(receipt),
            point_sets: None,
            lines: None,
        }
    };

    let carried_share = [share(Some(carried.clone()))];
    let (with, failed) = room_stage(&carried_share, Some(&calculator));
    assert!(failed.is_empty());
    assert_eq!(with[0].room_source, RoomEdgeSource::Carried);
    let bare_share = [share(None)];
    let (without, failed) = room_stage(&bare_share, Some(&calculator));
    assert!(failed.is_empty());
    assert_eq!(without[0].room_source, RoomEdgeSource::Recomputed);
    assert_eq!(
        with[0].room_statements, without[0].room_statements,
        "带来的边渲出的语句与现算逐字相同（ADR-010 §9 的前提）"
    );
    assert_eq!(with[0].room_edges, without[0].room_edges);
    assert!(
        with[0]
            .room_statements
            .contains("INSERT RELATION INTO room_relate"),
        "{}",
        with[0].room_statements
    );

    let mut stale = carried.clone();
    stale.generation = "another-generation".into();
    let stale_share = [share(Some(stale))];
    let (stale, _) = room_stage(&stale_share, Some(&calculator));
    assert_eq!(
        stale[0].room_source,
        RoomEdgeSource::Recomputed,
        "代号不等 → 现算"
    );
    let mut partial = carried.clone();
    partial.elements.pop();
    let partial_share = [share(Some(partial))];
    let (partial, _) = room_stage(&partial_share, Some(&calculator));
    assert_eq!(
        partial[0].room_source,
        RoomEdgeSource::Recomputed,
        "构件集不等 → 现算"
    );
    let no_calculator = [share(Some(carried))];
    let (none, _) = room_stage(&no_calculator, None);
    assert_eq!(none[0].room_source, RoomEdgeSource::NotComputed);
    assert!(none[0].room_statements.is_empty());
}


/// 空 kv-mem 不预建 `pe` / `gen_root` / 属性表也必须能接住一根完整发布：
/// 模型行、房间边、数据库回执与进程 ACK 一次到位。
#[tokio::test]
async fn empty_kv_mem_publishes_an_indoor_root_without_attribute_ingestion() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let db = surreal_mem().await;
    let store = room_store(vec![root_commit(
        ROOM_ROOT_A,
        vec![room_record(ROOM_ROOT_A, 100., 200.)],
    )]);

    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&rooms),
    )
    .await
    .expect("publish into empty kv-mem");

    assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    assert_eq!(
        count(&db, "pe").await,
        0,
        "read-through must not ingest attributes"
    );
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()]
    );
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "ready");
    let ack = store
        .publication_ack(ProjectionScope::Current, ROOM_ROOT_A)
        .expect("complete publication ACK");
    assert_eq!(ack.source_sesno, 42);
    assert_eq!(ack.geometry_count, 1);
    assert!(ack.room_membership);
    // 代号是计算输入摘要，不是夹具的文件 composite（"rooms-fixture"）——ADR-073 D12。
    assert_eq!(
        ack.room_generation.as_deref(),
        Some(rooms.resident_generation())
    );
    assert_ne!(ack.room_generation.as_deref(), Some("rooms-fixture"));
    assert_eq!(ack.medium, PersistMedium::Mem);
}


/// ADR-073 D9 / 源码钉 14 (a)，`mem://` 真测：在册却没几何的面板 R3 **不阻断**——计算器照冻、根照常落库、
/// 没有一根进 `failed`；构件在 R1 里的新边照写，指向 R3 的**存量边原样保留**（保护集），不被
/// 「先删后插」当成「算出来是空的」抹掉。此前这一根在 `MemoryRoomCalculator::new` 就被
/// `ensure_complete()` 拦成「room calculator unavailable」。
#[tokio::test]
async fn a_registered_panel_without_geometry_keeps_its_old_edges_and_blocks_no_root() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator_with(dir.path(), 0., Some(BARE_PANEL_R3));
    assert_eq!(
        rooms.missing_panels(),
        &[refno_from_e3d(BARE_PANEL_R3)],
        "夹具前提：R3 在册、没几何"
    );
    let db = surreal_mem().await;
    // 上一版留下的、指向 R3 的存量边（与生产同一形状）：本轮判不了它，得留着。
    db.query(
        "INSERT RELATION INTO room_relate [{ id: room_relate:24383_700_24383_10, \
         in: pe:24383_700, out: pe:24383_10, room_num: 'R3', inside_count: 8, center_dist: 0.0 }];",
    )
    .await
    .expect("seed stale R3 edge")
    .check()
    .expect("seed statement");
    let store = room_store(vec![root_commit(
        ROOM_ROOT_A,
        vec![room_record(ROOM_ROOT_A, 100., 200.)],
    )]);

    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&rooms),
    )
    .await
    .expect("publish with a bare registered panel");

    assert!(
        batched.failed.is_empty(),
        "缺几何的面板不判死任何根: {:?}",
        batched.failed
    );
    assert_eq!(batched.room_edges, 1, "R1 的那条新边照写");
    assert_eq!(
        room_edges(&db).await,
        vec![
            "pe:24383_500->pe:24383_10".to_string(),
            "pe:24383_700->pe:24383_10".to_string(),
        ],
        "新边写了、指向 R3 的存量边留着（陈旧可恢复，抹平不可）"
    );
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "ready");
}


/// ADR-073 D13 / 源码钉 18 (e)，`mem://` 真测：面板搬了家（R1 的盒子沿 x 平移 2000）→ 用**新**计算器对
/// 本库现有几何整库重算 → 原来在 R1 里的构件 A 的边被删掉（A 自己一行几何没动、没重生）、ACK 的
/// 房间代号换成新台；搬回来再算一次，边又回来——两个方向都是同一条路。
#[tokio::test]
async fn moving_a_panel_updates_the_other_roots_edges_through_the_library_recompute() {
    let dir = tempfile::tempdir().unwrap();
    let before_move = room_calculator_with(dir.path(), 0., None);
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
        Some(&before_move),
    )
    .await
    .expect("seed A inside R1");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()]
    );

    // 面板搬走：R1 现在占 x 2000–3000，A（x 100–200）不在里面了。
    let after_move = room_calculator_with(dir.path(), 2000., None);
    assert_ne!(
        before_move.resident_generation(),
        after_move.resident_generation(),
        "面板几何变了 = 房间代号变了（D12）"
    );
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after_move,
        None,
        RootScope::All,
    )
    .await
    .expect("recompute after the panel moved");
    assert_eq!(
        (report.recomputed, report.room_edges, report.failed.len()),
        (1, 0, 0),
        "{report:?}"
    );
    assert!(
        room_edges(&db).await.is_empty(),
        "A 不再在任何面板里，它的旧边随重算删掉"
    );
    assert_eq!(
        store
            .publication_ack(ProjectionScope::Current, ROOM_ROOT_A)
            .expect("ACK stays")
            .room_generation
            .as_deref(),
        Some(after_move.resident_generation())
    );
    assert_eq!(
        count_record(&db, "inst_relate", "24383_10").await,
        1,
        "整库房间重算不动模型行"
    );

    // 搬回来：边回来，代号回到原来那台。
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &before_move,
        None,
        RootScope::All,
    )
    .await
    .expect("recompute after the panel moved back");
    assert_eq!((report.recomputed, report.room_edges), (1, 1), "{report:?}");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string()]
    );
}


/// d-819 / ADR-073 D13：整库房间边重算用**现有几何**、走逐根同一套渲染——重算后的边与逐根落库的
/// 逐字相同（幂等，ADR-010 §9 的对照物不多一条口径）；算不出的根边原样留、进 `failed`，其余照常；
/// 提交全过后 ACK 的房间代号对齐到本台计算器。
#[tokio::test]
async fn recomputing_a_librarys_room_edges_reuses_the_per_root_rendering_and_refreshes_acks() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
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
        Some(&rooms),
    )
    .await
    .expect("seed the library through the per-root path");
    let before = room_edges(&db).await;
    assert_eq!(before, vec!["pe:24383_500->pe:24383_10".to_string()]);

    // 模拟「面板那一侧变过、A 的 ACK 还挂着旧代号」：重算后要对齐回来。
    let mut stale = store
        .publication_ack(ProjectionScope::Current, ROOM_ROOT_A)
        .expect("seeded ACK");
    stale.room_generation = Some("old-generation".into());
    assert!(store.record_publication_ack(ProjectionScope::Current, ROOM_ROOT_A, stale));
    // 再来一根算不出的（盒子 NaN，`aabb_is_usable` 不认）：边原样（它本来就没有）、进 failed。
    store.commit(
        ProjectionScope::Current,
        vec![root_commit(
            ROOM_ROOT_B,
            vec![room_record(ROOM_ROOT_B, f32::NAN, 200.)],
        )],
    );

    // 调用方点名的 DbSet@T 根清单里两根都在投影里：一根都不回读库。
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &rooms,
        Some(&[ROOM_ROOT_A, ROOM_ROOT_B]),
        RootScope::All,
    )
    .await
    .expect("recompute the library's room edges");
    assert_eq!(
        (report.roots, report.recomputed, report.room_edges),
        (2, 1, 1),
        "{report:?}"
    );
    assert_eq!(
        (
            report.projected_roots,
            report.durable_roots,
            report.durable_records
        ),
        (2, 0, 0),
        "投影里有回执的根不回读库: {report:?}"
    );
    assert_eq!(
        report.covered_roots,
        vec![ROOM_ROOT_A, ROOM_ROOT_B],
        "覆盖到的根 = 投影里有回执的根（含算不出的那根），按 refno 序——调用方拿它对 DbSet@T 自证覆盖面"
    );
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.failed[0].0, ROOM_ROOT_B);
    assert!(
        report.failed[0].1.contains("could not be recomputed"),
        "{}",
        report.failed[0].1
    );
    assert_eq!(
        (report.commits, report.acks_refreshed),
        (1, 1),
        "{report:?}"
    );
    assert_eq!(
        room_edges(&db).await,
        before,
        "整库重算 == 逐根落库，逐边相等"
    );
    let ack = store
        .publication_ack(ProjectionScope::Current, ROOM_ROOT_A)
        .expect("ACK stays");
    assert_eq!(
        ack.room_generation.as_deref(),
        Some(rooms.resident_generation()),
        "ACK 的房间代号对齐到本台计算器"
    );
    assert!(
        store
            .publication_ack(ProjectionScope::Current, ROOM_ROOT_B)
            .is_none(),
        "算不出的根没有 ACK 可对齐"
    );
}


/// ADR-073 D13 / U1 第二半（2026-09-17）：**不在投影里的根回读库上几何**补算。A 经逐根路径落库（行 + 边）
/// 之后从投影里消失（模拟初始化的模型行 / 落盘形态重启前生成的根：库里有、投影里没有），面板搬家 → 整库
/// 重算点名 `DbSet@T = [A]` → A 的几何从 `inst_relate` 读回、用新计算器算：旧边删掉、模型行不动；搬回来
/// 再算，边逐字回来——回读那条路与逐根落库同一形状。回读的根没有进程内 ACK 可对齐（就绪由 D14 那一格
/// 作答）；点名里库上一行几何都没有的根算覆盖到、什么都不写；不是本库的根不认。
#[tokio::test]
async fn a_root_outside_the_projection_gets_its_room_edges_recomputed_from_the_durable_rows() {
    let dir = tempfile::tempdir().unwrap();
    let before_move = room_calculator_with(dir.path(), 0., None);
    let db = surreal_mem().await;
    let seeded = room_store(vec![root_commit(
        ROOM_ROOT_A,
        vec![room_record(ROOM_ROOT_A, 100., 200.)],
    )]);
    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &seeded,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&before_move),
    )
    .await
    .expect("seed A inside R1 through the per-root path");
    let before = room_edges(&db).await;
    assert_eq!(before, vec!["pe:24383_500->pe:24383_10".to_string()]);

    // 库里有 A 的行、投影里没有 A：空投影 = 落盘形态冷重启 / 初始化的模型行（ADR-077 D5）。
    let empty = room_store(vec![]);

    // 面板搬走：R1 现在占 x 2000–3000，A（x 100–200）不在里面了。点名 DbSet@T = [A] → 回读库上几何。
    let after_move = room_calculator_with(dir.path(), 2000., None);
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &empty,
        BATCH_DBNUM,
        &after_move,
        Some(&[ROOM_ROOT_A]),
        RootScope::All,
    )
    .await
    .expect("recompute A from its durable rows");
    assert_eq!(
        (
            report.projected_roots,
            report.durable_roots,
            report.durable_records
        ),
        (0, 1, 1),
        "{report:?}"
    );
    assert_eq!(
        (
            report.roots,
            report.recomputed,
            report.room_edges,
            report.failed.len(),
            report.acks_refreshed
        ),
        (1, 1, 0, 0, 0),
        "回读的根算了、边为空、没有 ACK 可对齐: {report:?}"
    );
    assert_eq!(report.covered_roots, vec![ROOM_ROOT_A]);
    assert!(
        room_edges(&db).await.is_empty(),
        "A 不再在任何面板里，它的旧边随回读重算删掉"
    );
    assert_eq!(
        count_record(&db, "inst_relate", "24383_10").await,
        1,
        "回读重算不动模型行"
    );

    // 搬回来：边逐字回来——回读库的那条路与逐根落库同一形状。
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &empty,
        BATCH_DBNUM,
        &before_move,
        Some(&[ROOM_ROOT_A]),
        RootScope::All,
    )
    .await
    .expect("recompute A after the panel moved back");
    assert_eq!(
        (report.durable_roots, report.recomputed, report.room_edges),
        (1, 1, 1),
        "{report:?}"
    );
    assert_eq!(
        room_edges(&db).await,
        before,
        "整库重算（回读库）== 逐根落库，逐边相等"
    );

    // 点名里的 B 库上一行几何都没有（从没生成过）：算覆盖到、什么都不写；别的库的根不认。
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &empty,
        BATCH_DBNUM,
        &before_move,
        Some(&[ROOM_ROOT_B, ROOM_ROOT_A, RefNo::new(24384, 10)]),
        RootScope::All,
    )
    .await
    .expect("recompute with an ungenerated root named");
    assert_eq!(
        report.covered_roots,
        vec![ROOM_ROOT_A, ROOM_ROOT_B],
        "按 refno 序、只认本库: {report:?}"
    );
    assert_eq!(
        (
            report.durable_roots,
            report.durable_records,
            report.recomputed,
            report.room_edges
        ),
        (2, 1, 1, 1),
        "{report:?}"
    );
    assert_eq!(room_edges(&db).await, before);
}
