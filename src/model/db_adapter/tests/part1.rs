use super::*;
use super::super::*;

/// `INSERT IGNORE`：只删关系行的话，同一条槽位下一轮插出来的关系仍指向那条没被覆盖的旧
/// 改成 999mm 之后，`/model/ensure force=true` 整根重生成也没把它写回来。
/// 2026-12 起管身的盒与变换是 `tubi_relate` 行上的值字段（`aabb_d` / `world_trans_d`），没有另外的
/// `aabb` / `trans` 行要顺指针追：重置就是按 id 把这根分支的关系行删尽，一句就够。
#[test]
fn a_branch_reset_deletes_every_tube_row_of_the_branch_by_id() {
    let sql = render_tube_branch_resets(&[RefNo::new(24381, 103320)]);
    assert_eq!(
        sql,
        "DELETE (SELECT VALUE id FROM tubi_relate WHERE in = pe:⟨24381_103320⟩);\n",
        "关系行按 id 点删，连没登记成边的历史行一起走；盒与变换随行同生同灭: {sql}"
    );
    assert!(!sql.contains("->tubi_relate"), "图遍历漏掉没登记成边的历史行，INSERT RELATION IGNORE 会把旧槽位留下: {sql}");
    assert!(!sql.contains("aabb") && !sql.contains("trans"), "没有单开的盒 / 变换行可删: {sql}");
}

/// 普通 `INSERT` 写下的 `tubi_relate` 不是图边。按 `pe->tubi_relate` 删会漏掉它，
/// 同槽位的 `INSERT RELATION IGNORE` 再把旧 mesh 留下——BRAN 上 HSTU / HPOS 重算了，
/// 画面仍是第一次发布的管。盒与变换以 `aabb_d` / `world_trans_d` 写在行上，关系行删尽它们就一起走；
/// 不带值字段的历史行也要能删掉。
#[tokio::test]
async fn a_branch_reset_deletes_tubi_rows_that_were_not_graph_edges() {
    let db = surreal_mem().await;
    db.query(crate::model::inst_relate::INST_RELATE_INDEX_SQL).await.unwrap().check().unwrap();
    db.query(
        "INSERT INTO tubi_relate [\
           {id:tubi_relate:[pe:⟨24381_103320⟩,0],in:pe:⟨24381_103320⟩,out:inst_geo:mesh1,\
            aabb_d:{mins:[0,0,0],maxs:[1,1,1]},world_trans_d:{scale:[1,1,144]}},\
           {id:tubi_relate:[pe:⟨24381_103320⟩,1],in:pe:⟨24381_103320⟩,out:inst_geo:mesh1}];\n\
         INSERT RELATION INTO tubi_relate [\
           {id:tubi_relate:[pe:⟨24381_103320⟩,2],in:pe:⟨24381_103320⟩,out:inst_geo:edgemesh,\
            aabb_d:{mins:[0,0,0],maxs:[2,2,2]},world_trans_d:{scale:[1,1,2]}},\
           {id:tubi_relate:[pe:⟨24381_999⟩,0],in:pe:⟨24381_999⟩,out:inst_geo:mesh1,\
            aabb_d:{mins:[0,0,0],maxs:[3,3,3]},world_trans_d:{scale:[1,1,3]}}];",
    )
    .await.unwrap().check().unwrap();
    let sql = render_tube_branch_resets(&[RefNo::new(24381, 103320)]);
    let predicated = assert_delete_block_never_iterates_a_table(&db, &sql, &[]).await;
    assert_eq!(predicated.len(), 1, "按 id 删关系只走一次 idx_tubi_relate_in: {predicated:?}");
    db.query(publication_transaction(&sql)).await.unwrap().check().unwrap();
    let rows: Vec<serde_json::Value> = db
        .query("SELECT <string>id AS id, world_trans_d.scale AS scale FROM tubi_relate;")
        .await.unwrap().check().unwrap().take(0).unwrap();
    assert!(
        rows.iter().all(|row| !row["id"].as_str().unwrap_or_default().contains("24381_103320")),
        "这根分支的非边行、缺值字段行、图边行都要消失: {rows:?}"
    );
    assert_eq!(rows.len(), 1, "只剩邻支那一条: {rows:?}");
    assert_eq!(rows[0]["scale"], json!([1, 1, 3]), "邻支的管连同它自己的变换原样留下: {rows:?}");
}

#[test]
fn the_slice_delete_is_emitted_before_the_branch_resets() {
    let roots = [packed_refno(BRANCH)];
    let branches = BTreeSet::from([(BRANCH.word0, BRANCH.word1)]);
    let sql = replacement_prelude(&[], &roots, &branches, &[]);
    let deletion = render_slice_delete(&roots);
    let reset = render_tube_branch_resets(&[BRANCH]);
    assert!(!deletion.is_empty() && !reset.is_empty());
    let after_delete = sql.strip_prefix(&deletion).expect("先清生成根");
    assert!(after_delete.starts_with(&reset), "再重置管身分支");
}

/// 整片删圈模型面写下的行（`model_sesno != NONE`），外加同根带几何指针的老行（`model_sesno = NONE`，关系行连同键的
#[test]
fn slice_delete_is_one_predicate_block_guarded_by_the_model_column() {
    assert!(render_slice_delete(&[]).is_empty());
    let sql = render_slice_delete(&[42, 43]);
    assert_eq!(sql.matches("model_sesno != NONE").count(), 2, "两张关系表各一道护栏: {sql}");
    assert_eq!(sql.matches("anc CONTAINSANY [42,43]").count(), 3, "多根合成一条谓词（模型面两张表 + 老行一句）: {sql}");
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
    assert!(!sql.contains("inst_geo"), "内容寻址的共享网格不分区、只增不删（ADR-060 D2）: {sql}");
    // 然后对每一行再去几千项的数组里线性找一遍——AMS 8000 上就是这一句把
    assert!(!sql.contains("DELETE aabb WHERE") && !sql.contains("DELETE trans WHERE"), "aabb / trans 必须按记录点删，不许下谓词: {sql}");
    for target in [
        "DELETE $slice_infos;",
        "type::thing('inst_relate', $key)",
        "LET $slice_tubes = SELECT VALUE id FROM tubi_relate WHERE anc CONTAINSANY [42,43] AND model_sesno != NONE;",
        "DELETE $slice_tubes;",
    ] {
        assert!(sql.contains(target), "{target} 也要跟着整片走: {sql}");
    }
    // 实例与管身的盒 / 变换是行上的值字段（`aabb_d` / `world_trans_d`），整片删不再碰 aabb / trans 表。
    assert!(
        !sql.contains("type::thing('aabb'") && !sql.contains("type::thing('trans'") && !sql.contains("$row."),
        "aabb / trans 表不再有按实例键或按指针的行可删: {sql}"
    );
}

/// 三种行形状各放一条——标准图元（`inst_relate` + `inst_info` + `geo_relate` + 同键
/// `aabb` / `trans`）、烘焙实体（没有 `out`，只有 `inst_relate` + 同键 `aabb` / `trans`）、
/// 隐式管身（`tubi_relate:[pe, 槽位]`，盒与变换按几何摘要另键）；再放三样不许动的——
/// 邻根的行、没有几何指针的属性面行（`model_sesno = NONE`）、内容寻址的 `inst_geo` 与它的本地盒。
/// 2026-10-24 多一条老生成链的行（`inst_relate:oldgeo`：与模型面同根、没有 `model_sesno`、带按摘要另键的
/// `inst_info` 可能被别的实例共用、不许跟着走；而模型面同键槽位里的孤儿（`aabb:oldgeo` / `trans:oldgeo` / `inst_info:oldgeo`，
/// 老行在时被 `INSERT IGNORE` 插进去、关系行却没落成的那些）必须一起走，不然新关系行指的就是第一轮的几何。
#[tokio::test]
async fn slice_delete_removes_every_representation_of_the_slice_and_nothing_else() {
    let db = surreal_mem().await;
    let packed = packed_refno(RefNo::new(7997, 10));
    let other = packed_refno(RefNo::new(7997, 20));
    // 模型面行的盒与变换是值字段；只有老生成链的行还指着按摘要另键的 aabb / trans。
    let boxed = "aabb_d:{mins:[0,0,0],maxs:[1,1,1]},world_trans_d:{scale:[1,1,1]}";
    db.query(format!(
        "INSERT INTO aabb [{{id:aabb:mesh1,d:1}},{{id:aabb:olddigest,d:1}}];\n\
         INSERT INTO trans [{{id:trans:olddigest,d:1}}];\n\
         INSERT INTO inst_geo [{{id:inst_geo:mesh1,aabb:aabb:mesh1}}];\n\
         INSERT INTO inst_info [{{id:inst_info:c1,model_sesno:5}},{{id:inst_info:n1,model_sesno:5}},\
                               {{id:inst_info:oldshared}},{{id:inst_info:oldgeo,model_sesno:4}}];\n\
         INSERT RELATION INTO geo_relate [\
            {{id:geo_relate:[inst_info:c1,inst_geo:mesh1],in:inst_info:c1,out:inst_geo:mesh1}},\
            {{id:geo_relate:[inst_info:n1,inst_geo:mesh1],in:inst_info:n1,out:inst_geo:mesh1}}];\n\
         INSERT INTO inst_relate [\
            {{id:inst_relate:c1,in:pe:⟨7997_11⟩,out:inst_info:c1,anc:[{packed}],{boxed},model_sesno:5}},\
            {{id:inst_relate:b1,in:pe:⟨7997_12⟩,booled_id:'mesh1',booled:true,anc:[{packed}],{boxed},model_sesno:5}},\
            {{id:inst_relate:n1,in:pe:⟨7997_21⟩,out:inst_info:n1,anc:[{other}],{boxed},model_sesno:5}},\
            {{id:inst_relate:legacy,in:pe:⟨7997_13⟩,anc:[{packed}],generic:'EQUI'}},\
            {{id:inst_relate:oldgeo,in:pe:⟨7997_15⟩,out:inst_info:oldshared,anc:[{packed}],\
              generic:'PIPE',aabb:aabb:olddigest,world_trans:trans:olddigest}}];\n\
         INSERT RELATION INTO tubi_relate [\
            {{id:tubi_relate:[pe:⟨7997_14⟩,0],in:pe:⟨7997_14⟩,out:inst_geo:mesh1,{boxed},anc:[{packed}],model_sesno:5}}];"
    ))
    .await.unwrap().check().unwrap();
    db.query(publication_transaction(&render_slice_delete(&[packed]))).await.unwrap().check().unwrap();
    let survivors: Vec<String> = db
        .query(
            "SELECT VALUE <string>id FROM aabb, trans, inst_geo, inst_info, geo_relate, \
             inst_relate, tubi_relate;",
        )
        .await.unwrap().check().unwrap().take(0).unwrap();
    let survivors = survivors.into_iter().collect::<BTreeSet<_>>();
    let expected = [
        "aabb:mesh1",
        "aabb:olddigest",
        "trans:olddigest",
        "inst_geo:mesh1",
        "inst_info:n1",
        "inst_info:oldshared",
        "geo_relate:[inst_info:n1, inst_geo:mesh1]",
        "inst_relate:n1",
        "inst_relate:legacy",
    ]
    .into_iter().map(str::to_owned).collect::<BTreeSet<_>>();
    assert_eq!(survivors, expected, "整片删之后只许剩下邻根、没有几何指针的属性面行、内容寻址的网格与它的本地盒，以及老行按摘要另键的盒 / 变换 / inst_info（老关系行本身必须走）");
}

