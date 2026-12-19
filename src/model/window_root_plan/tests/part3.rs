use super::*;
use super::super::*;

#[test]
fn the_placement_stamp_shape_names_the_stamps_that_rode_along() {
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24384/1".into(),
        noun: "NOZZ".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    assert_eq!(placement_stamp_shape(&diff(&["POS"])), "摆放");
    assert_eq!(placement_stamp_shape(&diff(&["POS", "ORI"])), "摆放");
    assert_eq!(placement_stamp_shape(&diff(&["POS", "CACHID"])), "摆放 + CACHID");
    assert_eq!(placement_stamp_shape(&diff(&["POS", "SPAMAP"])), "摆放 + SPAMAP");
    assert_eq!(placement_stamp_shape(&diff(&["SPAMAP", "POS", "CACHID"])), "摆放 + CACHID + SPAMAP");
    assert_eq!(
        anonymize_refnos("anchor 2013287545/4294 is negative geometry (NCYL); its owner's mesh consumes it"),
        "anchor # is negative geometry (NCYL); its owner's mesh consumes it"
    );
    assert_eq!(
        anonymize_refnos("anchor under structural member PANE =24384/1234; rule M"),
        "anchor under structural member PANE =#; rule M"
    );
    assert_eq!(anonymize_refnos("anchor inside route container BRAN 21909_17035"), "anchor inside route container BRAN #");
    assert_eq!(anonymize_refnos("P23, 0x1022EAEE rule_M 4"), "P23, 0x1022EAEE rule_M 4");
}

#[test]
fn stamp_only_takes_the_stamp_alone_and_nothing_else() {
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24384/1".into(),
        noun: "GENSEC".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    assert!(stamp_only(&diff(&["CACHID"])));
    assert!(stamp_only(&diff(&["SPAMAP"])));
    assert!(stamp_only(&diff(&["CACHID", "SPAMAP"])));
    assert!(!stamp_only(&diff(&["CACHID", "NAME"])));
    assert!(!stamp_only(&diff(&["SPAMAP", "NAME"])));
    assert!(!stamp_only(&diff(&["POS", "CACHID"])));
    assert!(!stamp_only(&diff(&["POS", "SPAMAP"])));
}

#[test]
fn the_extra_stamp_knob_is_off_unless_it_is_given() {
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24384/1".into(),
        noun: "GENSEC".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    //（e3d-model `cf6d8b6`），成了生产口径的一部分，不再能当「名单外」的样本。
    let probe = vec!["PROBESTAMP".to_string()];
    assert!(stamp_only_with(&diff(&["CACHID"]), &[]));
    assert!(stamp_only_with(&diff(&["SPAMAP"]), &[]));
    assert!(stamp_only_with(&diff(&["CACHID", "SPAMAP"]), &[]));
    assert!(!stamp_only_with(&diff(&["PROBESTAMP"]), &[]));
    assert!(!stamp_only_with(&diff(&["CACHID", "PROBESTAMP"]), &[]));
    assert!(stamp_only_with(&diff(&["PROBESTAMP"]), &probe));
    assert!(stamp_only_with(&diff(&["CACHID", "PROBESTAMP"]), &probe));
    assert!(!stamp_only_with(&diff(&["PROBESTAMP", "NAME"]), &probe));
    for name in e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES {
        assert!(stamp_only_with(&diff(&[name]), &[]), "{name} 在生产常量里却没被当成戳");
    }
}

/// CT-C4：`GETWORK` 只听 DESI(1)/ISOD(6)，非 DESI 库在窗口规划入口直接拿回空计划——
/// 早退在 `E3dModelService::from_current` 与任何文件 I/O 之前，乱填的 dbnum/会话号
#[tokio::test]
async fn non_desi_windows_return_an_empty_plan() {
    for db_type in ["CATA", "PADD", "SYST", "cata"] {
        let plan = build_model_update_plan_from_window(9999, db_type, 1, 2)
            .await
            .unwrap_or_else(|e| panic!("{db_type}: {e}"));
        assert!(plan.work_items.is_empty(), "{db_type}");
        assert!(plan.units.is_empty(), "{db_type}");
        assert!(plan.design_refnos.is_empty(), "{db_type}");
        assert!(plan.warnings.is_empty(), "{db_type}");
        assert!(plan.lazy_roots.is_none(), "{db_type}");
        assert!(plan.base_roots.is_none(), "{db_type}");
    }
}

