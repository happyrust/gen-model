use super::transfer::Connection;
use crate::db_access::{self, Auth, DbTarget};
use crate::surreal_cbor::{Cbor, RpcReply, parse_literal};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

async fn sql(t: &DbTarget, query: &str) -> Cbor {
    let reply = db_access::rpc(t, &Auth::Root, query, vec![], Duration::from_secs(30))
        .await
        .unwrap();
    let RpcReply::Statements(mut stmts) = reply else {
        panic!("临时库语句解析失败: {reply:?}")
    };
    assert!(
        stmts.iter().all(|s| s.ok),
        "临时库语句失败: {:?}",
        stmts.iter().find(|s| !s.ok).map(|s| &s.result)
    );
    stmts.pop().unwrap().result
}

/// 旧库目录里的表名。
///
/// 「有行、没有表定义」的表不会出现在这里：这正是回滚事务破坏表目录后的症状。
async fn table_names(t: &DbTarget) -> Vec<String> {
    let reply = db_access::rpc(
        t,
        &Auth::Root,
        "INFO FOR DB STRUCTURE;",
        vec![],
        Duration::from_secs(30),
    )
    .await
    .unwrap();
    let RpcReply::Statements(stmts) = reply else {
        panic!("结构解析失败")
    };
    let mut names: Vec<String> = Vec::new();
    for st in &stmts {
        if let Cbor::Map(m) = &st.result
            && let Some(Cbor::Array(a)) = m
                .iter()
                .find(|(k, _)| matches!(k, Cbor::Text(t) if t == "tables"))
                .map(|(_, v)| v)
        {
            for t in a {
                if let Some(Cbor::Text(n)) = super::project::field(t, "name") {
                    names.push(n.clone());
                }
            }
        }
    }
    names.sort();
    names
}

const OLD_QUERY: &str = r#"SELECT in AS refno, in.old_pe AS old_refno, in.owner AS owner,
    generic, aabb.d AS world_aabb, world_trans.d AS world_trans, out.ptset.d.pt AS pts,
    IF booled_id != none { [{ "geo_hash": booled_id }] } ELSE {
        (SELECT (transform ?? trans.d) AS transform, record::id(out) AS geo_hash
        FROM out->geo_relate WHERE visible && out.meshed && (transform ?? trans.d) != none && geo_type='Pos')
    } AS insts, booled_id != none AS has_neg, dt AS date
    FROM inst_relate:8000_20,inst_relate:8000_21 WHERE aabb.d != none ORDER BY refno;"#;