/// `geo_relate` 按 `in` 分块读（[`GEO_RELATE_IN_CHUNK`] 一块）：一片跨好几块时每一块的边都要删到，邻根的边一条不碰。
#[tokio::test]
async fn slice_delete_reaches_geo_relate_rows_across_every_chunk() {
    let db = surreal_mem().await;
    let packed = packed_refno(RefNo::new(7997, 10));
    let other = packed_refno(RefNo::new(7997, 20));
    let count = GEO_RELATE_IN_CHUNK * 2 + 50;
    let mut sql = String::from("INSERT INTO inst_geo [{id:inst_geo:mesh1}];\n");
    for i in 0..=count {
        let anc = if i == count { other } else { packed };
        sql.push_str(&format!(
            "INSERT INTO inst_info [{{id:inst_info:k{i},model_sesno:5}}];\n\
             INSERT RELATION INTO geo_relate [{{id:geo_relate:[inst_info:k{i},inst_geo:mesh1],in:inst_info:k{i},out:inst_geo:mesh1}}];\n\
             INSERT INTO inst_relate [{{id:inst_relate:k{i},in:pe:⟨7997_{}⟩,out:inst_info:k{i},anc:[{anc}],model_sesno:5}}];\n",
            1000 + i
        ));
    }
    db.query(sql).await.unwrap().check().unwrap();
    db.query(publication_transaction(&render_slice_delete(&[packed]))).await.unwrap().check().unwrap();
    let edges: Vec<String> = db
        .query("SELECT VALUE <string>id FROM geo_relate;")
        .await.unwrap().check().unwrap().take(0).unwrap();
    assert_eq!(edges, vec![format!("geo_relate:[inst_info:k{count}, inst_geo:mesh1]")], "{count} 条片内的边分 3 块全删、邻根那条留下");
}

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
    .await.unwrap().check().unwrap();
    let sources = slice_sources_on(&db, &[packed]).await.unwrap();
    assert_eq!(
        sources,
        vec![refno_from_e3d(RefNo::new(7997, 11)), refno_from_e3d(RefNo::new(7997, 15)),],
        "模型面的 7997/11 和老行的 7997/15 都是来源；没指针的 7997/13 和邻根的 7997/21 不是"
    );
    assert!(slice_sources_on(&db, &[]).await.unwrap().is_empty());
}

#[test]
fn room_edges_clear_only_the_sources_that_lost_their_geometry() {
    let kept = GeometryId::Element { refno: "24383/1".into(), };
    let kept_refno = RefNo::new(24383, 1);
    let gone = refno_from_e3d(RefNo::new(24383, 2));
    let cleared = room_edges_to_clear([(&kept, kept_refno, "EQUI")], &[refno_from_e3d(kept_refno), gone], &BTreeSet::new());
    assert_eq!(cleared, vec![gone]);
}

#[tokio::test]
async fn oversized_local_publication_is_blocked_before_database_io() {
    let mut record = baked_record();
    record.mesh_id = "x".repeat(PUBLICATION_STATEMENT_HARD_CAP + 1);
    let shares = vec![RootShare { other_placements: Vec::new(),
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
    assert_eq!(publication_failure_kind(&error), PersistFailureKind::Blocked);
    assert_eq!(publication_failure_kind(&anyhow::anyhow!("unknown database failure")), PersistFailureKind::Retryable);
}

/// 共享原型行（`inst_geo:<mesh id>`）与发布顺序无关；而且它**只增不删、已有行赢**
/// `ON DUPLICATE KEY UPDATE` 降成了 `INSERT IGNORE`）——一行被手改过之后再次发布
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
            db.query(render_records(&[record.clone()], WriteMode::Initial).unwrap()).await.unwrap().check().unwrap();
        }
        let value:Vec<serde_json::Value>=db.query("SELECT <string>id AS id, <string>aabb AS aabb, meshed, visible, bad FROM inst_geo;").await.unwrap().check().unwrap().take(0).unwrap();
        states.push(value);
        db.query("UPDATE inst_geo:⟨123456789⟩ SET visible=false,aabb=NONE;").await.unwrap().check().unwrap();
        db.query(render_records(&[tube.clone()], WriteMode::Initial).unwrap()).await.unwrap().check().unwrap();
        let kept: Vec<serde_json::Value> = db
            .query("SELECT visible, aabb != NONE AS has_aabb FROM inst_geo:⟨123456789⟩;")
            .await.unwrap().check().unwrap().take(0).unwrap();
        assert_eq!(kept.len(), 1, "再次发布不得复制或删掉共享原型行");
        assert_eq!(kept[0]["visible"], false);
        assert_eq!(kept[0]["has_aabb"], false, "INSERT IGNORE 撞上已有 id 必须原样保留旧行：{}", kept[0]);
    }
    assert_eq!(states[0], states[1]);
    assert_eq!(states[0].len(), 1);
}

/// 真写进两个库之后逐行逐字段相同。`--bindbench` 量的是这两条路的耗时差，而差值只有在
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
            .use_db(if bind { "bind" } else { "text" }).await.unwrap();
        if bind {
            let statements = bound
                .iter()
                .enumerate()
                .map(|(index, table)| table.statement(&format!("p{index}")))
                .collect::<String>();
            let mut query = db.query(publication_transaction(&statements));
            for (index, table) in bound.iter().enumerate() {
                query = query.bind((format!("p{index}"), SurValue::Array(SurArray::from(table.rows.clone()))));
            }
            query.await.unwrap().check().unwrap();
        } else {
            db.query(publication_transaction(&text)).await.unwrap().check().unwrap();
        }
        let mut tables = Vec::new();
        for table in &bound {
            let dumped = db
                .query(format!("SELECT * FROM {} ORDER BY id;", table.table))
                .await.unwrap().check().unwrap().take::<surrealdb::Value>(0).unwrap().into_inner();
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
            assert_eq!(left, right, "{} 第 {index} 行：文本与参数两条路落下去的不是同一行", table.table);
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
        "INSERT IGNORE INTO inst_relate [{{id:type::thing('inst_relate','24383_73948'),in:type::thing('pe','24383_73948'),booled_id:'e3d_baked_v2_deadbeef',booled:true,bad_bool:false,solid:true,generic:'EQUI',dbnum:7997,anc:[104724187652316,104724187578369],aabb_d:{{mins:[0.0,0.0,0.0],maxs:[1.0,2.0,3.0]}},world_trans_d:{world},model_sesno:42}}];\n"
    );
    assert_eq!(sql, expected.replace("];\n", "] RETURN NONE;\n"));
}

/// 增量那一档在同一批前面多一组按 id 的删除——`INSERT IGNORE` 撞上已有 id 会保留旧行，
#[test]
fn an_incremental_batch_deletes_the_ids_first() {
    let sql = render_records(&[baked_record()], WriteMode::Incremental).expect("render");
    let expected_head = "DELETE (SELECT VALUE id FROM geo_relate WHERE in=type::thing('inst_info','24383_73948'));\n\
         DELETE type::thing('inst_info','24383_73948');\n\
         DELETE type::thing('inst_relate','24383_73948');\n";
    assert!(sql.starts_with(expected_head), "{sql}");
    assert_eq!(
        &sql[expected_head.len()..],
        render_records(&[baked_record()], WriteMode::Initial).expect("render"),
        "删除之后的那一半与初始化逐字相同"
    );
}

/// 多个元素共用一个规范网格时，按 mesh 做键的本地盒与 `inst_geo` 一批只写一行，每个元素的关系行照旧各一条。
#[test]
fn instances_sharing_a_canonical_mesh_write_its_local_box_once() {
    let second = ProjectedGeometry {
        record_id: "24383_600".into(),
        geometry_id: GeometryId::Element { refno: "24383/600".into() },
        source_refno: RefNo::new(24383, 600),
        ..canonical_record()
    };
    let sql = render_records(&[canonical_record(), second], WriteMode::Initial).expect("render");
    assert_eq!(sql.matches("{id:type::thing('aabb','123456789')").count(), 1, "{sql}");
    assert_eq!(sql.matches("{id:inst_geo:⟨123456789⟩").count(), 1, "{sql}");
    assert!(sql.contains("{id:type::thing('inst_relate','24383_73948')"), "{sql}");
    assert!(sql.contains("{id:type::thing('inst_relate','24383_600')"), "{sql}");
}

/// 共享图元走的是另一条老协议：网格挂 `inst_geo`（本地盒按 mesh 做键，多个元素共用
#[test]
fn a_canonical_record_keeps_the_shared_mesh_contract() {
    let sql = render_records(&[canonical_record()], WriteMode::Initial).expect("render");
    let local = sql_value(&transform_value(DMat4::IDENTITY));
    assert!(sql.contains("{id:type::thing('aabb','123456789'),d:{mins:[-1.0,-1.0,0.0],maxs:[1.0,1.0,2.0]}}"));
    assert!(!sql.contains("INSERT IGNORE INTO trans"), "trans 表不再有行：世界变换写在 inst_relate.world_trans_d，本地变换写在 geo_relate 边上: {sql}");
    assert!(!sql.contains("type::thing('aabb','24383_73948')"), "实例不再单开世界盒行，aabb 表只剩按 mesh 做键的本地盒: {sql}");
    assert!(sql.contains("aabb_d:{mins:[0.0,0.0,0.0],maxs:[1.0,2.0,3.0]}"), "世界盒随 inst_relate 行内联: {sql}");
    assert!(sql.contains(
        "{id:inst_geo:⟨123456789⟩,meshed:true,visible:true,bad:false,aabb:type::thing('aabb','123456789')}"
    ));
    assert!(sql.contains(&format!(
        "{{id:geo_relate:[type::thing('inst_info','24383_73948'),inst_geo:⟨123456789⟩],in:type::thing('inst_info','24383_73948'),out:inst_geo:⟨123456789⟩,geom_refno:type::thing('pe','24383_73948'),transform:{local},visible:true,geo_type:'Pos'}}"
    )));
    assert!(sql.contains(&format!("insts_flat:[{{geo_hash:'123456789',transform:{local}}}]")));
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
    assert!(sql.contains("arrive:pe:⟨24383_20⟩,route_ordinal:0,aabb_d:"), "{sql}");
    assert!(sql.contains("out:inst_geo:⟨e3d_baked_v2_deadbeef⟩"));
    // 管身的世界盒与变换是行上的值字段，不再指向按身份做键的 aabb / trans 行。
    let world = sql_value(&transform_value(DMat4::IDENTITY));
    assert!(
        sql.contains(&format!("aabb_d:{{mins:[0.0,0.0,0.0],maxs:[1.0,2.0,3.0]}},world_trans_d:{world}")),
        "{sql}"
    );
    assert!(!sql.contains(TUBE_A), "管身身份不再出现在任何行键上: {sql}");
    assert!(!sql.contains("INSERT IGNORE INTO aabb") && !sql.contains("INSERT IGNORE INTO trans"), "{sql}");
    assert!(!sql.contains("INSERT IGNORE INTO inst_relate"));
}

#[test]
fn an_invalid_implied_tube_is_persisted_for_dashed_rendering() {
    let mut record = tube_record(0, TUBE_A);
    record.tube.as_mut().unwrap().invalid = true;
    let sql = render_records(&[record], WriteMode::Initial).expect("render");
    assert!(sql.contains("invalid:true"), "{sql}");
}