#[test]
fn parallel_root_enumeration_reports_an_unopenable_file_as_an_error() {
    let missing = std::env::temp_dir().join("aios-n2-no-such-db-file");
    let error = enumerate_generation_roots_parallel(&missing, 1, "DESI", &[RefNo::new(1, 1)], &["EQUI".to_string()])
    .expect_err("打不开的文件必须是 Err");
    assert!(format!("{error:#}").contains("aios-n2-no-such-db-file"), "错误里要点名文件: {error:#}");
}

#[test]
fn incremental_target_roots_skips_dbmeta_and_dbmdat_and_handles_mnum() {
    use e3d_attlib::db1_hash;
    use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
    use e3d_io::record::descriptor::DescriptorValue;
    use e3d_io::record::template::TemplateProvider;
    use e3d_io::record::text::TextFormat;
    use e3d_io::write::record::pack_offset;
    use e3d_io::write::{ElementWrite, RecordDraft, SessionRequest, write_element_session};

    const SOURCE_DB: u32 = 8000;
    const PAGE_WORDS: usize = 1024;
    const PAGE_BYTES: usize = PAGE_WORDS * 4;
    let rref = |n: u32| RefNo::new(SOURCE_DB | (1 << 13), n);
    let put = |page: &mut [u8], offset: usize, value: u32| {
        page[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
    };
    let binaries = e3d_io::bundled_schema_root().join("e3d31/binaries");
    assert!(
        binaries.join("attlib.dat").is_file() && binaries.join("desvir.dat").is_file(),
        "缺少随仓 schema 二进制：{}",
        binaries.display()
    );
    let mut provider =
        TemplateProvider::open(binaries.join("desvir.dat"), Some(db1_hash("DESI"))).expect("DESI template");
    let make_draft = |provider: &mut TemplateProvider,
                      n: u32,
                      noun: &str,
                      owner: RefNo,
                      members: &[u32]| {
        let template = provider.template_for(db1_hash(noun)).unwrap().unwrap();
        let mut draft = RecordDraft::from_template(rref(n), owner, template).unwrap();
        for &m in members {
            draft.push_member(rref(m));
        }
        if noun == "EQUI" {
            draft
                .set_attribute(
                    template,
                    db1_hash("POS"),
                    &DescriptorValue::RealArray(vec![10.0, 20.0, 30.0]),
                    TextFormat::Detect,
                )
                .unwrap();
        }
        draft
    };
    let drafts = vec![
        make_draft(&mut provider, 1, "WORL", RefNo::new(0, 0), &[10, 20]),
        make_draft(&mut provider, 2, "DBMETA", RefNo::new(0, 0), &[3]),
        make_draft(&mut provider, 3, "DBMDAT", rref(2), &[]),
        make_draft(&mut provider, 4, "MNUM", RefNo::new(0, 0), &[]),
        make_draft(&mut provider, 10, "SITE", rref(1), &[11]),
        make_draft(&mut provider, 11, "EQUI", rref(10), &[]),
        make_draft(&mut provider, 20, "SITE", rref(1), &[21]),
        make_draft(&mut provider, 21, "EQUI", rref(20), &[]),
    ];
    let dir = tempfile::tempdir().expect("tempdir");
    let db_file = dir.path().join("ams8000_0001");
    let count = drafts.len();
    let mut pages = vec![vec![0u8; PAGE_BYTES]; 3 + count];
    for (offset, value) in [
        (0x08, SOURCE_DB),
        (0x20, db1_hash("DESI")),
        (0x28, 1),
        (0x2c, 1),
        (0x30, 1),
        (0x34, PAGE_WORDS as u32),
        (0x38, rref(1).word0),
        (0x3c, rref(1).word1),
        (0x154, 1),
    ] {
        put(&mut pages[0], offset, value);
    }
    for (offset, value) in [
        (0, 3),
        (4, u32::MAX),
        (0x0c, 1),
        (0x10, u32::MAX),
        (0x14, (pages.len() - 1) as u32),
        (0x18, 1),
        (0x1c, 2),
        (0x20, 1),
    ] {
        put(&mut pages[1], offset, value);
    }
    let free = PAGE_WORDS - 7 - count * 4;
    for (i, value) in [5, 13_387_743, 0, 2, 2, 0, free as u32]
        .into_iter()
        .enumerate()
    {
        put(&mut pages[2], i * 4, value);
    }
    for (i, draft) in drafts.into_iter().enumerate() {
        let page = 3 + i;
        put(&mut pages[page], 0, 7);
        let placed = draft.encode(page as u32, 10, 1);
        pages[page][40..40 + placed.bytes.len()].copy_from_slice(&placed.bytes);
        for (j, value) in [
            placed.refno.word0,
            placed.refno.word1,
            page as u32,
            pack_offset(10, 1),
        ]
        .into_iter()
        .enumerate()
        {
            put(&mut pages[2], (7 + i * 4 + j) * 4, value);
        }
    }
    std::fs::write(&db_file, pages.concat()).expect("write session 1");
    {
        let mut engine = e3d_io::ReadOnlyEngine::open(&db_file).expect("open session 1");
        let el = engine.find_element(rref(3)).unwrap().unwrap();
        let draft = RecordDraft::from_record_bytes(&el.raw_bytes).expect("decode DBMDAT");
        drop(engine);
        write_element_session(
            &db_file,
            &SessionRequest { user: "TEST", comment: "dbmdat-only", clock: None, },
            &[ElementWrite::Update(draft)],
            &[],
        )
        .expect("write session 2");
    }

    {
        let mut engine = e3d_io::ReadOnlyEngine::open(&db_file).expect("open session 2");
        let el = engine.find_element(rref(11)).unwrap().unwrap();
        let mut draft = RecordDraft::from_record_bytes(&el.raw_bytes).expect("decode EQUI");
        let template = provider.template_for(db1_hash("EQUI")).unwrap().unwrap();
        draft
            .set_attribute(
                template,
                db1_hash("POS"),
                &DescriptorValue::RealArray(vec![110.0, 20.0, 30.0]),
                TextFormat::Detect,
            )
            .unwrap();
        drop(engine);
        write_element_session(
            &db_file,
            &SessionRequest { user: "TEST", comment: "equi-move", clock: None, },
            &[ElementWrite::Update(draft)],
            &[],
        )
        .expect("write session 3");
    }

    {
        let mut engine = e3d_io::ReadOnlyEngine::open(&db_file).expect("open session 3");
        let el = engine.find_element(rref(1)).unwrap().unwrap();
        let mut draft = RecordDraft::from_record_bytes(&el.raw_bytes).expect("decode WORL");
        let template = provider.template_for(db1_hash("WORL")).unwrap().unwrap();
        draft
            .set_attribute(template, db1_hash("NAME"), &DescriptorValue::Text("/W1".to_string()), TextFormat::Detect)
            .unwrap();
        drop(engine);
        write_element_session(
            &db_file,
            &SessionRequest { user: "TEST", comment: "worl-touch", clock: None, },
            &[ElementWrite::Update(draft)],
            &[],
        )
        .expect("write session 4");
    }

    let open_set = |sesno: u32| -> Arc<DbSet> {
        let set = Arc::new(DbSet::with_attlib_file(binaries.join("attlib.dat")).expect("attlib"));
        set.add_db(DbFilePin {
            file: db_file.clone(),
            template: template_file_for(&binaries, "DESI").expect("DESI template"),
            db_type: Some("DESI".into()),
            sesno: Some(sesno),
        })
        .expect("pin DESI");
        set
    };
    let unit_types = vec!["EQUI".to_string()];
    let idx1 = scan_index(&db_file, Some(1)).expect("idx1");
    let idx2 = scan_index(&db_file, Some(2)).expect("idx2");
    let idx3 = scan_index(&db_file, Some(3)).expect("idx3");
    let idx4 = scan_index(&db_file, Some(4)).expect("idx4");
    let set1 = open_set(1);
    let set2 = open_set(2);
    let set3 = open_set(3);
    let set4 = open_set(4);
    let roots_s = enumerate_generation_roots(&set1, &idx1.roots, &unit_types).expect("roots 1");
    let sources_1_2 =
        WindowRootSources::collect(&db_file, 1, 2, &set1, &set2, &unit_types, &[]).expect("collect 1->2");
    assert!(sources_1_2.timings.roots_t_mode.starts_with("incremental"));
    let mut reenumerated = Vec::new();
    let inc_1_2 = incremental_target_roots(
        &set1,
        &idx1,
        &roots_s,
        &set2,
        &idx2,
        &sources_1_2.plan,
        |members| {
            reenumerated.extend_from_slice(members);
            members
                .iter()
                .map(|&node| {
                    enumerate_generation_roots_in_subtree(node, &unit_types, |r| {
                        subtree_element_from_set(&set2, r)
                    })
                })
                .collect()
        },
    )
    .expect("inc 1->2").expect("should succeed with DBMETA + MNUM");
    assert!(reenumerated.is_empty(), "DBMDAT-only 不得重扫任何设计子树");
    assert_eq!(inc_1_2, roots_s);

    // 损坏 DAG 使同一顶层成员重复出现在 WORL 与 index.roots 时必须保守回退 Ok(None)。
    let mut dup_idx = idx2.clone();
    dup_idx.roots.push(rref(10));
    let dup_fallback = incremental_target_roots(
        &set1,
        &idx1,
        &roots_s,
        &set2,
        &dup_idx,
        &sources_1_2.plan,
        |_| unreachable!("duplicate top-level member should fall back before enumeration"),
    )
    .expect("dup top-level fallback");
    assert!(dup_fallback.is_none());
    let sources_2_3 =
        WindowRootSources::collect(&db_file, 2, 3, &set2, &set3, &unit_types, &[]).expect("collect 2->3");
    assert!(sources_2_3.timings.roots_t_mode.starts_with("incremental"));
    let mut reenumerated_2_3 = Vec::new();
    let inc_2_3 = incremental_target_roots(
        &set2,
        &idx2,
        &inc_1_2,
        &set3,
        &idx3,
        &sources_2_3.plan,
        |members| {
            reenumerated_2_3.extend_from_slice(members);
            members
                .iter()
                .map(|&node| {
                    enumerate_generation_roots_in_subtree(node, &unit_types, |r| {
                        subtree_element_from_set(&set3, r)
                    })
                })
                .collect()
        },
    )
    .expect("inc 2->3").expect("should enumerate touched SITE only");
    assert_eq!(reenumerated_2_3, vec![refno_from_e3d(rref(10))]);
    let full_3 = enumerate_generation_roots(&set3, &idx3.roots, &unit_types).expect("full 3");
    assert_eq!(inc_2_3, full_3);
    let per_root = enumerate_generation_roots_parallel_per_root(
        Some(&set3),
        Path::new("__bootstrap_only_no_reopen__"),
        3,
        "DESI",
        &[rref(10), rref(20)],
        &unit_types,
    )
    .expect("bootstrap reuse should skip reopening file");
    assert_eq!(
        per_root,
        vec![
            enumerate_generation_roots(&set3, &[rref(10)], &unit_types).expect("site 10"),
            enumerate_generation_roots(&set3, &[rref(20)], &unit_types).expect("site 20"),
        ]
    );

    // WORL 本身进账本时必须保守回退 Ok(None)。
    let sources_3_4 =
        WindowRootSources::collect(&db_file, 3, 4, &set3, &set4, &unit_types, &[]).expect("collect 3->4");
    assert_eq!(sources_3_4.timings.roots_t_mode, "full");
    let fallback = incremental_target_roots(
        &set3,
        &idx3,
        &inc_2_3,
        &set4,
        &idx4,
        &sources_3_4.plan,
        |_| unreachable!("WORL fallback should return None before enumeration"),
    )
    .expect("worl fallback");
    assert!(fallback.is_none());
}

#[test]
fn fallback_stale_delete_targets_collects_orphans_and_preserves_surviving_roots() {
    let surviving_root = root(10, "BRAN", GenerationRootKind::DeliveryUnit);
    let surviving_child = r(11);
    let surviving_legacy_member = r(12);
    let surviving_non_root_tubi = r(13);
    let orphan_inst = r(20);
    let stale_tubi = r(21);
    let stale_projected = r(22);
    let stale_chasing = r(23);

    let e3d_ref = |refno| refno_to_e3d(refno);
    let packed = |refno| crate::model::memory_store::packed_refno(e3d_ref(refno));
    let owners = BTreeMap::from([
        (
            (e3d_ref(surviving_legacy_member).word0, e3d_ref(surviving_legacy_member).word1),
            e3d_ref(r(10)),
        ),
        (
            (e3d_ref(surviving_non_root_tubi).word0, e3d_ref(surviving_non_root_tubi).word1),
            e3d_ref(r(10)),
        ),
        ((e3d_ref(r(10)).word0, e3d_ref(r(10)).word1), e3d_ref(r(1))),
    ]);
    let stale = collect_fallback_stale_delete_targets(
        &[surviving_root],
        &owners,
        &[e3d_ref(r(10)), e3d_ref(stale_projected)],
        &[r(10), stale_chasing],
        &[
            (r(10), vec![packed(r(10))]),
            (surviving_child, vec![packed(r(10))]),
            (surviving_legacy_member, vec![]),
            (orphan_inst, vec![packed(r(99))]),
        ],
        &[r(10), surviving_non_root_tubi, stale_tubi],
    );
    assert_eq!(
        stale,
        vec![orphan_inst, stale_tubi, stale_projected, stale_chasing]
    );
}

#[tokio::test]
async fn load_durable_model_entries_reads_inst_relate_and_tubi_relate_for_dbnum() {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("window_root_plan")
        .use_db("fallback_durable_entries")
        .await
        .unwrap();
    db.query(
        "CREATE inst_relate:⟨24384_10⟩ SET in = pe:⟨24384_10⟩, dbnum = 8000, anc = [100];\n\
         CREATE inst_relate:⟨24384_20⟩ SET in = pe:⟨24384_20⟩, dbnum = 8000, anc = [];\n\
         CREATE inst_relate:⟨24385_30⟩ SET in = pe:⟨24385_30⟩, dbnum = 8001, anc = [200];\n\
         CREATE tubi_relate:[pe:⟨24384_10⟩, 0] SET in = pe:⟨24384_10⟩, dbnum = 8000;\n\
         CREATE tubi_relate:[pe:⟨24384_99⟩, 0] SET in = NONE, dbnum = 8000;\n\
         CREATE tubi_relate:[pe:⟨24385_30⟩, 0] SET in = pe:⟨24385_30⟩, dbnum = 8001;",
    )
    .await
    .unwrap()
    .check()
    .unwrap();

    let (inst_rows, tubi_roots) = load_durable_model_entries_on(&db, 8000).await.unwrap();
    assert_eq!(
        inst_rows,
        vec![(r(10), vec![100]), (r(20), Vec::new())]
    );
    assert_eq!(tubi_roots, vec![r(10)]);
}

#[tokio::test]
async fn durable_model_pages_keep_slot_keys_and_advance_past_unusable_rows() {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("window_root_plan")
        .use_db("paged_recovery")
        .await
        .unwrap();
    db.query(
        "DEFINE INDEX idx_inst_relate_dbnum ON inst_relate FIELDS dbnum;
         DEFINE INDEX idx_tubi_relate_dbnum ON tubi_relate FIELDS dbnum;
         CREATE inst_relate:a SET in = pe:⟨24384_30⟩, dbnum = 8000, anc = [101,102];
         CREATE inst_relate:b SET in = pe:invalid, dbnum = 8000;
         CREATE inst_relate:c SET in = pe:⟨24385_40⟩, dbnum = 8001;
         CREATE inst_relate:d SET in = pe:⟨24384_20⟩, dbnum = 8000;
         CREATE inst_relate:e SET in = NONE, dbnum = 8000;
         CREATE inst_relate:f SET in = pe:⟨24384_10⟩, dbnum = 8000, anc = [103];
         CREATE tubi_relate:[pe:⟨24384_10⟩, 0] SET in = pe:⟨24384_10⟩, dbnum = 8000;
         CREATE tubi_relate:[pe:⟨24384_10⟩, 1] SET in = pe:⟨24384_10⟩, dbnum = 8000;
         CREATE tubi_relate:[pe:⟨24384_10⟩, 2] SET in = pe:⟨24384_10⟩, dbnum = 8000;
         CREATE tubi_relate:[pe:⟨24384_20⟩, 0] SET in = pe:⟨24384_20⟩, dbnum = 8000;
         CREATE tubi_relate:[pe:⟨24385_30⟩, 0] SET in = pe:⟨24385_30⟩, dbnum = 8001;",
    )
    .await
    .unwrap()
    .check()
    .unwrap();

    for page in [1, 2, 3, 4, 5] {
        let (inst, tubes) = load_durable_model_entries_paged_on(&db, 8000, page).await.unwrap();
        assert_eq!(inst, [(r(30), vec![101, 102]), (r(20), vec![]), (r(10), vec![103])]);
        assert_eq!(tubes, [r(10), r(10), r(10), r(20)]);
    }
    assert_eq!(
        load_durable_model_entries_paged_on(&db, 7000, 1).await.unwrap(),
        (vec![], vec![])
    );
    assert!(load_durable_model_entries_paged_on(&db, 8000, 0).await.is_err());
}

#[tokio::test]
async fn durable_model_pages_do_not_start_in_compound_index_order() {
    let db = surrealdb::engine::any::connect("mem://").await.unwrap();
    db.use_ns("window_root_plan")
        .use_db("compound_recovery")
        .await
        .unwrap();
    // 复合索引会先读到主键较大的行。单行一页时，光检查游标前进仍会静默漏掉前面的行。
    db.query(
        "DEFINE INDEX by_generic ON inst_relate FIELDS dbnum, generic;
         DEFINE INDEX by_generic ON tubi_relate FIELDS dbnum, generic;
         CREATE inst_relate:a SET in = pe:⟨24384_10⟩, dbnum = 8000, generic = 'Z';
         CREATE inst_relate:b SET in = pe:⟨24384_20⟩, dbnum = 8000, generic = 'A';
         CREATE tubi_relate:[pe:⟨24384_10⟩, 0] SET in = pe:⟨24384_10⟩, dbnum = 8000, generic = 'Z';
         CREATE tubi_relate:[pe:⟨24384_20⟩, 0] SET in = pe:⟨24384_20⟩, dbnum = 8000, generic = 'A';",
    )
    .await
    .unwrap()
    .check()
    .unwrap();

    let (inst, tubes) = load_durable_model_entries_paged_on(&db, 8000, 1).await.unwrap();
    assert_eq!(inst, [(r(10), vec![]), (r(20), vec![])]);
    assert_eq!(tubes, [r(10), r(20)]);
}