#[tokio::test]
#[ignore = "需要专用 SurrealDB 测试实例"]
async fn independent_databases_cancel_rollback_retry_and_read_old_schema() {
    let addr = std::env::var("AIOS_LEGACY_TEST_DB").unwrap();
    assert!(
        addr.parse::<std::net::SocketAddr>()
            .unwrap()
            .ip()
            .is_loopback()
    );
    let mut nonce = [0; 16];
    getrandom::getrandom(&mut nonce).unwrap();
    let ns = format!("legacy_test_{:032x}", u128::from_le_bytes(nonce));
    let root = std::env::temp_dir().join(&ns);
    std::fs::create_dir(&root).unwrap();
    let target = |name: &str, user: String, password: String| {
        DbTarget::external(
            addr.clone(),
            crate::proto::DbMigrationConnect {
                host: String::new(),
                port: 0,
                ns: ns.clone(),
                db: name.to_owned(),
                user,
                password,
            },
        )
    };
    let admin = |name: &str| {
        target(
            name,
            std::env::var("AIOS_LEGACY_TEST_USER").unwrap(),
            std::env::var("AIOS_LEGACY_TEST_PASS").unwrap(),
        )
    };
    let dst = admin("old");
    let pass = crate::token::Token::generate().unwrap();
    sql(
        &dst,
        &format!(
            "DEFINE USER importer ON DB PASSWORD '{}' ROLES OWNER;",
            pass.expose()
        ),
    )
    .await;
    let (backend_port, listener) = test_status(&root).await;
    let c = Connection {
        backend_port,
        source: admin("new"),
        target: target("old", "importer".into(), pass.expose().into()),
    };
    sql(
        &dst,
        "CREATE pe:old SET noun='BRAN'; CREATE BRAN:old; CREATE aabb:old;
        CREATE legacy_export_cursor:7997 SET pe=99,inst_relate=99;
        RELATE pe:a->room_relate:old->pe:old SET room_num='previous';
        RELATE pe:old->review_link:keep->review_tasks:manual;
        ",
    )
    .await;
    assert!(c.manifest(&root, None).await.is_err());
    sql(&c.source,r#"CREATE pe:8000_20 SET dbnum=7997,sesno=51,owner=pe:8000_1,refno=BRAN:8000_20,noun='BRAN';
        CREATE BRAN:8000_20 SET DIAMETER=100, MATERIAL='CS';
        CREATE pe:8000_21 SET dbnum=7997,sesno=51,owner=pe:8000_1;
        CREATE pe:['8000_20',40] SET noun='BRAN';
        CREATE his_pe:8000_20 SET refnos=[pe:['8000_20',40]];
        CREATE inst_info:8000_20 SET noun='BRAN', dbnum=7997, model_sesno=42;
        CREATE inst_info:manual SET ptset=ptset:original;
        CREATE pe_ptset:8000_20 SET ptset={'10':{pt:[4,5,6]},'2':{pt:[1,2,3]}};
        CREATE aabb:mesh_a SET d={mins:[0,0,0],maxs:[1,1,1]};
        CREATE inst_geo:mesh_a SET meshed=true,visible=true,aabb=aabb:mesh_a;
        RELATE inst_info:8000_20->geo_relate:edge->inst_geo:mesh_a SET visible=true,geo_type='Pos',transform={translation:[0,0,0]};
        INSERT INTO inst_relate [
            {id:inst_relate:8000_20,in:pe:8000_20,generic:'BRAN',dbnum:7997,model_sesno:42,booled_id:'None',
            aabb_d:{mins:[0,0,0],maxs:[1,2,3]},world_trans_d:{translation:[1,2,3],rotation:[0,0,0,1],scale:[1,1,1]}},
            {id:inst_relate:8000_21,in:pe:8000_21,generic:'EQUI',dbnum:7997,model_sesno:41,booled_id:'baked',
            aabb_d:{mins:[1,1,1],maxs:[4,5,6]},world_trans_d:{translation:[3,4,5],rotation:[0,0,0,1],scale:[1,1,1]}}
        ];
        INSERT RELATION INTO tubi_relate [{id:tubi_relate:[pe:8000_20,0], in:pe:8000_20,out:inst_geo:mesh_a,
            leave:pe:8000_20,arrive:pe:8000_21,route_ordinal:3,dbnum:7997,model_sesno:17,
            aabb_d:{mins:[0,0,0],maxs:[1,2,3]},world_trans_d:{translation:[1,2,3],rotation:[0,0,0,1],scale:[1,1,1]}}];
        RELATE pe:8000_500->room_relate:best->pe:8000_20 SET room_num='1RX-R420',inside_count=8,center_dist=12.5,overlap_fraction=0.75;
        RELATE pe:8000_501->room_relate:other->pe:8000_20 SET room_num='other',inside_count=8,center_dist=1,overlap_fraction=0.4;
        FOR $i IN 1..=201 { CREATE type::thing('EQUI',$i) SET idx=$i; };
        CREATE pe:8000_2 SET dbnum=7997,sesno=51,owner=pe:8000_1,refno=USER:8000_1,noun='USER';
        CREATE pe:8000_3 SET dbnum=7997,sesno=51,owner=pe:8000_1,refno=TEAM:8000_1,noun='TEAM';
        CREATE pe:8000_4 SET dbnum=7997,sesno=51,owner=pe:8000_1,refno=DBMETA:8000_1,noun='DBMETA';
        CREATE pe:8000_5 SET dbnum=7997,sesno=51,owner=pe:8000_1,refno=DBMDAT:8000_1,noun='DBMDAT';
        CREATE MDB:8000_1 SET NAME='/MHULLFWD', TYPE='MDB', CURD=[pe:8000_500], REFNO=pe:8000_1;
        CREATE USER:8000_1 SET NAME='STRUADMIN', TYPE='USER', REFNO=pe:8000_2;
        CREATE TEAM:8000_1 SET NAME='*CMNTSOUTFIT', TYPE='TEAM', REFNO=pe:8000_3;
        CREATE DBMETA:8000_1 SET NAME='/*METABLOB HASH', TYPE='DBMETA', REFNO=pe:8000_4;
        CREATE DBMDAT:8000_1 SET DBMEXT='DBBLBX', TYPE='DBMDAT', REFNO=pe:8000_5;"#).await;
    assert!(
        c.manifest(&root, None).await.is_err(),
        "非空库没有完成证据不得覆盖"
    );
    complete_source(&c).await;
    sql(&c.source,"CREATE pe:8000_500 SET dbnum=7997; CREATE pe:8000_501 SET dbnum=7997; CREATE pe:8000_1 SET dbnum=7997; RELATE pe:8000_20->ref_rev:one->pe:8000_1; CREATE pe_ptset:8000_21 SET ptset={'2':{pt:[3,4,5]}};").await;
    let snapshot = "SELECT * FROM pe, BRAN, EQUI, room_relate, inst_relate, inst_info, geo_relate, tubi_relate, aabb, trans, legacy_export_cursor, review_link, MDB, USER, TEAM, DBMETA, DBMDAT ORDER BY id;";
    let source = sql(&c.source, snapshot).await;
    let original = sql(&dst, snapshot).await;
    let cancel = AtomicBool::new(false);
    sql(
        &c.source,
        "UPDATE dbnum_write_state:7997 SET status='writing';",
    )
    .await;
    assert!(c.manifest(&root, None).await.is_err());
    complete_source(&c).await;
    let plan = c.manifest(&root, None).await.unwrap();
    let mut report = pending(&plan);
    let outcome = c
        .run(
            &root,
            &stage_name(),
            &plan,
            &mut report,
            &cancel,
            |rows, _| {
                if rows
                    .tables
                    .iter()
                    .any(|t| t.name == "EQUI" && t.staged == 200)
                {
                    cancel.store(true, Ordering::Release);
                }
                Ok(())
            },
        )
        .await;
    assert_eq!(outcome, Err("已取消旧库导出"));
    assert_eq!(sql(&dst, snapshot).await, original);
    cancel.store(false, Ordering::Release);
    sql(&dst, "CREATE pe:late;").await;
    let mut retry = pending(&plan);
    assert_eq!(
        c.run(&root, &stage_name(), &plan, &mut retry, &cancel, |_, _| Ok(
            ()
        ))
        .await,
        Err("新旧库清单、数据或完成证据已变，请重新预览")
    );
    sql(&dst, "DELETE pe:late;").await;
    assert_eq!(sql(&dst, snapshot).await, original);
    let run = async || {
        let plan = c.manifest(&root, None).await.unwrap();
        let mut report = pending(&plan);
        c.run(&root, &stage_name(), &plan, &mut report, &cancel, |_, _| {
            Ok(())
        })
        .await
    };
    assert_eq!(run().await, Err("存在清理范围外的图关系，事务已回滚"));
    assert_eq!(sql(&dst, snapshot).await, original);
    sql(&dst, "DELETE review_link:keep;").await;
    // 旧库里 EQUI 可能已经有定义（导入前补齐的），有定义就不能再 DEFINE。
    if !table_names(&dst).await.iter().any(|n| n == "EQUI") {
        sql(&dst, "DEFINE TABLE EQUI SCHEMALESS;").await;
    }
    sql(&dst, "DEFINE INDEX duplicate ON EQUI FIELDS idx UNIQUE;").await;
    sql(&c.source, "UPDATE EQUI:201 SET idx=1;").await;
    let pre = sql(&dst, snapshot).await;
    assert!(run().await.is_err());
    assert_eq!(sql(&dst, snapshot).await, pre);
    sql(&c.source, "UPDATE EQUI:201 SET idx=201;").await;
    // 回滚之后旧库的表目录必须完好。缺失的表定义在导入事务之外补齐，
    // 回滚就不会把表目录条目一起丢掉，旧库也不会留下「有行、无定义」的表：
    // 清单按目录工作，这种表会被当成不存在，重复全量必然对不上行数。
    let rolled_back = table_names(&dst).await;
    for table in ["MDB", "USER", "TEAM", "DBMETA", "DBMDAT"] {
        assert!(
            rolled_back.iter().any(|n| n == table),
            "{table} 回滚后仍应在旧库目录里"
        );
    }
    run().await.unwrap();
    // 全量之后五张 E3D 属性表必须既在目录里、也有行。
    let after = table_names(&dst).await;
    for table in ["MDB", "USER", "TEAM", "DBMETA", "DBMDAT"] {
        assert!(after.iter().any(|n| n == table), "{table} 应当在旧库目录里");
    }
    assert_eq!(sql(&c.source, snapshot).await, source);
    assert_eq!(sql(&c.source, OLD_QUERY).await, Cbor::Array(vec![]));
    let Cbor::Array(old) = sql(&dst, OLD_QUERY).await else {
        panic!("实例查询结果格式错误")
    };
    assert_eq!(old.len(), 2);
    for (i, mesh) in ["mesh_a", "baked"].iter().enumerate() {
        let Some(Cbor::Array(geos)) = super::project::field(&old[i], "insts") else {
            panic!("无几何")
        };
        assert_eq!(geos.len(), 1);
        assert_eq!(
            super::project::field(&geos[0], "geo_hash"),
            Some(&Cbor::Text((*mesh).into()))
        );
    }
    assert_eq!(
        super::project::field(&old[0], "pts"),
        Some(&parse_literal("[[1,2,3],[4,5,6]]").unwrap())
    );
    assert_eq!(
        super::project::field(&old[0], "old_refno"),
        Some(&parse_literal("pe:['8000_20',40]").unwrap())
    );
    assert_eq!(
        sql(&dst, "RETURN inst_info:manual.ptset;").await,
        parse_literal("ptset:original").unwrap()
    );
    assert_eq!(
        sql(&dst, "RETURN (SELECT * FROM pe:8000_20.refno)[0].DIAMETER;").await,
        Cbor::Int(100)
    );
    assert_eq!(sql(&dst,"RETURN (SELECT * FROM pe:8000_20<-room_relate WHERE out.deleted != true ORDER BY overlap_fraction DESC, inside_count DESC, center_dist ASC, room_num ASC LIMIT 1)[0].room_num;").await,Cbor::Text("1RX-R420".into()));
    assert_eq!(sql(&dst,"SELECT id FROM inst_relate,tubi_relate WHERE aabb.d != aabb_d OR world_trans.d != world_trans_d;").await,Cbor::Array(vec![]));
    assert_eq!(sql(&dst,"SELECT VALUE route_ordinal FROM array::flatten([pe:8000_20]->tubi_relate) WHERE leave.id != NONE AND aabb.d != NONE;").await,parse_literal("[3]").unwrap());
    // E3D 属性表必须随迁：旧读侧的树接口读 MDB，登录回退读 USER，
    // 且 pe.refno 指向这些表的行。少导一张，旧库就会留下悬空 refno。
    for table in ["MDB", "USER", "TEAM", "DBMETA", "DBMDAT"] {
        assert_eq!(
            sql(
                &dst,
                &format!("RETURN (SELECT count() AS n FROM ⟨{table}⟩ GROUP ALL)[0].n;")
            )
            .await,
            Cbor::Int(1),
            "{table} 应导出到旧库"
        );
    }
    assert_eq!(
        sql(
            &dst,
            "SELECT id FROM pe WHERE refno != NONE AND !record::exists(refno);"
        )
        .await,
        Cbor::Array(vec![]),
        "旧库不应有悬空的 pe.refno"
    );
    assert_eq!(
        sql(&dst, "RETURN (SELECT VALUE NAME FROM USER LIMIT 1)[0];").await,
        Cbor::Text("STRUADMIN".into())
    );
    assert_eq!(
        sql(&dst, "RETURN (SELECT VALUE CURD FROM MDB LIMIT 1)[0];").await,
        parse_literal("[pe:8000_500]").unwrap()
    );
    assert_eq!(sql(&dst,"RETURN [array::len((SELECT id FROM aabb)),array::len((SELECT id FROM trans)),array::len((SELECT id FROM EQUI)),aabb:mesh_a.d.maxs[2], legacy_export_cursor:7997.pe,legacy_export_cursor:7997.inst_relate,legacy_export_cursor:7997.tubi_relate];").await,parse_literal("[3,2,201,1,99,99,NONE]").unwrap());
    sql(&c.source, "CREATE aabb:old_tube SET d={mins:[0,0,0],maxs:[1,2,3]};
        CREATE trans:old_tube SET d={translation:[1,2,3],rotation:[0,0,0,1],scale:[1,1,1]};
        UPDATE tubi_relate SET aabb=aabb:old_tube, world_trans=trans:old_tube, aabb_d=NONE, world_trans_d=NONE;
        UPDATE inst_relate:8000_21 SET aabb=aabb:old_tube, world_trans=trans:old_tube;").await;
    run().await.unwrap();
    assert_eq!(sql(&dst,"SELECT VALUE [aabb.d.maxs[2],world_trans.d.translation[0],aabb_d.maxs[2],world_trans_d.translation[0]] FROM pe:8000_20->tubi_relate;").await,parse_literal("[[3,1,3,1]]").unwrap());
    assert_eq!(
        sql(&dst, "RETURN inst_relate:8000_21.aabb.d.maxs[2];").await,
        Cbor::Int(6)
    );
    assert_eq!(
        sql(
            &c.source,
            "SELECT VALUE id FROM tubi_relate WHERE aabb_d!=NONE OR world_trans_d!=NONE;"
        )
        .await,
        Cbor::Array(vec![])
    );
    let first = sql(&dst, snapshot).await;
    // 重复全量必须仍然成功：回滚过的旧库不能再出现「有行、无定义」的表。
    run().await.unwrap();
    assert_eq!(sql(&dst, snapshot).await, first);
    assert_eq!(
        sql(&dst, "SELECT VALUE id FROM pe:8000_20->ref_rev;").await,
        parse_literal("[ref_rev:one]").unwrap()
    );
    assert_eq!(
        sql(&dst, "RETURN inst_info:8000_21.ptset.d.pt;").await,
        parse_literal("[[3,4,5]]").unwrap()
    );
    sql(
        &c.source,
        "UPDATE inst_relate:8000_21 SET aabb_d.maxs[2]=99; DELETE pe_ptset:8000_20; DELETE pe_ptset:8000_21; DELETE EQUI:201;",
    )
    .await;
    run().await.unwrap();
    assert_eq!(
        sql(&dst, "SELECT id FROM EQUI:201;").await,
        Cbor::Array(vec![])
    );
    assert_eq!(
        sql(&dst, "SELECT id FROM inst_info:8000_21 WHERE ptset!=NONE;").await,
        Cbor::Array(vec![])
    );
    assert_eq!(
        sql(&dst, "RETURN inst_relate:8000_21.aabb.d.maxs[2];").await,
        Cbor::Int(99)
    );
    assert_eq!(
        sql(&dst, "SELECT id FROM inst_info:8000_20 WHERE ptset!=NONE;").await,
        Cbor::Array(vec![])
    );
    listener.abort();
    std::fs::remove_dir_all(root).unwrap();
}

/// 旧读侧启动时自己建两条唯一索引（`rs_surreal/index.rs`）：
/// `unique_pe_owner ON pe_owner COLUMNS in, out UNIQUE`、
/// `unique_room_relate ON room_relate COLUMNS in, out UNIQUE`。
/// 目标库带着这两条索引时，全量导出必须照样成功：导入不能被约束挡住，
/// 索引也不能被导出层抹掉，再来一次全量同样要过。
#[tokio::test]
#[ignore = "需要专用 SurrealDB 测试实例"]
async fn full_export_coexists_with_old_reader_unique_indexes() {
    let addr = std::env::var("AIOS_LEGACY_TEST_DB").unwrap();
    assert!(
        addr.parse::<std::net::SocketAddr>()
            .unwrap()
            .ip()
            .is_loopback()
    );
    let mut nonce = [0; 16];
    getrandom::getrandom(&mut nonce).unwrap();
    let ns = format!("legacy_idx_test_{:032x}", u128::from_le_bytes(nonce));
    let root = std::env::temp_dir().join(&ns);
    std::fs::create_dir(&root).unwrap();
    let target = |name: &str, user: String, password: String| {
        DbTarget::external(
            addr.clone(),
            crate::proto::DbMigrationConnect {
                host: String::new(),
                port: 0,
                ns: ns.clone(),
                db: name.to_owned(),
                user,
                password,
            },
        )
    };
    let admin = |name: &str| {
        target(
            name,
            std::env::var("AIOS_LEGACY_TEST_USER").unwrap(),
            std::env::var("AIOS_LEGACY_TEST_PASS").unwrap(),
        )
    };
    let dst = admin("old");
    let pass = crate::token::Token::generate().unwrap();
    sql(
        &dst,
        &format!(
            "DEFINE USER importer ON DB PASSWORD '{}' ROLES OWNER;",
            pass.expose()
        ),
    )
    .await;
    // 目标库预置旧读侧那两条唯一索引。表先定下来再挂索引：
    // 旧库这些表就是 ANY SCHEMALESS，只多两条唯一索引。
    sql(
        &dst,
        "DEFINE TABLE pe_owner TYPE ANY SCHEMALESS;
         DEFINE TABLE room_relate TYPE ANY SCHEMALESS;
         DEFINE INDEX unique_pe_owner ON TABLE pe_owner COLUMNS in, out UNIQUE;
         DEFINE INDEX unique_room_relate ON TABLE room_relate COLUMNS in, out UNIQUE;
         CREATE legacy_export_cursor:7997 SET pe=99;",
    )
    .await;
    let (backend_port, listener) = test_status(&root).await;
    let c = Connection {
        backend_port,
        source: admin("new"),
        target: target("old", "importer".into(), pass.expose().into()),
    };
    // 源库：两层构件树 + 两条 pe_owner 边 + 一条 room_relate。
    sql(
        &c.source,
        "CREATE pe:8000_1 SET dbnum=7997,sesno=51,noun='BRAN';
         CREATE pe:8000_2 SET dbnum=7997,sesno=51,owner=pe:8000_1,noun='BRAN';
         CREATE pe:8000_3 SET dbnum=7997,sesno=51,owner=pe:8000_2,noun='BRAN';
         INSERT RELATION INTO pe_owner [
            {id:pe_owner:[pe:8000_1,0],in:pe:8000_2,out:pe:8000_1},
            {id:pe_owner:[pe:8000_2,0],in:pe:8000_3,out:pe:8000_2}];
         RELATE pe:8000_3->room_relate:8000_1->pe:8000_2 SET room_num='1RX-R420';",
    )
    .await;
    complete_source(&c).await;
    let source_ids = sql(&c.source, "SELECT id FROM pe_owner ORDER BY id;").await;
    let source_rooms = sql(
        &c.source,
        "SELECT id, room_num FROM room_relate ORDER BY id;",
    )
    .await;
    assert!(
        matches!(&source_ids, Cbor::Array(a) if a.len() == 2),
        "{source_ids:?}"
    );
    assert!(
        matches!(&source_rooms, Cbor::Array(a) if a.len() == 1),
        "{source_rooms:?}"
    );
    let Cbor::Array(rooms) = &source_rooms else {
        unreachable!()
    };
    assert_eq!(
        super::project::field(&rooms[0], "room_num"),
        Some(&Cbor::Text("1RX-R420".into())),
        "源库的房间号"
    );
    let cancel = AtomicBool::new(false);
    let run = async || {
        let plan = c.manifest(&root, None).await.unwrap();
        let mut report = pending(&plan);
        c.run(&root, &stage_name(), &plan, &mut report, &cancel, |_, _| {
            Ok(())
        })
        .await
    };
    run().await.unwrap();
    // 边与房间号必须和源库一致。
    assert_eq!(
        sql(&dst, "SELECT id FROM pe_owner ORDER BY id;").await,
        source_ids
    );
    assert_eq!(
        sql(&dst, "SELECT id, room_num FROM room_relate ORDER BY id;").await,
        source_rooms
    );
    // 边遍历要给出边：旧读侧读的就是 `pe->inst_relate`、`<-room_relate` 这种形状。
    assert_eq!(
        sql(&dst, "SELECT VALUE id FROM pe:8000_3->pe_owner;").await,
        sql(&c.source, "SELECT VALUE id FROM pe:8000_3->pe_owner;").await
    );
    assert_eq!(
        sql(&dst, "SELECT VALUE id FROM pe:8000_2<-room_relate;").await,
        sql(&c.source, "SELECT VALUE id FROM pe:8000_2<-room_relate;").await
    );
    assert_eq!(
        sql(
            &dst,
            "RETURN [pe_owner:[pe:8000_1,0].in,pe_owner:[pe:8000_1,0].out];"
        )
        .await,
        parse_literal("[pe:8000_2,pe:8000_1]").unwrap()
    );
    // 旧读侧的索引必须还在：导出层既不能抹掉，也不能绕过。
    for (table, index) in [
        ("pe_owner", "unique_pe_owner"),
        ("room_relate", "unique_room_relate"),
    ] {
        let info = sql(&dst, &format!("INFO FOR TABLE {table};")).await;
        let Some(Cbor::Map(indexes)) = super::project::field(&info, "indexes") else {
            panic!("{table} 读不到索引信息")
        };
        assert!(
            indexes
                .iter()
                .any(|(k, _)| matches!(k, Cbor::Text(name) if name == index)),
            "{table} 的 {index} 索引不见了"
        );
    }
    // 再来一次全量：索引在场 + 目标库已有数据，必须照样成功且结果不变。
    run().await.unwrap();
    assert_eq!(
        sql(&dst, "SELECT id FROM pe_owner ORDER BY id;").await,
        source_ids
    );
    assert_eq!(
        sql(&dst, "SELECT id, room_num FROM room_relate ORDER BY id;").await,
        source_rooms
    );
    listener.abort();
    std::fs::remove_dir_all(root).unwrap();
}

// 合成状态只用于小型独立数据库用例；真实 AMS 对账不伪造完成证据。
async fn test_status(root: &std::path::Path) -> (u16, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    std::fs::create_dir_all(root.join("work/backend")).unwrap();
    std::fs::write(
        root.join("stack.toml"),
        "[backend]\nwork_dir='work/backend'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("work/backend/DbOption.toml"),
        "mdb_name='ALL'\nroom_enabled=true\n",
    )
    .unwrap();
    let l = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    (
        l.local_addr().unwrap().port(),
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = [0; 4096];
                let _ = s.read(&mut buf).await;
                let data=serde_json::json!({"mirror_scope":{"project":"new","mdb":"ALL","dbnums":[7997]},
                "data_face":"ingest","dbnums":[{"dbnum":7997,"initialized":true,"excluded":false,"blocked":false,
                "model_verdict":"in_sync","applied_sesno":51,"model_sesno":51,"model_chasing_roots":0,"model_dead_roots":0,
                "file_latest_sesno":70,"write_state":{"status":"finished"},"room_alignment":{"current":true,"resident_generation":"r1"}}]}).to_string();
                let _=s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",data.len(),data).as_bytes()).await;
            }
        }),
    )
}