#[test]
fn tube_slots_are_branch_global_not_route_local() {
    let sql = render_records(&[tube_record(0, TUBE_A), tube_record(0, TUBE_B)], WriteMode::Initial).expect("render");
    assert!(sql.contains("id:tubi_relate:[pe:⟨24383_73948⟩,0]"));
    assert!(sql.contains("id:tubi_relate:[pe:⟨24383_73948⟩,1]"));
    assert_eq!(sql.matches("INSERT RELATION IGNORE INTO tubi_relate [").count(), 1);
}

/// 模型面零 UPDATE（plan 2026-09-06 Q4）：`inst_geo` 与别的表一样只 `INSERT IGNORE`，
/// 渲染出来的整段正文里不许再有 `ON DUPLICATE KEY UPDATE`，也不许有 `UPSERT`。
#[test]
fn model_rows_render_without_any_update_verb() {
    let sql = render_records(&[baked_record(), other_canonical_record()], WriteMode::Incremental).unwrap();
    assert!(sql.contains("INSERT IGNORE INTO inst_geo ["), "{sql}");
    assert!(!sql.contains("ON DUPLICATE KEY"), "{sql}");
    assert!(!sql.contains("UPSERT "), "{sql}");
    assert!(!sql.contains("UPDATE "), "几何行渲染不许出现 UPDATE（凭证栅栏与回执另有出处）: {sql}");
}

/// 删一条几何不碰共享网格：`inst_geo` 与盘上的 `.mesh` 都是内容寻址的，
#[test]
fn a_removal_never_deletes_a_shared_mesh() {
    let sql = render_removals(&[TUBE_A.into()]);
    assert!(sql.contains(&format!("DELETE type::thing('inst_relate','{TUBE_A}');")));
    assert!(sql.contains(&format!("DELETE type::thing('inst_info','{TUBE_A}');")));
    assert!(
        !sql.contains("type::thing('aabb'") && !sql.contains("type::thing('trans'"),
        "盒与变换是 inst_relate 上的值字段，删行即删尽；aabb 表里剩的只有共享网格的本地盒，不许碰: {sql}"
    );
    assert!(!sql.contains("DELETE inst_geo"));
    assert!(!sql.contains(".mesh"));
}

#[test]
fn no_row_id_carries_a_prefix() {
    let sql = render_records(&[baked_record(), other_canonical_record(), tube_record(0, TUBE_A),], WriteMode::Incremental)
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
    db.query(render_records(&[requested.clone(), unrelated], WriteMode::Initial).unwrap()).await.unwrap().check().unwrap();
    let probe: Vec<Value> = db
        .query(format!(
            "SELECT anc,dbnum,model_sesno != NONE AS structured FROM inst_relate WHERE anc CONTAINS {};",
            packed_refno(requested_root)
        ))
        .await.unwrap().check().unwrap().take(0).unwrap();
    assert_eq!(probe.len(), 1, "root lookup fixture: {probe:?}");
    let store = ModelMemoryStore::default();
    assert!(ensure_root_cached_on(&db, &store, requested_root).await.unwrap());
    assert!(store.records(ProjectionScope::Current).is_empty(), "a RocksDB availability probe must not hydrate kv-mem");
    assert!(store.receipt(ProjectionScope::Current, requested_root).is_none());
    assert!(store.receipt(ProjectionScope::Current, other_root).is_none());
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

/// 收成「这一片」之后，走不走索引决定它是 O(片) 还是 O(库)。回退成 `Iterate Table`
/// 索引用生产那份 [`INST_RELATE_INDEX_SQL`]，测的是启动序列真会建出来的那组。
/// 带谓词的只许四条：三条 `anc CONTAINSANY` 读（模型面两张表 + 同根带几何指针的老行，2026-10-24）与 `geo_relate` 按 `in` 的那句。
/// [`INST_RELATE_INDEX_SQL`]: crate::model::inst_relate::INST_RELATE_INDEX_SQL
#[tokio::test]
async fn slice_predicates_are_planned_through_ancestor_indexes() {
    let db = surreal_mem().await;
    db.query(crate::model::inst_relate::INST_RELATE_INDEX_SQL).await.unwrap().check().unwrap();
    let sql = render_slice_delete(&[packed_refno(RefNo::new(7997, 1)), packed_refno(RefNo::new(7997, 2)),]);
    assert_eq!(
        sql.lines().filter(|line| !line.trim().is_empty()).count(),
        9,
        "块的形状变了就来更新这条测试: {sql}"
    );
    let predicated = assert_delete_block_never_iterates_a_table(&db, &sql, &[("$slice_infos", "[inst_info:a, inst_info:b]")])
    .await;
    assert_eq!(predicated.len(), 4, "exactly the three anc reads and the geo_relate lookup carry predicates: {predicated:?}");
    assert!(
        predicated[1].contains("LET $slice_legacy_keys = SELECT VALUE record::id(id) FROM inst_relate"),
        "老行那一句也得走 anc 索引: {predicated:?}"
    );
    assert!(
        predicated[3].contains("array::clump($slice_infos, ") && predicated[3].contains("FROM geo_relate WHERE in IN $c"),
        "geo_relate 按 in 分块走索引: {predicated:?}"
    );
}

/// **分开读**各走各的索引再并——写成一条 `anc CONTAINS … OR in = $参数` 时优化器整条退回
/// `Iterate Table`（改写前这条测试就是这样红的），那是 spool 回放里的整表扫。
#[tokio::test]
async fn spooled_cleanup_predicates_are_planned_through_indexes() {
    let db = surreal_mem().await;
    db.query(crate::model::inst_relate::INST_RELATE_INDEX_SQL).await.unwrap().check().unwrap();
    let sql = render_spooled_scope_cleanup(RefNo::new(7997, 1));
    assert_eq!(
        sql.lines().filter(|line| !line.trim().is_empty()).count(),
        14,
        "块的形状变了就来更新这条测试: {sql}"
    );
    assert!(!sql.contains(" OR "), "两路作用域不许合成一条 OR 谓词——优化器会整条退回扫表: {sql}");
    let predicated = assert_delete_block_never_iterates_a_table(
        &db,
        &sql,
        &[("$mirror_owner", "type::thing('pe','7997_1')"), ("$mirror_infos", "[inst_info:a, inst_info:b]"),],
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
    assert!(error.to_string().contains("specific-publication-cause"), "{error}");
    assert!(error.to_string().contains("statement"), "{error}");

    // 回滚本身也钉住：`BEGIN … COMMIT` 里一句报错——显式 `THROW` 或表达式算不出（F3 落库
    // 同一笔事务」（房间边跟着几何走、stray 那一句跟着最后一笔）全靠这一条；memory 与
    // rocksdb 是同一台执行器在管（2026-09-19 用 bin/surreal.exe 2.1.4+45013fc9 两边都核过）。
    let response = db
        .query(
            "BEGIN TRANSACTION; CREATE publication_probe:two; \
             UPDATE publication_probe:two SET x = [] + ['a']; COMMIT TRANSACTION;",
        )
        .await.expect("transaction response");
    let error = check_publication_response(response).expect_err("must fail");
    assert!(error.to_string().contains("addition"), "{error}");
    let mut response = db.query("SELECT * FROM publication_probe;").await.expect("probe rows");
    let rows = response.take::<Vec<Value>>(0).expect("probe rows");
    assert!(
        rows.is_empty(),
        "a failed transaction must commit nothing, not even the statements before the failing one: {rows:?}"
    );
}

/// `inst_relate` 行上：缺任一件那一行就整行退回 slim 现值兜底，只慢不错。
#[tokio::test]
async fn the_flat_fast_path_finds_all_three_inline_copies() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let sql = render_records(&[baked_record()], WriteMode::Initial).expect("render");
    db.query(publication_transaction(&sql)).await.expect("publish").check().expect("publish statements");
    let mut response = db
        .query(
            "SELECT <string>in AS refno, anc[1] AS owner_packed, generic, \
             (aabb = NONE AND world_trans = NONE) AS no_links, aabb_d, world_trans_d, insts_flat, booled_id \
             FROM type::thing('inst_relate','24383_73948');",
        )
        .await.expect("flat").check().expect("flat statement");
    let rows = response.take::<Vec<Value>>(0).expect("flat rows");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row["no_links"], json!(true), "模型面行只带内联值，不再指向 aabb / trans 行: {row}");
    assert_eq!(
        row["aabb_d"],
        json!({"mins":[0.0,0.0,0.0],"maxs":[1.0,2.0,3.0]})
    );
    assert_eq!(row["world_trans_d"], transform_value(DMat4::IDENTITY));
    assert_eq!(row["booled_id"], json!("e3d_baked_v2_deadbeef"), "烘焙行的显示集就是 booled_id");
    assert!(row["insts_flat"].is_null(), "烘焙行不再重复写 insts_flat: {row}");
    assert_eq!(row["owner_packed"], json!(packed_refno(RefNo::new(24383, 1))), "owner 从 anc[1] 还原，写入侧的祖先链顺序得对得上");
}

#[tokio::test]
async fn the_plant_ui_instance_subquery_still_resolves_the_local_transform() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let sql = render_records(&[other_canonical_record()], WriteMode::Initial).expect("render");
    db.query(publication_transaction(&sql)).await.expect("publish").check().expect("publish statements");
    let mut response = db
        .query(
            "SELECT (select (transform ?? trans.d) as transform, record::id(out) as geo_hash \
             from out->geo_relate \
             where visible && out.meshed && (transform ?? trans.d) != none && geo_type='Pos') \
             AS insts FROM type::thing('inst_relate','24383_500');",
        )
        .await.expect("insts").check().expect("insts statement");
    let rows = response.take::<Vec<Value>>(0).expect("insts rows");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let insts = rows[0]["insts"].as_array().expect("insts array");
    assert_eq!(insts.len(), 1, "{rows:?}");
    assert_eq!(insts[0]["geo_hash"], json!("123456789"));
    assert_eq!(insts[0]["transform"], transform_value(DMat4::IDENTITY));
}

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
    .await.expect("seed").check().expect("seed statements");
    db.query(publication_transaction(&render_legacy_prefix_cleanup()))
        .await.expect("sweep").check().expect("sweep statements");
    assert_eq!(count(&db, "inst_info").await, 1);
    assert_eq!(count(&db, "aabb").await, 1);
    assert_eq!(count(&db, "trans").await, 1);
}

/// noun；库里模型面的行只剩几何行本身，没有任何一句 `gen_root` / `root_dependency`。
#[test]
fn a_receipt_settles_the_root_in_the_process_ledger_not_in_a_table() {
    use crate::model_domain::model_root_ledger as ledger;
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
    let source = include_str!("../../db_adapter.rs");
    let production = source
        .split(concat!("#[cfg(test)]\n", "mod tests"))
        .next().expect("production half");
    for forbidden in [
        "type::thing('gen_root'",
        "type::thing('root_dependency'",
        "publication_status='ready'",
    ] {
        assert!(!production.contains(forbidden), "落库适配器不许再写逐根凭证行: {forbidden}");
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
    assert!(sql.contains("LET $mirror_keys_by_anc = SELECT VALUE record::id(id) FROM inst_relate"));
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
    assert!(!sql.contains("gen_root"), "spool 里没有逐根凭证行可写（ADR-079）: {sql}");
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
        db.query(&sql).await.expect("submit spool transaction").check().expect("commit spool transaction");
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
    db.query(render_spooled_root(&store, root).unwrap()).await.unwrap().check().unwrap();
    let tombstone = render_spooled_scope_deletion(root, &[root], &[]);
    for _ in 0..2 {
        db.query(&tombstone).await.unwrap().check().unwrap();
    }
    assert_eq!(count(&db, "inst_relate").await, 0);
    assert!(!tombstone.contains("gen_root"), "{tombstone}");
}

#[test]
fn the_bracketed_tombstone_is_the_spooled_one_without_the_epoch_bump() {
    let root = RefNo::new(24383, 1);
    let branch = RefNo::new(24383, 2);
    let spooled = render_spooled_scope_deletion(root, &[root], &[branch]);
    let bracketed = render_bracketed_scope_deletion(root, &[root], &[branch]);
    let bump = format!(
        "{}\n",
        crate::spatial::aabb_tree::render_spatial_epoch_bump()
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
    .await.unwrap().check().unwrap();
    let tombstone = render_spooled_scope_deletion(root, &[root], &[]);
    assert!(tombstone.contains("DELETE $mirror_tubes;"), "{tombstone}");
    db.query(tombstone).await.unwrap().check().unwrap();
    assert_eq!(count(&db, "inst_relate").await, 0);
}

#[tokio::test]
async fn a_spooled_tombstone_removes_every_representation_of_the_root_and_nothing_else() {
    let db = surreal_mem().await;
    let root = RefNo::new(7997, 10);
    let packed = packed_refno(root);
    let other = packed_refno(RefNo::new(7997, 20));
    // 盒与变换以值字段写在行上；aabb 表里只有共享网格的本地盒。
    let boxed = "aabb_d:{mins:[0,0,0],maxs:[1,1,1]},world_trans_d:{scale:[1,1,1]}";
    db.query(format!(
        "INSERT INTO aabb [{{id:aabb:mesh1,d:1}}];\n\
         INSERT INTO inst_geo [{{id:inst_geo:mesh1,aabb:aabb:mesh1}}];\n\
         INSERT INTO inst_info [{{id:inst_info:c1,model_sesno:5}},{{id:inst_info:n1,model_sesno:5}}];\n\
         INSERT RELATION INTO geo_relate [\
            {{id:geo_relate:[inst_info:c1,inst_geo:mesh1],in:inst_info:c1,out:inst_geo:mesh1}},\
            {{id:geo_relate:[inst_info:n1,inst_geo:mesh1],in:inst_info:n1,out:inst_geo:mesh1}}];\n\
         INSERT INTO inst_relate [\
            {{id:inst_relate:c1,in:pe:⟨7997_11⟩,out:inst_info:c1,anc:[{packed}],{boxed},model_sesno:5}},\
            {{id:inst_relate:b1,in:pe:⟨7997_12⟩,booled_id:'mesh1',booled:true,anc:[{packed}],{boxed},model_sesno:5}},\
            {{id:inst_relate:own,in:pe:⟨7997_10⟩,booled_id:'mesh1',booled:true,{boxed},model_sesno:5}},\
            {{id:inst_relate:n1,in:pe:⟨7997_21⟩,out:inst_info:n1,anc:[{other}],{boxed},model_sesno:5}},\
            {{id:inst_relate:legacy,in:pe:⟨7997_13⟩,anc:[{packed}],generic:'EQUI'}}];\n\
         INSERT RELATION INTO tubi_relate [\
            {{id:tubi_relate:[pe:⟨7997_14⟩,0],in:pe:⟨7997_14⟩,out:inst_geo:mesh1,{boxed},anc:[{packed}],model_sesno:5}}];"
    ))
    .await.unwrap().check().unwrap();
    db.query(render_spooled_scope_deletion(root, &[root], &[])).await.unwrap().check().unwrap();
    let survivors: Vec<String> = db
        .query(
            "SELECT VALUE <string>id FROM aabb, trans, inst_geo, inst_info, geo_relate, \
             inst_relate, tubi_relate;",
        )
        .await.unwrap().check().unwrap().take(0).unwrap();
    let survivors = survivors.into_iter().collect::<BTreeSet<_>>();
    let expected = [
        "aabb:mesh1",
        "inst_geo:mesh1",
        "inst_info:n1",
        "geo_relate:[inst_info:n1, inst_geo:mesh1]",
        "inst_relate:n1",
        "inst_relate:legacy",
    ]
    .into_iter().map(str::to_owned).collect::<BTreeSet<_>>();
    assert_eq!(survivors, expected, "墓碑之后只许剩下邻根、属性面独有的行与内容寻址的网格");
}

/// 渲染出来的语句真能在库里跑通，落进的是旧那几张表：烘焙实体只占 `inst_relate`，
/// 共享图元多带一组 `inst_info + geo_relate + inst_geo`，管身只走 `tubi_relate`。
#[tokio::test]
async fn the_rendered_rows_land_in_the_legacy_tables() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let sql = render_records(&[baked_record(), other_canonical_record(), tube_record(0, TUBE_A),], WriteMode::Initial)
    .expect("render");
    db.query(publication_transaction(&sql)).await.expect("publish").check().expect("publish statements");
    assert_eq!(count(&db, "inst_relate").await, 2);
    assert_eq!(count(&db, "tubi_relate").await, 1);
    assert_eq!(count(&db, "inst_info").await, 1);
    assert_eq!(count(&db, "geo_relate").await, 1);
    assert_eq!(count(&db, "inst_geo").await, 2);
}

/// 同一个元素从烘焙换成共享图元，库里只剩新表示：`booled_id` 那半边先被清掉，
#[tokio::test]
async fn switching_a_representation_leaves_only_the_new_one() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    for record in [baked_record(), canonical_record()] {
        let sql = render_records(&[record], WriteMode::Incremental).expect("render");
        db.query(publication_transaction(&sql)).await.expect("publish").check().expect("publish statements");
    }

    assert_eq!(count(&db, "inst_relate").await, 1);
    let mut response = db
        .query("SELECT VALUE booled FROM inst_relate;").await.expect("booled").check().expect("booled statement");
    assert_eq!(response.take::<Vec<bool>>(0).expect("booled rows"), vec![false]);
}

#[tokio::test]
async fn persisting_a_root_drops_what_the_projection_no_longer_holds() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    let stale = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element { refno: "24383/9999".into(), },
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
    let first = persist_root_on(target, &store, root).await.expect("persist");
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
    let second = persist_root_on(target, &store, root).await.expect("persist");
    assert_eq!(second.upserted, 1);
    assert_eq!(second.removed, 1, "掉了几何的来源只有陈旧那一件；管身那一段的来源 BRAN 自己还有几何，不算");
    assert_eq!(count(&db, "inst_relate").await, 1);
    assert_eq!(count(&db, "tubi_relate").await, 0, "上一轮的管身行跟着整片一起没");
}

/// 按身份做键（身份在几何变了之后也不变），插入是 `INSERT IGNORE`，而 HEAD 的分支重置只删关系行、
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
    persist_root_on(target, &store, root).await.expect("first persist");
    assert_eq!(tube_scale_z(&db).await, vec![144.875]);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            tube_branch_resets: vec![BRANCH],
            upserts: vec![tube_of_length(50.0)],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &store, root).await.expect("second persist");
    assert_eq!(tube_scale_z(&db).await, vec![50.0], "同一条槽位第二次发布，库里必须是新长度，不许被第一次发布的那条 world_trans_d 钉住");
    assert_eq!(count(&db, "tubi_relate").await, 1, "旧槽位行被换掉，不堆叠");
    assert_eq!(count(&db, "trans").await, 0, "实例与管身都不再单开变换行");
    assert_eq!(count(&db, "aabb").await, 0, "烘焙实体与管身都不再单开盒行（只有共享网格才有本地盒）");
}

/// 否则 `INSERT IGNORE` 撞上孤儿，建回来的管又是旧长度。
#[tokio::test]
async fn a_stale_slot_row_does_not_pin_a_returning_tube() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    // 上一世留在同一条槽位上的管身行（带旧长度的 world_trans_d）：`INSERT RELATION IGNORE`
    // 撞上它就整行落空，必须被这一轮的整片删 / 分支重置先清掉。
    let stale = sql_value(&transform_value(DMat4::from_scale(glam::DVec3::new(1.0, 1.0, 144.875))));
    let anc = format!("[{},{}]", packed_refno(BRANCH), packed_refno(root));
    db.query(format!(
        "INSERT RELATION INTO tubi_relate [{{id:tubi_relate:[pe:⟨24383_73948⟩,0],in:pe:⟨24383_73948⟩,\
         out:inst_geo:stale,anc:{anc},model_sesno:5,world_trans_d:{stale}}}];"
    ))
        .await.expect("seed stale slot").check().expect("seed stale slot statement");
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), tube_of_length(50.0)],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &store, root).await.expect("persist");
    assert_eq!(tube_scale_z(&db).await, vec![50.0], "建回来的管身要带自己的长度，不许被同槽位的旧行钉住");
    assert_eq!(count(&db, "tubi_relate").await, 1);
    assert_eq!(count(&db, "trans").await, 0);
}

/// 管身的盒与变换随 `tubi_relate` 行内联，没有身份键的 aabb / trans 行要先扫；
/// 剩下的保证是「这根分支的旧槽位行先删、再 `INSERT RELATION IGNORE`」。
#[test]
fn a_spooled_root_resets_its_tube_branch_before_inserting_and_writes_no_identity_rows() {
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
    let reset = sql
        .find("DELETE (SELECT VALUE id FROM tubi_relate WHERE in = pe:⟨24383_73948⟩);")
        .expect(&format!("管身分支先按 id 重置: {sql}"));
    let insert = sql.find("INSERT RELATION IGNORE INTO tubi_relate [").expect("插管身");
    assert!(reset < insert, "先删后插: {sql}");
    assert!(sql[insert..].contains("aabb_d:") && sql[insert..].contains("world_trans_d:"), "盒与变换随行内联: {sql}");
    assert!(!sql.contains("$tube_sweep"), "身份清扫已退役: {sql}");
    assert!(
        !sql.contains("INSERT IGNORE INTO aabb") && !sql.contains("INSERT IGNORE INTO trans") && !sql.contains(TUBE_A),
        "烘焙实体与管身都不写 aabb / trans 行: {sql}"
    );
}

#[tokio::test]
async fn single_and_batched_publication_agree_on_replacement_eligibility() {
    for batched in [false, true] {
        let db = surreal_mem().await;
        seed_pe(&db).await;
        let root = RefNo::new(24383, 1);
        let target = PersistTarget::new(&db, PersistMedium::Mem);
        for (records, expected, accepted, remaining) in [
            (vec![baked_record(), nested_root_record()], Some(2), true, 2),
            (vec![baked_record()], None, true, 2),
            (vec![baked_record()], Some(2), false, 2),
            (vec![ProjectedGeometry { source_sesno: u32::MAX, ..baked_record() }], Some(1), false, 2),
            (vec![], Some(0), true, 0),
        ] {
            let store = ModelMemoryStore::default();
            store.commit(
                ProjectionScope::Current,
                vec![ProjectionCommit {
                    upserts: records,
                    receipt: expected.map(|n| test_receipt(root, n)),
                    ..ProjectionCommit::default()
                }],
            );
            let ok = if batched {
                let report = persist_roots_batched(target, &store, root.dbno(), &[root], None)
                    .await
                    .unwrap();
                report.failed.is_empty()
            } else {
                persist_root_on(target, &store, root).await.is_ok()
            };
            assert_eq!(ok, accepted, "batched={batched}, expected={expected:?}");
            assert_eq!(count(&db, "inst_relate").await, remaining, "batched={batched}");
        }
    }
}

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
    persist_root_on(target, &full, ancestor_root).await.expect("persist ancestor");
    assert_eq!(count(&db, "inst_relate").await, 2);
    let partial = ModelMemoryStore::default();
    partial.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![baked_record()],..ProjectionCommit::default() }],
    );
    let rows = persist_root_on(target, &partial, ancestor_root).await.expect("persist ancestor");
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
    assert_eq!(count(&db, "inst_relate").await, 2, "failed validation is non-mutating");
    let empty = ModelMemoryStore::default();
    empty.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { receipt: Some(test_receipt(root, 0)),..ProjectionCommit::default() }],
    );
    let rows = persist_root_on(target, &empty, root).await.unwrap();
    assert_eq!(rows.removed, 2);
    assert_eq!(count(&db, "inst_relate").await, 0);
}