async fn complete_source(c: &Connection) {
    sql(&c.source,&format!("UPSERT data_face_signature:current SET project='new',namespace='{}',data_face='ingest',schema_version=1;
        UPSERT dbnum_watermark:7997 SET dbnum=7997,db_type='DESI',applied_sesno=51,model_sesno=51,model_room_generation='r1';
        UPSERT dbnum_write_state:7997 SET dbnum=7997,status='finished',finished_at=time::now();",c.source.ns)).await;
}

fn pending(plan: &super::transfer::Manifest) -> super::Report {
    super::Report {
        schema: 1,
        agent_version: String::new(),
        job_id: 1,
        source: String::new(),
        target: String::new(),
        state: super::State::Running,
        trial: !plan.evidence.gaps.is_empty(),
        digest: plan.digest.clone(),
        commit: super::Commit::NotStarted,
        phase: super::Phase::Checking,
        verified: false,
        cleanup_pending: false,
        message: String::new(),
        tables: plan.tables.clone(),
    }
}

fn stage_name() -> String {
    let mut nonce = [0; 16];
    getrandom::getrandom(&mut nonce).unwrap();
    format!("legacy_stage_{:032x}", u128::from_le_bytes(nonce))
}

#[tokio::test]
#[ignore = "需要独立的本地 SurrealDB"]
async fn mirror_recovery_never_reimports_after_ack_or_cleanup_loss() {
    use crate::proto::{MirrorCommit, MirrorPhase};
    let addr = std::env::var("AIOS_LEGACY_TEST_DB").unwrap();
    assert!(
        addr.parse::<std::net::SocketAddr>()
            .unwrap()
            .ip()
            .is_loopback()
    );
    let ns = stage_name();
    let root = std::env::temp_dir().join(&ns);
    let (backend_port, listener) = test_status(&root).await;
    let endpoint = |name: &str, user: String, password: String| {
        DbTarget::external(
            addr.clone(),
            crate::proto::DbMigrationConnect {
                host: String::new(),
                port: 0,
                ns: ns.clone(),
                db: name.into(),
                user,
                password,
            },
        )
    };
    let admin = |name: &str| {
        endpoint(
            name,
            std::env::var("AIOS_LEGACY_TEST_USER").unwrap(),
            std::env::var("AIOS_LEGACY_TEST_PASS").unwrap(),
        )
    };
    let pass = crate::token::Token::generate().unwrap();
    let dst = admin("old");
    sql(&dst,&format!("DEFINE USER importer ON DB PASSWORD '{}' ROLES OWNER;CREATE pe:old;CREATE review_tasks:keep SET value=9;CREATE room_assignment_override:keep SET room_num='X';",pass.expose())).await;
    let c = Connection {
        source: admin("new"),
        target: endpoint("old", "importer".into(), pass.expose().into()),
        backend_port,
    };
    complete_source(&c).await;
    sql(&c.source, "CREATE pe:a SET dbnum=7997, value=1;").await;
    let cancel = AtomicBool::new(false);
    let plan = c.manifest(&root, None).await.unwrap();
    let mut r = pending(&plan);
    sql(&c.source, "UPDATE pe:a SET value=2;").await;
    assert!(
        c.run(&root, &stage_name(), &plan, &mut r, &cancel, |_, _| Ok(()))
            .await
            .is_err(),
        "同数量改值也必须让计划失效"
    );
    assert_eq!(
        sql(&dst, "RETURN record::exists(pe:old);").await,
        Cbor::Bool(true)
    );
    sql(
        &c.source,
        "UPDATE pe:a SET refno=BRAN:a; CREATE BRAN:other;",
    )
    .await;
    let plan = c.manifest(&root, None).await.unwrap();
    let mut r = pending(&plan);
    assert!(
        c.run(&root, &stage_name(), &plan, &mut r, &cancel, |_, _| Ok(()))
            .await
            .is_err()
    );
    assert_eq!(r.commit, MirrorCommit::RolledBack);
    assert_eq!(
        sql(&dst, "RETURN record::exists(pe:old);").await,
        Cbor::Bool(true)
    );
    sql(&c.source, "CREATE BRAN:a;").await;
    for stop in [MirrorPhase::Verifying, MirrorPhase::Cleanup] {
        let plan = c.manifest(&root, None).await.unwrap();
        let mut r = pending(&plan);
        let stage = stage_name();
        let mut sent = None;
        let result = c
            .run(&root, &stage, &plan, &mut r, &cancel, |x, _| {
                if x.phase == MirrorPhase::Committing {
                    sent = Some(x.clone());
                }
                if x.phase == stop {
                    return Err("模拟进程中断");
                }
                Ok(())
            })
            .await;
        assert!(result.is_err());
        assert!(r.cleanup_pending);
        assert_eq!(r.commit, MirrorCommit::Committed);
        if stop == MirrorPhase::Verifying {
            r = sent.unwrap();
            assert_eq!(r.commit, MirrorCommit::Unknown);
        }
        assert!(c.manifest(&root, None).await.is_err());
        assert!(c.recover(&root, "pe", &mut r, |_, _| Ok(())).await.is_err());
        let mut fake = r.clone();
        fake.digest = "foreign".into();
        assert!(
            c.recover(&root, &stage, &mut fake, |_, _| Ok(()))
                .await
                .is_err()
        );
        if stop == MirrorPhase::Cleanup {
            sql(&dst, "UPDATE pe:a SET value=3;").await;
        }
        c.recover(&root, &stage, &mut r, |_, _| Ok(()))
            .await
            .unwrap();
        assert_eq!(r.commit, MirrorCommit::Committed);
        assert!(r.verified && !r.cleanup_pending);
        assert_eq!(
            sql(&dst, "RETURN pe:a.value;").await,
            Cbor::Int(if stop == MirrorPhase::Cleanup { 3 } else { 2 })
        );
        assert_eq!(
            sql(&dst, "RETURN review_tasks:keep.value;").await,
            Cbor::Int(9)
        );
        assert_eq!(
            sql(&dst, "RETURN room_assignment_override:keep.room_num;").await,
            Cbor::Text("X".into())
        );
        assert!(!table_names(&dst).await.contains(&stage));
    }
    listener.abort();
    std::fs::remove_dir_all(root).unwrap();
}