/// 错误文本：陈旧那次若哪天又被拦下，错误会落在「incomplete」而不是「outside its receipt
#[tokio::test]
async fn a_record_may_lag_its_root_receipt_but_never_lead_it() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let lagging = ModelMemoryStore::default();
    lagging.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![
                baked_record(),
                ProjectedGeometry { source_sesno: 41,..nested_root_record() },
            ],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &lagging, root).await.expect("落后于回执的记录是单元级发布的正常产物");
    assert_eq!(count(&db, "inst_relate").await, 2);
    let leading = ModelMemoryStore::default();
    leading.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![
                baked_record(),
                ProjectedGeometry { source_sesno: 43,..nested_root_record() },
            ],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    let error = persist_root_on(target, &leading, root).await.expect_err("记录比回执新必须拦下").to_string();
    assert!(error.contains("outside its receipt scope"), "拦是拦下了，但理由不对：{error}");
    assert_eq!(count(&db, "inst_relate").await, 2, "被拦下的那轮不得改库");
}

/// 回执由存储在写锁里盖到 43（D5）。两边各再 `persist_root` 一次——unit 路**不得**报「outside its
#[tokio::test]
async fn a_partial_commit_persists_the_same_rows_as_a_regen_commit_and_only_model_sesno_lags() {
    // `trans` 表退役（世界变换内联为 `world_trans_d`）；`aabb` 只剩共享网格的本地盒。
    const TABLES: [&str; 6] = ["inst_relate", "inst_info", "geo_relate", "inst_geo", "aabb", "tubi_relate",];
    const SESNO_TABLES: [&str; 3] = ["inst_relate", "inst_info", "tubi_relate"];
    let root = RefNo::new(24383, 1);
    let baseline = || {
        vec![baked_record(), other_canonical_record(), tube_record(0, TUBE_A),]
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
            .expect("dump").check().expect("dump statement").take::<surrealdb::Value>(0).expect("dump rows").into_inner();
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
            .query(format!("SELECT <string>id AS id, model_sesno FROM {table} ORDER BY id;"))
            .await.expect("model_sesno").check().expect("model_sesno statement").take(0).expect("model_sesno rows");
        rows.iter()
            .map(|row| {
                (row["id"].as_str().expect("id").to_owned(), row["model_sesno"].as_i64().expect("model_sesno"))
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
        persist_root_on(target, &store, root).await.expect("S 端基线整根落库");
        if unit {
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
                                ProjectedGeometry { source_sesno: 43,..record }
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
            assert_eq!(regen, unit, "{table} 第 {index} 行：`Partial` 之后落下去的与 regen 路不是同一行");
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
                assert_eq!(*sesno, 42, "unit 路没动的记录停在上一次真正生成它的会话上（D3）：{table} {id}");
                lagging += 1;
            }
        }
    }
    assert_eq!((advanced, lagging), (1, 3), "一件前移、三行（两件 + 一段管身）停在 42");
}

#[tokio::test]
async fn one_root_is_one_transaction_with_its_tubes_and_receipt() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), tube_record(0, TUBE_A), tube_record(0, TUBE_B),],
            receipt: Some(test_receipt(root, 3)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let rows = persist_root_on(target, &store, root).await.expect("persist");
    assert_eq!(rows.upserted, 3);
    assert_eq!(rows.receipts, 1);
    assert_eq!(rows.commits, 1, "一根就是一笔事务，多少条记录都不拆");
    assert_eq!(count(&db, "inst_relate").await, 1);
    assert_eq!(count(&db, "tubi_relate").await, 2, "同分支两段共用一张发号表，后一段不能盖掉前一段");
    assert!(!table_exists(&db, "gen_root").await, "落库不再建任何逐根凭证行（ADR-079）");
}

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
        vec![ProjectionCommit { receipt: Some(test_receipt(NESTED_ROOT, 1)),..ProjectionCommit::default() }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let batched = persist_roots_batched(target, &store, BATCH_DBNUM, &[ancestor_root, NESTED_ROOT], None)
    .await.expect("batched persist");
    assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    assert_eq!(batched.groups, 1);
    let rows = batched.rows.expect("rows");
    assert_eq!(rows.medium, PersistMedium::Mem);
    assert_eq!(rows.upserted, 4, "祖先根 3 条 + 嵌套根自己的 1 条；重复 id 由库内幂等收敛");
    assert_eq!(rows.removed, 0);
    assert_eq!(rows.receipts, 2);
    assert_eq!(rows.commits, 1, "多根的几何、房间边与回执应合成一笔原子事务");
    assert_eq!(count(&db, "inst_relate").await, 2);
    assert_eq!(count(&db, "tubi_relate").await, 1);
    assert_eq!(publication_status_of(&store, ancestor_root).await, "ready");
    assert_eq!(publication_status_of(&store, NESTED_ROOT).await, "ready");
}

#[tokio::test]
async fn batched_persist_reconciles_stale_rows_from_one_database_read() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    let stale = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element { refno: "24383/9999".into(), },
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
    let first = persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None).await.expect("first batch");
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
    let second = persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None).await.expect("second batch");
    assert!(second.failed.is_empty());
    let rows = second.rows.expect("rows");
    assert_eq!(rows.upserted, 1);
    assert_eq!(rows.removed, 1, "掉了几何的来源只有陈旧那一件；管身那一段的来源 BRAN 自己还有几何，不算");
    assert_eq!(count(&db, "inst_relate").await, 1);
    assert_eq!(count(&db, "tubi_relate").await, 0, "上一轮的管身行跟着整片一起没");
    assert_eq!(publication_status_of(&store, root).await, "ready");
}

/// （7997 实测 68 组累计读 180 万行、单笔事务从 400 ms 涨到 1,280 ms）就是在给那个读
#[tokio::test]
async fn a_second_batch_clears_the_rows_the_projection_dropped() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    let stale = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element { refno: "24383/9999".into(), },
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
    persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None).await.expect("first batch");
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
    persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None).await.expect("second batch");
    assert_eq!(count(&db, "inst_relate").await, 1, "投影里没有的行跟着整片一起消失，不需要先读出来点名");
    assert_eq!(count(&db, "tubi_relate").await, 0);
}

/// 本用例独占来源 `24383/73948`、`24383/500`、`24383/600`、`24383/9999` 在全局树上的条目，
#[tokio::test]
async fn batched_persist_converges_the_spatial_tree_from_projected_world_bounds() {
    use aios_core::room::room::GLOBAL_AABB_TREE;
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let stale = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element { refno: "24383/9999".into(), },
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
            upserts: vec![baked_record(), moved.clone(), stale.clone(), tube_record(0, TUBE_A),],
            receipt: Some(test_receipt(root, 4)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::converging_for_test(&db, PersistMedium::Mem);
    let sources = [refno_from_e3d(BRANCH), refno_from_e3d(RefNo::new(24383, 500)), refno_from_e3d(RefNo::new(24383, 9999)),];
    crate::spatial::aabb_tree::evict_tree_entries_for_test(&sources).await;
    let first = persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None).await.expect("first batch");
    assert!(first.failed.is_empty(), "{:?}", first.failed);
    let entries_of = |tree: &aios_core::accel_tree::acceleration_tree::AccelerationTree,
                      source: aios_core::RefnoEnum| {
        tree.iter()
            .filter(|entry| entry.refno == source.refno())
            .cloned()
            .collect::<Vec<_>>()
    };
    let expect_box = |record: &ProjectedGeometry| {
        parry3d::bounding_volume::Aabb::new(record.world_bounds[0].into(), record.world_bounds[1].into())
    };
    {
        let tree = GLOBAL_AABB_TREE.read().await;
        for record in [&baked_record(), &moved, &stale] {
            let entries = entries_of(&tree, refno_from_e3d(record.source_refno));
            assert_eq!(entries.len(), 1, "{} 在树上恰一条: {entries:?}", record.record_id);
            assert_eq!(entries[0].aabb, expect_box(record), "盒 = 投影 world_bounds");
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
    let second = persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None).await.expect("second batch");
    assert!(second.failed.is_empty(), "{:?}", second.failed);
    // 9999 掉了几何；夹具管身的来源 BRAN 自己还有几何，不算进这个数
    //（与 `batched_persist_reconciles_stale_rows_from_one_database_read` 同一口径）。
    assert_eq!(second.rows.expect("rows").removed, 1, "9999 掉了几何");
    assert_eq!(count(&db, "inst_relate").await, 2, "库里只剩 73948 与 500");
    {
        let tree = GLOBAL_AABB_TREE.read().await;
        assert!(entries_of(&tree, refno_from_e3d(RefNo::new(24383, 9999))).is_empty(), "被对账掉的来源必须从树上消失");
        let entries = entries_of(&tree, refno_from_e3d(RefNo::new(24383, 500)));
        assert_eq!(entries.len(), 1, "换盒不堆叠: {entries:?}");
        assert_eq!(entries[0].aabb, expect_box(&moved_again), "树上是新盒");
        assert_eq!(entries_of(&tree, refno_from_e3d(BRANCH))[0].aabb, expect_box(&baked_record()), "没动的记录原盒不变");
    }
    let mut response = db
        .query("SELECT VALUE aabb_d FROM type::thing('inst_relate', '24383_500');")
        .await.expect("aabb query").check().expect("aabb statement");
    let landed: Option<parry3d::bounding_volume::Aabb> = response.take(0).expect("aabb row");
    assert_eq!(landed, Some(expect_box(&moved_again)));
    crate::spatial::aabb_tree::evict_tree_entries_for_test(&sources).await;
}

/// 空间收敛**不带**数据窗口（`file_round` / `active_data_window`）条件，也不再往
/// 收敛的盒来自投影记录（`projected_tree_entry`），不回读库。回退即红。
#[test]
fn spatial_convergence_after_persist_is_unconditional_and_takes_projected_boxes() {
    let source = include_str!("../../db_adapter.rs");
    let production = source
        .split(concat!("#[cfg(test)]\n", "mod tests"))
        .next().expect("production half");
    for retired in [
        "file_round.is_none()",
        "render_file_spatial_reconcile_upsert",
        "task_effects::record",
        "render_spatial_fragment",
        concat!("sync_tree_from_", "committed_pointers"),
    ] {
        assert!(!production.contains(retired), "落库路径不得再按窗口分叉 / 寄意图行（{retired}）");
    }
    let batched = production
        .split_once("async fn persist_roots_batched_unacked_impl(")
        .expect("batched persist exists").1.split_once("struct GroupOutcome").expect("group outcome follows").0;
    let converge = batched.split_once("if target.converge_spatial && total.commits > 0").expect("合块落库提交后必须收敛空间树").1;
    assert!(converge.contains("converge_tree_after_persist(") && converge.contains("boxes_all"), "收敛喂的是各组攒下的投影盒: {converge}");
    assert!(
        !batched.contains("active_data_window().is_none()")
            && !batched.contains("baseline_window.is_none()"),
        "数据窗口只给对账基线当作用域键，不得门控收敛: {batched}"
    );
    let group = production
        .split_once("async fn persist_group(")
        .expect("persist_group exists")
        .1
        .split_once("\npub async fn ensure_root_cached(")
        .expect("publication request helpers follow").0;
    let helper = production
        .split_once("pub(crate) fn collect_spatial_index_update(")
        .expect("collect_spatial_index_update exists")
        .1
        .split_once("pub(crate) struct RootAuxiliarySql")
        .expect("helper end");
    assert!(helper.0.contains("filter_map(crate::spatial::aabb_tree::projected_tree_entry)"), "共享树条目折叠来自 projected_tree_entry: {}", helper.0);
    assert!(group.contains("collect_spatial_index_update(&records)"), "组内记录直接折成树条目: {group}");
    assert!(!group.contains("file_round"), "persist_group 不再认识数据窗口: {group}");

}

#[tokio::test]
async fn batched_persist_keeps_one_root_in_one_transaction() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), tube_record(0, TUBE_A), tube_record(0, TUBE_B),],
            receipt: Some(test_receipt(root, 3)),
            ..ProjectionCommit::default()
        }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let batched = persist_roots_batched(target, &store, BATCH_DBNUM, &[root], None).await.expect("batched persist");
    assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    let rows = batched.rows.expect("rows");
    assert_eq!(rows.upserted, 3);
    assert_eq!(rows.commits, 1, "一组就是一笔事务");
    assert_eq!(count(&db, "inst_relate").await, 1);
    assert_eq!(count(&db, "tubi_relate").await, 2, "同分支两段共用一张发号表，后一段不能盖掉前一段");
    assert_eq!(publication_status_of(&store, root).await, "ready");
}

/// 一批只属于一个 dbnum（任务是隔离单元）；混进别的库的根整批拒收、一行不写。
#[tokio::test]
async fn batched_persist_refuses_roots_of_another_dbnum() {
    let db = surreal_mem().await;
    let store = ModelMemoryStore::default();
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let error = persist_roots_batched(target, &store, BATCH_DBNUM, &[RefNo::new(24383, 1), RefNo::new(1, 1)], None)
    .await.expect_err("foreign root must be refused");
    assert!(error.to_string().contains("dbnum"), "{error}");
    assert_eq!(count(&db, "inst_relate").await, 0);
}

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
    db.query(publication_transaction(&sql)).await.expect("publish").check().expect("publish statements");
    let mut response = db
        .query("SELECT VALUE generic FROM type::thing('inst_relate','24383_73948');")
        .await.expect("generic").check().expect("generic statement");
    assert_eq!(
        response.take::<Vec<String>>(0).expect("generic rows"),
        vec!["IT'S\\BAD".to_string()]
    );
}

#[test]
fn a_record_id_outside_the_machine_alphabet_is_refused() {
    let bad = ProjectedGeometry { record_id: "24383_1⟩,x:1".into(),..baked_record() };
    let error = render_records(&[bad], WriteMode::Initial).expect_err("must refuse");
    assert!(format!("{error:#}").contains("字母表"), "{error:#}");
    let bad_mesh = ProjectedGeometry { mesh_id: "mesh⟩'".into(),..baked_record() };
    assert!(render_records(&[bad_mesh], WriteMode::Initial).is_err());
}

/// 这不是防御性代码：切换之前写下的 `inst_relate` 用的就是不带前缀的 id，所以它们还活着，
/// 而 `out` / `aabb` / `world_trans` 三个指针一直指着 `direct_*`。AMS 7997 现场 22,040 行
#[tokio::test]
async fn the_legacy_sweep_refuses_while_anything_still_points_at_the_old_namespace() {
    let db = surreal_mem().await;
    seed_legacy_namespace(&db).await;
    db.query(
        "CREATE type::thing('inst_relate','24383_73948') SET \
         aabb=type::thing('aabb','direct_world_24383_73948');",
    )
    .await.expect("seed live pointer").check().expect("seed live pointer statements");
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    sweep_legacy_prefixes(target).await.expect("sweep");
    assert_eq!(count(&db, "aabb").await, 1, "还有人指着，不许删");
    assert_eq!(count(&db, "inst_info").await, 1);
    db.query(
        "UPDATE type::thing('inst_relate','24383_73948') SET \
         aabb=type::thing('aabb','24383_73948');",
    )
    .await.expect("repoint").check().expect("repoint statements");
    sweep_legacy_prefixes(target).await.expect("sweep");
    assert_eq!(count(&db, "aabb").await, 0);
    assert_eq!(count(&db, "inst_info").await, 0);
}

/// 旧共享本地盒（`aabb:direct_shared_<mesh>`）**留着**：活着的 `inst_geo` 行还指着它们，
/// 而 `inst_geo` 按 N2 只增不删——新一轮生成铸的是新 mesh id，旧那几行永远在库里。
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
    .await.expect("seed").check().expect("seed statements");
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    sweep_legacy_prefixes(target).await.expect("sweep");
    assert_eq!(count(&db, "geo_relate").await, 0, "旧关系行不该拦住自己");
    assert_eq!(count(&db, "inst_info").await, 0);
    assert_eq!(count(&db, "trans").await, 0);
    assert_eq!(count(&db, "inst_geo").await, 1, "共享网格只增不删");
    let mut response = db
        .query("SELECT VALUE record::id(id) FROM aabb;").await.expect("aabb").check().expect("aabb statement");
    assert_eq!(
        response.take::<Vec<String>>(0).expect("aabb rows"),
        vec!["direct_shared_123456789".to_string()],
        "世界盒扫走，inst_geo 还指着的共享本地盒留着"
    );
}

#[tokio::test]
async fn the_legacy_sweep_runs_once_per_database() {
    let db = surreal_mem().await;
    seed_legacy_namespace(&db).await;
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    sweep_legacy_prefixes(target).await.expect("sweep");
    assert_eq!(count(&db, "inst_info").await, 0, "旧命名空间该被扫走");
    db.query("CREATE type::thing('inst_info','direct_24383_500');")
        .await.expect("reseed legacy").check().expect("reseed legacy statements");
    sweep_legacy_prefixes(target).await.expect("sweep");
    assert_eq!(count(&db, "inst_info").await, 1, "扫过的库不再重扫");
}

#[tokio::test]
async fn a_failed_publication_leaves_neither_rows_nor_a_touched_credential() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    db.query("DEFINE EVENT reject_row ON TABLE inst_relate WHEN $after.generic = 'REJECT' THEN { THROW 'injected publication failure'; };").await.unwrap().check().unwrap();
    let doomed = ProjectedGeometry { record_id: "zzbad".into(), noun: "REJECT".into(),..baked_record() };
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
    assert!(!table_exists(&db, "gen_root").await, "失败的那一笔不许在库里留下任何逐根痕迹（ADR-079：库里本就没有凭证行）");
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            upserts: vec![baked_record(), other_canonical_record()],
            receipt: Some(test_receipt(root, 2)),
            ..ProjectionCommit::default()
        }],
    );
    let rows = persist_root_on(target, &store, root).await.expect("persist");
    assert_eq!(rows.receipts, 1);
    assert_eq!(count(&db, "inst_relate").await, 2);
}

#[tokio::test]
async fn a_publish_without_a_receipt_never_touches_the_credential() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let store = ModelMemoryStore::default();
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit { upserts: vec![baked_record(), other_canonical_record()],..ProjectionCommit::default() }],
    );
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let rows = persist_root_on(target, &store, root).await.expect("persist");
    assert_eq!(rows.receipts, 0);
    assert_eq!(count(&db, "inst_relate").await, 2);
}

/// `spatial_epoch` +1——少这一下，崩溃重启会按 sidecar 复用一棵停在旧盒上的树。
#[tokio::test]
async fn room_edges_and_the_spatial_epoch_ride_the_publication_transaction() {
    let db = surreal_mem().await;
    seed_pe(&db).await;
    let root = RefNo::new(24383, 1);
    let stale = ProjectedGeometry {
        record_id: "24383_9999".into(),
        geometry_id: GeometryId::Element { refno: "24383/9999".into(), },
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
    persist_root_on(target, &store, root).await.expect("persist");
    db.query(
        "CREATE room:⟨1⟩;\
         RELATE pe:⟨24383_9999⟩->room_relate->room:⟨1⟩;\
         RELATE pe:⟨24383_9999⟩->room_panel_relate->room:⟨1⟩;\
         RELATE pe:⟨24383_73948⟩->room_relate->room:⟨1⟩;",
    )
    .await.expect("seed room").check().expect("seed room statements");
    let epoch_before = spatial_epoch(&db).await;
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            removals: vec![stale.record_id.clone()],
            receipt: Some(test_receipt(root, 1)),
            ..ProjectionCommit::default()
        }],
    );
    persist_root_on(target, &store, root).await.expect("persist");
    let mut response = db
        .query("SELECT VALUE <string>in FROM room_relate;").await.expect("room edges").check().expect("room edge statement");
    assert_eq!(
        response.take::<Vec<String>>(0).expect("room edge rows"),
        vec!["pe:24383_73948".to_string()],
        "被移除的来源清边，拿到新几何的来源留着（重算自己会先清后写）"
    );
    assert_eq!(count(&db, "room_panel_relate").await, 0);
    assert!(spatial_epoch(&db).await > epoch_before, "动过几何的事务必须把 spatial_epoch 推高");
    // 如今随每根的模型行同事务写（ADR-073 D1，见下面 `room_*` 一族用例）。
}

/// 多一个构件 / 没带 → `None`（现算）。
#[test]
fn carried_edges_pass_only_when_generation_and_element_set_both_match() {
    use crate::room::model::{RoomInput, carry_root_edges};
    let dir = tempfile::tempdir().unwrap();
    let calculator = room_calculator(dir.path());
    let records = vec![room_record(ROOM_ROOT_A, 100., 200.), room_record(RefNo::new(24383, 11), 300., 400.),];
    let edges = calculator.calculate_for_root(&records).unwrap();
    assert!(!edges.is_empty(), "夹具前提：两件都在 R1 里");
    let carried = carry_root_edges(calculator.resident_generation(), records.iter().map(RoomInput::element), edges.clone());
    let generation = calculator.resident_generation();
    assert_eq!(
        carried_edges_for(Some(&carried), generation, &records).as_deref(),
        Some(edges.as_slice()),
        "三道闸都过 → 带来的边逐字回来"
    );
    assert!(carried_edges_for(None, generation, &records).is_none(), "没带");
    assert!(carried_edges_for(Some(&carried), "other-generation", &records).is_none(), "代号不等（常驻中途换代 / 重启后旧产物）");
    assert!(carried_edges_for(Some(&carried), generation, &records[..1]).is_none(), "回执覆盖的构件比本根记录多（局部发布后的整根形状）→ 现算");
    let mut more = records.clone();
    more.push(room_record(RefNo::new(24383, 12), 700., 800.));
    assert!(carried_edges_for(Some(&carried), generation, &more).is_none(), "本根记录比回执覆盖的多（嵌套根共享记录）→ 现算，否则没动的构件的边会被删而不补");
}

/// B/T4：`room_stage` 对带边的回执只渲染（`Carried`），渲出的语句与现算（`Recomputed`）**逐字相同**；
#[test]
fn room_stage_renders_carried_edges_and_recomputes_when_a_gate_fails() {
    use crate::room::model::{RoomInput, carry_root_edges};
    let dir = tempfile::tempdir().unwrap();
    let calculator = room_calculator(dir.path());
    let records = vec![room_record(ROOM_ROOT_A, 100., 200.), room_record(RefNo::new(24383, 11), 600., 700.),];
    let edges = calculator.calculate_for_root(&records).unwrap();
    let carried = carry_root_edges(calculator.resident_generation(), records.iter().map(RoomInput::element), edges);
    let share = |room: Option<crate::model::memory_store::CarriedRoomEdges>| {
        let mut receipt = test_receipt(ROOM_ROOT_A, records.len()).1;
        receipt.room = room;
        RootShare { other_placements: Vec::new(), root: ROOM_ROOT_A, records: records.clone(), receipt: Some(receipt), point_sets: None, lines: None, }
    };
    let carried_share = [share(Some(carried.clone()))];
    let (with, failed) = room_stage(&carried_share, Some(&calculator));
    assert!(failed.is_empty());
    assert_eq!(with[0].room_source, RoomEdgeSource::Carried);
    let bare_share = [share(None)];
    let (without, failed) = room_stage(&bare_share, Some(&calculator));
    assert!(failed.is_empty());
    assert_eq!(without[0].room_source, RoomEdgeSource::Recomputed);
    assert_eq!(with[0].room_statements, without[0].room_statements, "带来的边渲出的语句与现算逐字相同（ADR-010 §9 的前提）");
    assert_eq!(with[0].room_edges, without[0].room_edges);
    assert!(with[0].room_statements.contains("INSERT RELATION INTO room_relate"), "{}", with[0].room_statements);
    let mut stale = carried.clone();
    stale.generation = "another-generation".into();
    let stale_share = [share(Some(stale))];
    let (stale, _) = room_stage(&stale_share, Some(&calculator));
    assert_eq!(stale[0].room_source, RoomEdgeSource::Recomputed, "代号不等 → 现算");
    let mut partial = carried.clone();
    partial.elements.pop();
    let partial_share = [share(Some(partial))];
    let (partial, _) = room_stage(&partial_share, Some(&calculator));
    assert_eq!(partial[0].room_source, RoomEdgeSource::Recomputed, "构件集不等 → 现算");
    let no_calculator = [share(Some(carried))];
    let (none, _) = room_stage(&no_calculator, None);
    assert_eq!(none[0].room_source, RoomEdgeSource::NotComputed);
    assert!(none[0].room_statements.is_empty());
}

/// b5ee01dfa 把 `room_stage` 改成按根并行：同一组输入，并行与逐根串行算出的每根语句、边数、来源与根序逐字相同。
#[test]
fn room_stage_in_parallel_matches_a_serial_pass_root_by_root() {
    let dir = tempfile::tempdir().unwrap();
    let calculator = room_calculator(dir.path());
    let shares: Vec<RootShare> = (0..48u32)
        .map(|i| {
            let root = RefNo::new(24383, 1000 + i * 10);
            let records = (0..(1 + i % 4))
                .map(|j| {
                    let lo = ((i * 37 + j * 113) % 2300) as f32 - 400.;
                    room_record(RefNo::new(24383, 1000 + i * 10 + j + 1), lo, lo + 50.)
                })
                .collect::<Vec<_>>();
            RootShare { other_placements: Vec::new(), root, records, receipt: None, point_sets: None, lines: None }
        })
        .collect();
    let (parallel, parallel_failed) = room_stage(&shares, Some(&calculator));
    let mut serial = Vec::new();
    let mut serial_failed = Vec::new();
    for share in &shares {
        match room_stage_one(share, Some(&calculator)) {
            Ok(live) => serial.push(live),
            Err(failure) => serial_failed.push(failure),
        }
    }
    assert_eq!(parallel_failed, serial_failed, "算不出来的根（跨面板却没 .mesh）及其次序与串行一致");
    assert_eq!(parallel.len(), serial.len());
    assert!(
        !serial_failed.is_empty() && serial.iter().any(|s| s.room_edges > 0) && serial.iter().any(|s| s.room_edges == 0),
        "夹具前提：成功在房间里、成功不在房间里、算不出来三种根都有"
    );
    for (p, s) in parallel.iter().zip(&serial) {
        assert_eq!(p.share.root, s.share.root, "根序与串行一致");
        assert_eq!(p.room_statements, s.room_statements, "根 {}", s.share.root);
        assert_eq!(p.room_edges, s.room_edges);
        assert_eq!(p.room_source, s.room_source);
    }
}

/// 空 kv-mem 不预建 `pe` / `gen_root` / 属性表也必须能接住一根完整发布：
#[tokio::test]
async fn empty_kv_mem_publishes_an_indoor_root_without_attribute_ingestion() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let db = surreal_mem().await;
    let store = room_store(vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)])]);
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&rooms),
    )
    .await.expect("publish into empty kv-mem");
    assert!(batched.failed.is_empty(), "{:?}", batched.failed);
    assert_eq!(count(&db, "pe").await, 0, "read-through must not ingest attributes");
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()]);
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "ready");
    let ack = store.publication_ack(ProjectionScope::Current, ROOM_ROOT_A).expect("complete publication ACK");
    assert_eq!(ack.source_sesno, 42);
    assert_eq!(ack.geometry_count, 1);
    assert!(ack.room_membership);
    // 代号是计算输入摘要，不是夹具的文件 composite（"rooms-fixture"）——ADR-073 D12。
    assert_eq!(ack.room_generation.as_deref(), Some(rooms.resident_generation()));
    assert_ne!(ack.room_generation.as_deref(), Some("rooms-fixture"));
    assert_eq!(ack.medium, PersistMedium::Mem);
}

/// ADR-073 D9 / 源码钉 14 (a)，`mem://` 真测：在册却没几何的面板 R3 **不阻断**——计算器照冻、根照常落库、
/// `ensure_complete()` 拦成「room calculator unavailable」。
#[tokio::test]
async fn a_registered_panel_without_geometry_keeps_its_old_edges_and_blocks_no_root() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator_with(dir.path(), 0., Some(BARE_PANEL_R3));
    assert_eq!(rooms.missing_panels(), &[refno_from_e3d(BARE_PANEL_R3)], "夹具前提：R3 在册、没几何");
    let db = surreal_mem().await;
    db.query(
        "INSERT RELATION INTO room_relate [{ id: room_relate:24383_700_24383_10, \
         in: pe:24383_700, out: pe:24383_10, room_num: 'R3', inside_count: 8, center_dist: 0.0 }];",
    )
    .await.expect("seed stale R3 edge").check().expect("seed statement");
    let store = room_store(vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)])]);
    let batched = persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&rooms),
    )
    .await.expect("publish with a bare registered panel");
    assert!(batched.failed.is_empty(), "缺几何的面板不判死任何根: {:?}", batched.failed);
    assert_eq!(batched.room_edges, 1, "R1 的那条新边照写");
    assert_eq!(
        room_edges(&db).await,
        vec!["pe:24383_500->pe:24383_10".to_string(), "pe:24383_700->pe:24383_10".to_string(),],
        "新边写了、指向 R3 的存量边留着（陈旧可恢复，抹平不可）"
    );
    assert_eq!(publication_status_of(&store, ROOM_ROOT_A).await, "ready");
}

/// ADR-073 D13 / 源码钉 18 (e)，`mem://` 真测：面板搬了家（R1 的盒子沿 x 平移 2000）→ 用**新**计算器对
#[tokio::test]
async fn moving_a_panel_updates_the_other_roots_edges_through_the_library_recompute() {
    let dir = tempfile::tempdir().unwrap();
    let before_move = room_calculator_with(dir.path(), 0., None);
    let db = surreal_mem().await;
    let store = room_store(vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)])]);
    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&before_move),
    )
    .await.expect("seed A inside R1");
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()]);

    // 面板搬走：R1 现在占 x 2000–3000，A（x 100–200）不在里面了。
    let after_move = room_calculator_with(dir.path(), 2000., None);
    assert_ne!(before_move.resident_generation(), after_move.resident_generation(), "面板几何变了 = 房间代号变了（D12）");
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &after_move,
        None,
        RootScope::All,
    )
    .await.expect("recompute after the panel moved");
    assert_eq!((report.recomputed, report.room_edges, report.failed.len()), (1, 0, 0), "{report:?}");
    assert!(room_edges(&db).await.is_empty(), "A 不再在任何面板里，它的旧边随重算删掉");
    assert_eq!(
        store.publication_ack(ProjectionScope::Current, ROOM_ROOT_A).expect("ACK stays").room_generation.as_deref(),
        Some(after_move.resident_generation())
    );
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1, "整库房间重算不动模型行");
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &before_move,
        None,
        RootScope::All,
    )
    .await.expect("recompute after the panel moved back");
    assert_eq!((report.recomputed, report.room_edges), (1, 1), "{report:?}");
    assert_eq!(room_edges(&db).await, vec!["pe:24383_500->pe:24383_10".to_string()]);
}

#[tokio::test]
async fn recomputing_a_librarys_room_edges_reuses_the_per_root_rendering_and_refreshes_acks() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let db = surreal_mem().await;
    let store = room_store(vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)])]);
    persist_roots_batched(PersistTarget::new(&db, PersistMedium::Mem), &store, BATCH_DBNUM, &[ROOM_ROOT_A], Some(&rooms))
    .await.expect("seed the library through the per-root path");
    let before = room_edges(&db).await;
    assert_eq!(before, vec!["pe:24383_500->pe:24383_10".to_string()]);
    let mut stale = store.publication_ack(ProjectionScope::Current, ROOM_ROOT_A).expect("seeded ACK");
    stale.room_generation = Some("old-generation".into());
    assert!(store.record_publication_ack(ProjectionScope::Current, ROOM_ROOT_A, stale));
    store.commit(ProjectionScope::Current, vec![root_commit(ROOM_ROOT_B, vec![room_record(ROOM_ROOT_B, f32::NAN, 200.)])]);
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &store,
        BATCH_DBNUM,
        &rooms,
        Some(&[ROOM_ROOT_A, ROOM_ROOT_B]),
        RootScope::All,
    )
    .await.expect("recompute the library's room edges");
    assert_eq!((report.roots, report.recomputed, report.room_edges), (2, 1, 1), "{report:?}");
    assert_eq!((report.projected_roots, report.durable_roots, report.durable_records), (2, 0, 0), "投影里有回执的根不回读库: {report:?}");
    assert_eq!(
        report.covered_roots,
        vec![ROOM_ROOT_A, ROOM_ROOT_B],
        "覆盖到的根 = 投影里有回执的根（含算不出的那根），按 refno 序——调用方拿它对 DbSet@T 自证覆盖面"
    );
    assert_eq!(report.failed.len(), 1, "{report:?}");
    assert_eq!(report.failed[0].0, ROOM_ROOT_B);
    assert!(report.failed[0].1.contains("could not be recomputed"), "{}", report.failed[0].1);
    assert_eq!((report.commits, report.acks_refreshed), (1, 1), "{report:?}");
    assert_eq!(room_edges(&db).await, before, "整库重算 == 逐根落库，逐边相等");
    let ack = store.publication_ack(ProjectionScope::Current, ROOM_ROOT_A).expect("ACK stays");
    assert_eq!(ack.room_generation.as_deref(), Some(rooms.resident_generation()), "ACK 的房间代号对齐到本台计算器");
    assert!(store.publication_ack(ProjectionScope::Current, ROOM_ROOT_B).is_none(), "算不出的根没有 ACK 可对齐");
}

/// 重算点名 `DbSet@T = [A]` → A 的几何从 `inst_relate` 读回、用新计算器算：旧边删掉、模型行不动；搬回来
#[tokio::test]
async fn a_root_outside_the_projection_gets_its_room_edges_recomputed_from_the_durable_rows() {
    let dir = tempfile::tempdir().unwrap();
    let before_move = room_calculator_with(dir.path(), 0., None);
    let db = surreal_mem().await;
    let seeded = room_store(vec![root_commit(ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)])]);
    persist_roots_batched(
        PersistTarget::new(&db, PersistMedium::Mem),
        &seeded,
        BATCH_DBNUM,
        &[ROOM_ROOT_A],
        Some(&before_move),
    )
    .await.expect("seed A inside R1 through the per-root path");
    let before = room_edges(&db).await;
    assert_eq!(before, vec!["pe:24383_500->pe:24383_10".to_string()]);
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
    .await.expect("recompute A from its durable rows");
    assert_eq!((report.projected_roots, report.durable_roots, report.durable_records), (0, 1, 1), "{report:?}");
    assert_eq!(
        (report.roots, report.recomputed, report.room_edges, report.failed.len(), report.acks_refreshed),
        (1, 1, 0, 0, 0),
        "回读的根算了、边为空、没有 ACK 可对齐: {report:?}"
    );
    assert_eq!(report.covered_roots, vec![ROOM_ROOT_A]);
    assert!(room_edges(&db).await.is_empty(), "A 不再在任何面板里，它的旧边随回读重算删掉");
    assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1, "回读重算不动模型行");
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &empty,
        BATCH_DBNUM,
        &before_move,
        Some(&[ROOM_ROOT_A]),
        RootScope::All,
    )
    .await.expect("recompute A after the panel moved back");
    assert_eq!((report.durable_roots, report.recomputed, report.room_edges), (1, 1, 1), "{report:?}");
    assert_eq!(room_edges(&db).await, before, "整库重算（回读库）== 逐根落库，逐边相等");
    let report = recompute_dbnum_room_edges(
        PersistTarget::new(&db, PersistMedium::Mem),
        &empty,
        BATCH_DBNUM,
        &before_move,
        Some(&[ROOM_ROOT_B, ROOM_ROOT_A, RefNo::new(24384, 10)]),
        RootScope::All,
    )
    .await.expect("recompute with an ungenerated root named");
    assert_eq!(report.covered_roots, vec![ROOM_ROOT_A, ROOM_ROOT_B], "按 refno 序、只认本库: {report:?}");
    assert_eq!(
        (report.durable_roots, report.durable_records, report.recomputed, report.room_edges),
        (2, 1, 1, 1),
        "{report:?}"
    );
    assert_eq!(room_edges(&db).await, before);
}

#[tokio::test]
async fn a_late_publication_cannot_restore_geometry_after_a_tombstone() {
    use crate::model::memory_store::RemovalAuthority;

    let scope = ProjectionScope::Current;
    let roots = [ROOM_ROOT_A];
    for deletion_first in [false, true] {
        let db = surreal_mem().await;
        let target = PersistTarget::new(&db, PersistMedium::Mem);
        let store = room_store(vec![root_commit(
            ROOM_ROOT_A,
            vec![room_record(ROOM_ROOT_A, 100., 200.)],
        )]);
        persist_root_on(target, &store, ROOM_ROOT_A).await.unwrap();
        assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 1);

        let lock = store.publication_lock(BATCH_DBNUM);
        let remove = async {
            let _guard = lock.write().await;
            db.query(render_spooled_scope_deletion(ROOM_ROOT_A, &roots, &[]))
                .await.unwrap().check().unwrap();
            store.retire_roots(&RemovalAuthority::for_tests(), scope, &roots, &[]);
        };
        let write = persist_roots_batched_unacked(target, &store, BATCH_DBNUM, &roots, None);
        tokio::pin!(remove, write);
        let result = if deletion_first {
            assert!(futures::poll!(&mut remove).is_pending());
            assert!(lock.try_read().is_err());
            assert!(futures::poll!(&mut write).is_pending());
            remove.await;
            write.await.unwrap()
        } else {
            assert!(futures::poll!(&mut write).is_pending());
            assert!(lock.try_write().is_err());
            assert!(lock.try_read().is_ok());
            assert!(store.publication_lock(BATCH_DBNUM + 1).try_write().is_ok());
            assert!(futures::poll!(&mut remove).is_pending());
            let written = write.await.unwrap();
            assert_eq!(written.acknowledged.len(), 1);
            remove.await;
            written
        };
        assert!(result.failures.is_empty());
        for candidate in result.acknowledged {
            assert!(!store.record_publication_ack(scope, candidate.root, candidate.ack));
        }
        assert!(store.receipt(scope, ROOM_ROOT_A).is_none());
        assert!(store.publication_ack(scope, ROOM_ROOT_A).is_none());
        assert_eq!(count_record(&db, "inst_relate", "24383_10").await, 0);
    }
}

#[tokio::test]
async fn evicted_room_roots_are_cold_read_even_after_inventory() {
    use crate::room::edge_recompute::recompute_room_roots;

    let dir = tempfile::tempdir().unwrap();
    let before = room_calculator_with(dir.path(), 0., None);
    let after = room_calculator_with(dir.path(), 2000., None);
    for timing in ["before", "between", "resident"] {
        let db = surreal_mem().await;
        let target = PersistTarget::new(&db, PersistMedium::Mem);
        let scope = ProjectionScope::Current;
        let store = room_store(vec![root_commit(
            ROOM_ROOT_A, vec![room_record(ROOM_ROOT_A, 100., 200.)],
        )]);
        persist_roots_batched(target, &store, BATCH_DBNUM, &[ROOM_ROOT_A], Some(&before))
            .await.unwrap();
        assert_eq!(room_edges(&db).await.len(), 1);
        // 内存库模拟已持久化的回执，允许容量策略逐出 A。B 是真正的空根。
        let mut ack = store.publication_ack(scope, ROOM_ROOT_A).unwrap();
        ack.medium = PersistMedium::RocksDb;
        assert!(store.record_publication_ack(scope, ROOM_ROOT_A, ack));
        store.note_room_generation_stamped(BATCH_DBNUM, Some(before.resident_generation()));
        store.commit(scope, vec![root_commit(ROOM_ROOT_B, vec![])]);
        if timing == "before" {
            assert_eq!(store.enforce_root_limit(1, true).evicted, 1);
        }
        let report = if timing == "between" {
            let roots = store.receipted_roots(scope, BATCH_DBNUM);
            assert!(roots.contains(&ROOM_ROOT_A));
            assert_eq!(store.enforce_root_limit(1, true).evicted, 1);
            recompute_room_roots(target, &store, BATCH_DBNUM, &after, roots, "", true).await
        } else {
            recompute_dbnum_room_edges(
                target, &store, BATCH_DBNUM, &after,
                Some(&[ROOM_ROOT_A, ROOM_ROOT_B]), RootScope::All,
            ).await
        }.unwrap();
        assert!(report.failed.is_empty(), "{timing}: {report:?}");
        assert_eq!(report.covered_roots, vec![ROOM_ROOT_A, ROOM_ROOT_B]);
        assert_eq!(report.recomputed, 1, "{timing}");
        assert_eq!(report.durable_roots, usize::from(timing != "resident"));
        assert_eq!(report.acks_refreshed, usize::from(timing == "resident"));
        assert!(room_edges(&db).await.is_empty(), "{timing}");
    }
}

#[tokio::test]
async fn publishing_a_shared_source_uses_all_current_placements_without_changing_claims() {
    let dir = tempfile::tempdir().unwrap();
    let rooms = room_calculator(dir.path());
    let shared = RefNo::new(24383, 31);
    for roots in [[ROOM_ROOT_A, ROOM_ROOT_B], [ROOM_ROOT_B, ROOM_ROOT_A]] {
        let db = surreal_mem().await;
        let mut left = room_record(shared, 100., 200.);
        let mut right = room_record(shared, 1200., 1300.);
        left.record_id = "24383_311".into();
        right.record_id = "24383_312".into();
        left.ancestors = vec![packed_refno(shared), packed_refno(ROOM_ROOT_A)];
        right.ancestors = vec![packed_refno(shared), packed_refno(ROOM_ROOT_B)];
        let store = room_store(vec![root_commit(ROOM_ROOT_A, vec![left]), root_commit(ROOM_ROOT_B, vec![right])]);
        for root in roots {
            let rows = store.records_of_root(ProjectionScope::Current, root);
            assert_eq!(rows.len(),1);
            assert_eq!(store.other_room_placements(&rows).len(),1);
            let result = persist_roots_batched(PersistTarget::new(&db,PersistMedium::Mem), &store,
                BATCH_DBNUM, &[root], Some(&rooms)).await.unwrap();
            assert!(result.failed.is_empty(),"{:?}",result.failed);
            assert_eq!(room_edges(&db).await,vec!["pe:24383_500->pe:24383_31","pe:24383_600->pe:24383_31"]);
        }
    }
}

#[tokio::test]
async fn incomplete_shared_placement_preserves_edges_and_the_previous_ack() {
    let dir = tempfile::tempdir().unwrap();
    let before = room_calculator(dir.path());
    let after = room_calculator_with(dir.path(), 2000., None);
    let db = surreal_mem().await;
    let target = PersistTarget::new(&db, PersistMedium::Mem);
    let scope = ProjectionScope::Current;
    let shared = RefNo::new(24383, 31);
    let mut left = room_record(shared, 100., 200.);
    left.ancestors = vec![packed_refno(shared), packed_refno(ROOM_ROOT_A)];
    let store = room_store(vec![root_commit(ROOM_ROOT_A, vec![left])]);
    persist_roots_batched(target, &store, BATCH_DBNUM, &[ROOM_ROOT_A], Some(&before))
        .await.unwrap();
    let original = room_edges(&db).await;
    assert_eq!(original.len(), 1);
    let mut ack = store.publication_ack(scope, ROOM_ROOT_A).unwrap();
    ack.room_generation = Some("previous".into());
    assert!(store.record_publication_ack(scope, ROOM_ROOT_A, ack));

    let mut right = room_record(shared, f32::NAN, 1300.);
    right.record_id = "24383_312".into();
    right.ancestors = vec![packed_refno(shared), packed_refno(ROOM_ROOT_B)];
    store.commit(scope, vec![root_commit(ROOM_ROOT_B, vec![right])]);
    let report = recompute_dbnum_room_edges(
        target, &store, BATCH_DBNUM, &after, None, RootScope::All,
    ).await.unwrap();
    assert_eq!(report.failed.len(), 2, "{report:?}");
    assert_eq!((report.recomputed, report.commits, report.acks_refreshed), (0, 0, 0));
    assert_eq!(room_edges(&db).await, original);
    let ack = store.publication_ack(scope, ROOM_ROOT_A).unwrap();
    assert_eq!(ack.room_generation.as_deref(), Some("previous"));
}
