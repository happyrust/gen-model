use super::*;
use super::super::*;


/// 审核 N7 的量：一份 `SourceIndex` 常驻多少内存。`scan_index_cached` 留 6 份，大库占满时的常驻量
/// 是这个数乘 6。只量不判，数字记在 `scan_index_cached` 的注释里。
///
/// 两份索引都拿在手里再量：第一遍的增量里混着扫描留下的缓存和分配器的首次扩张，第二遍的增量才接近
/// 一份索引自己。只读文件：`AIOS_PROJAMS_7997_FILE`（默认 ams7997_0001）。
#[test]
#[ignore = "manual live: needs the real ams7997 DESI file; run with --ignored --nocapture --test-threads=1"]
fn live_ams7997_source_index_resident_memory() {
    let file =
        std::path::PathBuf::from(std::env::var("AIOS_PROJAMS_7997_FILE").unwrap_or_else(
            |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7997_0001".into(),
        ));
    let rss = || crate::data_interface::model_concurrency::process_rss_bytes().unwrap_or(0);
    let mib = |bytes: u64| bytes as f64 / (1024.0 * 1024.0);

    let before = rss();
    let started = std::time::Instant::now();
    let first = scan_index(&file, None).expect("first scan");
    let scan_ms = started.elapsed().as_millis();
    let after_first = rss();
    let second = scan_index(&file, None).expect("second scan");
    let after_second = rss();

    let elements = first.owners.len();
    assert_eq!(first.locations.len(), elements);
    assert_eq!(first.noun_hashes.len(), elements);
    assert_eq!(second.owners.len(), elements);
    // 表项的净载荷，不含树节点与哈希桶的管理开销：实际常驻量不会比它小。
    let payload = elements
        * (std::mem::size_of::<((u32, u32), RefNo)>()
            + std::mem::size_of::<((u32, u32), (u32, u32))>()
            + std::mem::size_of::<((u32, u32), u32)>());
    println!(
        "{} SourceIndex：elements={elements} roots={} scan={scan_ms}ms \
         first_delta={:.1}MiB second_delta={:.1}MiB payload_floor={:.1}MiB \
         noun_hashes_capacity={}",
        file.file_name().unwrap_or_default().to_string_lossy(),
        first.roots.len(),
        mib(after_first.saturating_sub(before)),
        mib(after_second.saturating_sub(after_first)),
        mib(payload as u64),
        first.noun_hashes.capacity(),
    );
}


#[test]
fn panel_signature_covers_exactly_the_subtree_and_moves_with_any_location() {
    let (index, root) = signature_index_fixture();
    let ctx = PanelSignatureIndex::from_index(&index);
    let (subtree, sig) = ctx
        .subtree_with_signature(root)
        .expect("fixture 子树必须出签名");
    assert_eq!(
        subtree,
        BTreeSet::from([(1, 10), (1, 11), (1, 12)]),
        "子树 = 根 + 两个成员，根外孤儿不进来"
    );
    // 同一份索引再算一次 = 同一签名（确定性是键能对上的前提）。
    assert_eq!(
        ctx.subtree_with_signature(root).unwrap().1,
        sig,
        "同一索引同一签名"
    );
    // 任一成员挪窝 → 签名变；别的元素挪窝 → 签名不变（不扩大失效面）。
    let mut moved = index.locations.as_ref().clone();
    *moved.get_mut(&(1, 11)).unwrap() = (999, 0);
    let ctx2 = PanelSignatureIndex {
        locations: Arc::new(moved),
        children: ctx.children.clone(),
    };
    assert_ne!(
        ctx2.subtree_with_signature(root).unwrap().1,
        sig,
        "子树元素改位置必须让签名变"
    );
    let mut unrelated = index.locations.as_ref().clone();
    *unrelated.get_mut(&(9, 9)).unwrap() = (999, 0);
    let ctx3 = PanelSignatureIndex {
        locations: Arc::new(unrelated),
        children: ctx.children,
    };
    assert_eq!(
        ctx3.subtree_with_signature(root).unwrap().1,
        sig,
        "根外元素改位置不得影响面板签名"
    );
}


#[test]
fn panel_signature_refuses_a_missing_location_and_formats_the_input() {
    let (index, root) = signature_index_fixture();
    let mut locations = index.locations.as_ref().clone();
    locations.remove(&(1, 12));
    let ctx = PanelSignatureIndex {
        locations: Arc::new(locations),
        children: PanelSignatureIndex::from_index(&index).children,
    };
    assert!(
        ctx.subtree_with_signature(root).is_none(),
        "子树元素缺位置 = 索引损坏口径，不给签名退回全失效"
    );
    assert_eq!(
        panel_signature_input("th", "ss"),
        "panelsig-v1:th:ss",
        "键的三段组装固定，写读两侧才配得平"
    );
}


/// GitHub #159：`build_set` 的开库必须跑在专用池里，不占 rayon 全局池。
///
/// 全局池上的 `into_par_iter` 会与生成、模型面其它 rayon 任务抢线程：一次窗口规划
/// 把 ~28 个远端开库摊在全局池上，整条流水线跟着被拖住。`build_topology_set` 早就
/// 在专用池里做了，`build_set` 漏了——两处必须同一个口径。
///
/// 这条钉源码：真跑一次 `build_set` 要一整套 MDB 文件与 schema，代价远大于它证明的东西。
#[test]
fn build_set_opens_its_databases_on_the_dedicated_pool() {
    let source = concat!(include_str!("../../e3d_model_service.rs"), "\n", include_str!("../../e3d_model_service/window_plan.rs"), "\n", include_str!("../../e3d_model_service/input_cache.rs"), "\n", include_str!("../../e3d_model_service/delta_publish.rs"));
    let body = source
        .split_once("pub fn build_set(")
        .expect("build_set 未找到")
        .1
        .split_once("pub(crate) fn build_topology_set(")
        .expect("build_set 之后应当是 build_topology_set")
        .0;
    let par_iter = body.find("into_par_iter()").expect("开库仍是并发的");
    let install = body
        .find("shadowed_header_pool().install(")
        .expect("开库必须包在专用池的 install 里");
    assert!(
        install < par_iter,
        "专用池的 install 要在 into_par_iter 之前: {body}"
    );
    assert_eq!(
        body.matches("shadowed_header_pool().install(").count(),
        1,
        "一处就够，重复包一层只是多一次上下文切换: {body}"
    );
}


/// GitHub #159：成员问不出会话时不许只交 `None` 了事——现场看见的「这个库没参与反查」
/// 说不出原因。告警走 `warn_design_member_session_once`（`log::warn!` + `eprintln!` 双打，
/// 按 `(dbnum, 文件)` 去重）。
#[test]
fn an_unreadable_design_member_is_named_in_the_console() {
    let source = concat!(include_str!("../../e3d_model_service.rs"), "\n", include_str!("../../e3d_model_service/window_plan.rs"), "\n", include_str!("../../e3d_model_service/input_cache.rs"), "\n", include_str!("../../e3d_model_service/delta_publish.rs"));
    let body = source
        .split_once("fn design_members(")
        .expect("design_members 未找到")
        .1
        .split_once("/// `design_members` 里某个成员问不出会话时的告警")
        .expect("design_members 边界")
        .0;
    assert!(
        !body.contains("session(pin).ok()"),
        "读失败不许被 .ok() 直接吞掉: {body}"
    );
    assert!(
        body.contains("warn_design_member_session_once("),
        "读失败要点名: {body}"
    );
    assert!(
        body.contains("resolved.ok()"),
        "仍然交 None 给调用方（反查按文件最新自己开）: {body}"
    );

    let warn = source
        .split_once("fn warn_design_member_session_once(")
        .expect("告警函数未找到")
        .1
        .split_once("\n}\n")
        .expect("函数以 } 收口")
        .0;
    assert!(warn.contains("log::warn!"), "{warn}");
    assert!(
        warn.contains("eprintln!"),
        "只有 log 的话现场控制台看不见: {warn}"
    );
    assert!(
        warn.contains("path_key("),
        "去重键要用字面归一的 path_key（Windows 大小写不敏感）: {warn}"
    );
}


/// ADR-084（内存控制计划 P3）：生成输入缓存按**库数**设上限——每库一条（同库换 sesno 替换、不算逐出），
/// 超过上限时最久没被生成用到的库整份出，**命中也刷新**；0 = 不限；`forget_dbnum` 不计入逐出数；
/// 被替 / 被逐的值原样交还给调用方（在锁外 drop）。
#[test]
fn the_generation_input_cache_keeps_at_most_n_dbnums_and_evicts_the_least_recently_used() {
    let key = |dbnum: u32, sesno: u32| (dbnum, sesno, format!("id-{dbnum}"));
    let mut cache: DbnumLru<&'static str> = DbnumLru::new();

    // 0 = 不限：三个库都留着。
    assert!(cache.insert(key(7997, 1), "7997@1", 0).is_empty());
    assert!(cache.insert(key(8000, 1), "8000@1", 0).is_empty());
    assert!(cache.insert(key(1112, 1), "1112@1", 0).is_empty());
    assert_eq!(cache.dbnum_count(), 3);
    assert_eq!(cache.evicted_dbnums, 0);

    // 同库换 sesno：替换，不算逐出，旧值交还。
    assert_eq!(cache.insert(key(7997, 2), "7997@2", 0), vec!["7997@1"]);
    assert_eq!(cache.dbnum_count(), 3);
    assert_eq!(cache.evicted_dbnums, 0);
    assert_eq!(cache.get_touch(&key(7997, 1)), None, "旧 sesno 的键已不在");

    // 命中刷新：8000 最旧 → 摸一下 8000，最旧变成 1112。
    assert_eq!(cache.get_touch(&key(8000, 1)), Some("8000@1"));

    // 上限 3、再进第四个库：最久没用的 1112 出，刚进的 7998 一定留。
    assert_eq!(cache.insert(key(7998, 1), "7998@1", 3), vec!["1112@1"]);
    assert_eq!(cache.dbnum_count(), 3);
    assert_eq!(cache.evicted_dbnums, 1);
    assert_eq!(cache.get_touch(&key(1112, 1)), None);

    // 上限收到 1：留刚进的那一份，其余按序出（7997@2 比 8000@1 更旧——8000 被摸过）。
    let displaced = cache.insert(key(5052, 1), "5052@1", 1);
    assert_eq!(displaced.len(), 3, "{displaced:?}");
    assert!(
        displaced.contains(&"7997@2")
            && displaced.contains(&"8000@1")
            && displaced.contains(&"7998@1")
    );
    assert_eq!(cache.dbnum_count(), 1);
    assert_eq!(cache.evicted_dbnums, 4);
    assert_eq!(cache.get_touch(&key(5052, 1)), Some("5052@1"));

    // 序在别的库之间也成立：上限 2，最旧的先出、被摸过的留。
    assert!(cache.insert(key(6000, 1), "6000@1", 2).is_empty());
    assert_eq!(cache.get_touch(&key(5052, 1)), Some("5052@1"));
    assert_eq!(cache.insert(key(6001, 1), "6001@1", 2), vec!["6000@1"]);
    assert_eq!(cache.evicted_dbnums, 5);

    // forget：整库拿走、不计逐出。
    assert_eq!(cache.forget_dbnum(5052), vec!["5052@1"]);
    assert_eq!(cache.forget_dbnum(5052), Vec::<&str>::new());
    assert_eq!(cache.dbnum_count(), 1);
    assert_eq!(cache.evicted_dbnums, 5);
    let ticks: Vec<(u32, u64)> = cache.iter().map(|(key, _, tick)| (key.0, tick)).collect();
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].0, 6001);

    // forget_all（闲下来之后的释放）：全部拿走、原样交还、不计逐出；之后照常能进新的。
    assert!(cache.insert(key(6002, 1), "6002@1", 0).is_empty());
    let mut released = cache.forget_all();
    released.sort_unstable();
    assert_eq!(released, vec!["6001@1", "6002@1"]);
    assert_eq!(cache.dbnum_count(), 0);
    assert_eq!(cache.evicted_dbnums, 5);
    assert!(cache.forget_all().is_empty());
    assert!(cache.insert(key(6001, 2), "6001@2", 1).is_empty());
    assert_eq!(cache.get_touch(&key(6001, 2)), Some("6001@2"));
}


/// f32 印进 SQL 时只许带 f32 有的那几位。`json!` 的 `value as f64` 会把二进制展开的
/// 尾巴一起印出来，而落库时间几乎全按字节走——这条钉住的是**字节**，不是数值。
#[test]
fn a_f32_renders_with_only_the_digits_it_actually_has() {
    assert_eq!(f32_value(0.1).to_string(), "0.1");
    assert_eq!(json!(0.1_f32).to_string(), "0.10000000149011612");
    assert_eq!(f32_value(1.0).to_string(), "1.0");
    assert_eq!(
        f32_values([0.1_f32, -2.5, 0.0]).to_string(),
        "[0.1,-2.5,0.0]"
    );
    // 解回来还是同一个 f32：短的只是写法，不是精度。
    for value in [0.1_f32, -12345.678, 1.0e-7, f32::MAX, f32::MIN_POSITIVE] {
        let rendered = f32_value(value).to_string();
        assert_eq!(
            rendered.parse::<f64>().expect("finite") as f32,
            value,
            "{rendered} 必须往返回同一个 f32"
        );
    }
    // 非有限值与 `json!` 今天一样落 null，不会渲出 `NaN` 这种 SurrealQL 认不得的字面量。
    assert_eq!(f32_value(f32::NAN).to_string(), "null");
    assert_eq!(f32_value(f32::INFINITY).to_string(), "null");
}


#[test]
fn persist_report_merge_keeps_failed_root_identity() {
    let root = RefNo::new(23399, 13);
    let mut total = E3dPersistReport::default();
    total.merge_counts(E3dPersistReport {
        failed: 3,
        failed_roots: vec![(root, "three geometry incidents".into())],
        ..Default::default()
    });
    assert_eq!(total.failed, 3);
    assert_eq!(
        total.failed_roots,
        vec![(root, "three geometry incidents".into())]
    );
}


#[test]
fn only_a_root_with_nothing_to_lose_publishes_a_partial_manifest() {
    // Cold root: the discard would "preserve" an empty snapshot.
    assert_eq!(
        incomplete_root_policy(false, false),
        IncompleteRoot::Publish
    );
    // A receipt, geometry rows, or both — all of them can lose something.
    assert_eq!(incomplete_root_policy(true, false), IncompleteRoot::Discard);
    assert_eq!(incomplete_root_policy(false, true), IncompleteRoot::Discard);
    assert_eq!(incomplete_root_policy(true, true), IncompleteRoot::Discard);
}


/// 生产端烘的是「算出来的那些」，丢不丢由消费端定——它看不见发布状态
/// （`memory_generation_reads_only_the_e3d_source_projection` 钉的正是这条）。
/// 让生产端自己判一次，按需生成那条路就只拿得到一个空候选：SLYK
/// `21491/17101` 一个缺目录件把整根 17 个构件全按下去，就是这么来的。
#[test]
fn the_producer_bakes_every_survivor_and_leaves_the_verdict_to_the_consumer() {
    let source = service_source();
    let worker = source
        .split_once("fn spawn_generation_worker(")
        .expect("generation worker")
        .1
        .split_once("\n}\n")
        .expect("generation worker end")
        .0;
    assert!(
        !worker.contains("IncompleteRoot"),
        "发布状态在消费端，生产端判不了这根丢不丢"
    );
    assert!(
        production_half(&source).contains("if incomplete == IncompleteRoot::Discard {"),
        "丢弃不完整候选只能发生在拿得到发布回执的那一侧"
    );
}


#[tokio::test]
#[ignore = "read-only AMS catalogue source diagnosis"]
async fn ams_catalogue_7000_reference_inventory() -> anyhow::Result<()> {
    let service = E3dModelService::from_current().await?;
    let option = aios_core::get_db_option();
    let membership = mdb_membership::resolve(option, &option.project_name, &option.mdb_name)?;
    for database in membership
        .databases()
        .iter()
        .filter(|db| db.dbnum == 7000 || db.dbnum == 7015)
    {
        println!("MDB_DECLARATION {database:?}");
    }
    println!("MDB_PROBLEMS {:?}", membership.problems());
    for pin in current_mdb_sources()?
        .0
        .iter()
        .filter(|pin| pin.dbnum == 7000 || pin.dbnum == 7015)
    {
        println!(
            "MDB_PIN dbnum={} type={} file={}",
            pin.dbnum,
            pin.db_type,
            pin.file.display()
        );
    }
    for file in [
        "D:/AVEVA/Projects/E3D3.1/AvevaMarineSample/ams000/ams7000_0001",
        "D:/AVEVA/Projects/E3D3.1/AvevaCatalogue/acp000/acp7000_0001",
    ] {
        let mut view = DbView::open(file)?;
        let session = view
            .walk_sessions()?
            .first()
            .context("catalogue session")?
            .sesno;
        let set = Arc::new(DbSet::with_attlib_file(
            service.schema.template_dir().join("attlib.dat"),
        )?);
        set.add_db(DbFilePin {
            file: file.into(),
            template: template_file_for(service.schema.template_dir(), "CATA")?,
            db_type: Some("CATA".into()),
            sesno: Some(session),
        })?;
        for id in [11893, 19297, 32948, 11899, 19303, 47230] {
            let element = set.element(RefNo::new(15192, id));
            println!(
                "CATA_REF file={file} session={session} ref=15192/{id} result={:?}",
                element.element_type()
            );
        }
    }
    let target = service.build_set(7015, None)?;
    for id in [11893, 19297, 32948, 11899, 19303, 47230] {
        anyhow::ensure!(
            target.element(RefNo::new(15192, id)).element_type().is_ok(),
            "ACP DESI 7015 must resolve catalogue ref 15192/{id} through ACP CATA 7000"
        );
    }
    let pin = service.pin(7015)?;
    let source_sesno = service.source_session(pin)?;
    let index = scan_index(&pin.file, Some(source_sesno))?;
    let mut cache = CatalogueMeshCache::default();
    for root in [
        RefNo::new(23399, 13),
        RefNo::new(23399, 22),
        RefNo::new(23399, 24),
        RefNo::new(23399, 33),
    ] {
        let snapshot = generate_snapshot_from_set(&target, &index, root, &mut cache)?;
        anyhow::ensure!(
            snapshot.report.failed.is_empty(),
            "ACP root {root} still has geometry incidents: {:?}",
            snapshot.report.failed
        );
    }
    Ok(())
}


#[tokio::test]
#[ignore = "read-only AMS initialization root overlap census"]
async fn ams_initialization_root_overlap_census() -> anyhow::Result<()> {
    let service = E3dModelService::from_current().await?;
    for dbnum in [7022, 7333] {
        let pin = service.pin(dbnum)?;
        let mut view = DbView::open(&pin.file)?;
        let session = view
            .walk_sessions()?
            .first()
            .context("source session")?
            .sesno;
        let index = scan_index(&pin.file, Some(session))?;
        let roots =
            crate::data_interface::window_root_plan::enumerate_target_roots(dbnum, session)
                .await?;
        let root_set = roots
            .iter()
            .map(|root| parse_refno(&root.root.to_string()))
            .collect::<anyhow::Result<std::collections::HashSet<_>>>()?;
        let mut nouns = BTreeMap::<String, usize>::new();
        let mut nested = 0;
        for root in roots {
            *nouns.entry(root.noun).or_default() += 1;
            let mut current = parse_refno(&root.root.to_string())?;
            let mut seen = std::collections::HashSet::new();
            while seen.insert(current) {
                let Some(owner) = index.owners.get(&(current.word0, current.word1)) else {
                    break;
                };
                if root_set.contains(owner) {
                    nested += 1;
                    break;
                }
                current = *owner;
            }
        }
        println!(
            "ROOT_OVERLAP dbnum={dbnum} session={session} roots={} nested={nested} nouns={nouns:?}",
            root_set.len()
        );
        if dbnum == 7022 {
            let set = service.build_set(dbnum, Some(session))?;
            for id in [6, 8, 10, 14] {
                let element = set.element(RefNo::new(23406, id));
                println!(
                    "ROOT_INPUT ref=23406/{id} noun={:?} owner={:?} members={:?}",
                    element.element_type(),
                    element.owner()?.map(|e| e.refno()),
                    element.member_refnos()
                );
            }
        }
    }
    Ok(())
}


#[tokio::test]
#[ignore = "real AMS 7022 missing-RPATH Core3D behavior"]
async fn ams_cable_tray_without_rpath_uses_core_origin() -> anyhow::Result<()> {
    let service = E3dModelService::from_current().await?;
    let set = service.build_set(7022, Some(254))?;
    let element = set.element(RefNo::new(23406, 8));
    let placement = e3d_model::cable_tray::placement(&element)?;
    assert_eq!(placement.position, glam::DVec3::ZERO);
    assert_eq!(placement.rotation, glam::DMat3::IDENTITY);
    println!(
        "CORE_MISSING_RPATH ref=23406/8 position={:?} rotation={:?}",
        placement.position, placement.rotation
    );
    let index = scan_index(&service.pin(7022)?.file, Some(254))?;
    let snapshot = generate_snapshot_from_set(
        &set,
        &index,
        RefNo::new(23406, 6),
        &mut CatalogueMeshCache::default(),
    )?;
    anyhow::ensure!(
        snapshot.report.failed.is_empty(),
        "{}",
        summarize_geometry_incidents(&snapshot.report.failed)
    );
    anyhow::ensure!(
        !snapshot.elements.is_empty(),
        "repaired root must produce geometry"
    );
    println!(
        "CORE_MISSING_RPATH_MODEL root=23406/6 elements={} failed={}",
        snapshot.elements.len(),
        snapshot.report.failed.len()
    );
    Ok(())
}


#[tokio::test]
#[ignore = "read-only AMS unfinished model attribute diagnosis"]
async fn ams_unfinished_model_attribute_inventory() -> anyhow::Result<()> {
    let service = E3dModelService::from_current().await?;
    for (dbnum, refno, attributes) in [
        (
            7048,
            RefNo::new(23432, 32104),
            vec!["BANG", "POS", "ORI", "TYPE"],
        ),
        (
            7330,
            RefNo::new(23714, 1011),
            vec!["POSS", "POSE", "POS", "ORI"],
        ),
    ] {
        let set = service.build_set(dbnum, None)?;
        let element = set.element(refno);
        for attribute in attributes {
            println!(
                "MODEL_INPUT dbnum={dbnum} ref={refno} attribute={attribute} value={:?}",
                element.attribute(attribute)
            );
            if attribute == "BANG" {
                println!(
                    "MODEL_DESCRIPTOR {:?}",
                    element.extraction()?.find_attribute(attribute)
                );
            }
        }
    }
    Ok(())
}


#[tokio::test]
#[ignore = "real AMS finite zero-length section completion"]
async fn ams_zero_length_section_root_completes() -> anyhow::Result<()> {
    let service = E3dModelService::from_current().await?;
    let pin = service.pin(7330)?;
    let session = service.source_session(pin)?;
    let set = service.build_set(7330, Some(session))?;
    let index = scan_index(&pin.file, Some(session))?;
    let snapshot = generate_snapshot_from_set(
        &set,
        &index,
        RefNo::new(23714, 997),
        &mut CatalogueMeshCache::default(),
    )?;
    anyhow::ensure!(
        snapshot.report.failed.is_empty(),
        "{}",
        summarize_geometry_incidents(&snapshot.report.failed)
    );
    anyhow::ensure!(
        !snapshot.elements.is_empty(),
        "other valid members must survive"
    );
    println!(
        "ZERO_LENGTH_SECTION root=23714/997 elements={} failed={}",
        snapshot.elements.len(),
        snapshot.report.failed.len()
    );
    Ok(())
}


/// 字典库挂进 `build_set` 之后：UDA 按名字读得出，而几何**一根管也没多**。
///
/// `:HXYsize` 是 H 族头槽位那条目录表达式 `( :HXYsize[n] )` 要的那一格。挂上字典库
/// 之前它根本不是个名字（`UnknownAttribute`），挂上之后是。两件事要一起成立：
/// 读得出，且这 7 个「只差这一格」的头槽位仍然一根管都不长——E3D 在本库自己也不画
/// （6 条报 `Catalogue error`、`30297` 连报都不报），所以长出来的会是我们凭空造的几何。
/// 它们不长，是因为风管隐式管身的求值环境**不挂设计元素**（`PREV` 才是那个构件），
/// UDA 在的是 BRAN 身上——挂字典库并不能把 BRAN 放进那个环境。
///
/// 取证：`_runs/ams-init-1112-7997-20260917-mc/ledger-seg15-frameall.md` §16 / §18。
#[tokio::test]
#[ignore = "real AMS 7997 + the project Dictionary databases"]
async fn ams7997_dictionary_uda_reads_by_name_and_grows_no_duct() -> anyhow::Result<()> {
    use e3d_io::record::descriptor::DescriptorValue;
    use e3d_model::hvac_tube::duct_departure_section;
    use e3d_model::route::RouteEnd;

    let service = E3dModelService::from_current().await?;
    anyhow::ensure!(
        service.uda.is_some(),
        "MDB 声明的字典库一个都没读出来，这条用例证明不了任何事"
    );
    let set = service.build_set(7997, None)?;

    // 读得出：E3D 的 `Q :HXYsize` 在这条支管上答 675 600。
    let branch = set.element(RefNo::new(24381, 59287));
    assert_eq!(
        branch.attribute(":HXYsize")?,
        Some(DescriptorValue::RealArray(vec![675.0, 600.0]))
    );

    // 一根也没多：这 7 个头槽位就是「接上 UDA 就会长出来」的全部。
    for word1 in [30297, 47065, 58284, 59287, 59302, 79980, 91034] {
        let container = set.element(RefNo::new(24381, word1));
        let grown = duct_departure_section(&RouteEnd::ContainerHead(container))?;
        anyhow::ensure!(
            grown.is_none(),
            "24381/{word1} 的头槽位长出了一节 E3D 不画的管身：{grown:?}"
        );
    }

    // 已经在画的那一支照旧：中段走的是构件自己的 `LSTU` 与离开 P 点，不碰 UDA。
    let departure = set.element(RefNo::new(24381, 30293));
    let section = duct_departure_section(&RouteEnd::MemberLeave {
        member: departure,
        ppoint: None,
    })?
    .context("TAPE 24381/30293 的离开侧断面")?;
    assert_eq!(section.source, "/RTUBE2 BOXI /RTUBE2-BOXI");
    match section.section {
        e3d_model::route::TubeSection::Rectangular {
            x_length, z_length, ..
        } => {
            assert_eq!((x_length, z_length), (1460.0, 1520.0));
        }
        other => anyhow::bail!("24381/30293 的中段断面变了：{other:?}"),
    }

    // 管道那一侧也数一遍：ZONE 24381/147826 的 13 条支管，E3D 导出 103 根隐式管身，
    // 引擎在 `e1745dc` 之后逐根对上（§4 / §5）。挂字典库不该动这个数。
    let pin = service.pin(7997)?;
    let session = service.source_session(pin)?;
    let index = scan_index(&pin.file, Some(session))?;
    let snapshot = generate_snapshot_from_set(
        &service.build_set(7997, Some(session))?,
        &index,
        RefNo::new(24381, 147826),
        &mut CatalogueMeshCache::default(),
    )?;
    let tubes = snapshot
        .elements
        .iter()
        .filter(|element| matches!(element.geometry_id, GeometryId::ImpliedTube { .. }))
        .count();
    assert_eq!(tubes, 103, "ZONE 24381/147826 的隐式管身根数变了");
    Ok(())
}


/// 头槽位「一根也没多」不只靠求值环境不挂设计元素——**把 BRAN 挂上也长不出来**。
///
/// 目录表达式里的 UDA 按字典的键求值（e3d-io `9508ac4`）：`/HRTUBE1-BOXI.PXLE` 写的键
/// `0x17EF4B61` 是 `AvevaCatalogue` 字典（acp7006）那条 `HXYsize` 的 `OLDKEY`，而支管的
/// `675 600` 存在本项目字典（ams5100）那条同名定义的键 `0x2652AB52` 下。六本字典按 CURD
/// 序合起来，键认成 acp 那条 → 对 BRAN 有效、元素上没值 → unset → 公式未解，印成 E3D
/// 的写法。这正是 E3D 自己对这些槽位报 `Catalogue error … unable to evaluate … PXLE`
/// 的落点；同一条支管 `Q :HXYsize` 却答 `675 600`。
/// GitHub #46 / #47 探针（只读真部署闭包）：同一个 CATA 库号在闭包里有几份文件时，三处各认哪一份——
/// sweep 观察（监控目录里按文件头认出的 CATA 经 `select_catalogue_candidates` + `catalogue_project_priority`
/// 选正本，数据面依赖行同一份清单）、目录版本核对（`model_source::source_file_lookup` = MDB 声明那份）、
/// 生成（`select_dependency_file`：目标 DESI 所在项目里有同类型副本就用它）。逐个 (DESI 项目, CATA) 打印，
/// 末行 `CATA_SELECTION_SUMMARY` 汇总；另数 sweep 观察得到、生成却解不出的未声明 CATA（#46）。
#[tokio::test]
#[ignore = "real MDB closure from DbOption.toml"]
async fn live_catalogue_file_selection_across_observation_reconcile_and_generation()
-> anyhow::Result<()> {
    use crate::data_interface::initialization_phase::{
        CatalogueCandidate, select_catalogue_candidates,
    };
    let same_file = |a: &Path, b: &Path| {
        a.to_string_lossy().to_ascii_lowercase() == b.to_string_lossy().to_ascii_lowercase()
    };
    let option = aios_core::get_db_option();
    let (pins, locator, project_files, _) = current_mdb_source_inventory()?;
    // 设计库按所在项目分组：生成时 `preferred_project` 就是它。
    let mut library_projects: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    for pin in pins
        .iter()
        .filter(|pin| crate::data_interface::model_source::is_element_db(&pin.db_type))
    {
        let dbnum = pin.dbnum as u32;
        if let Some((project, _)) = locator.file_of(dbnum) {
            library_projects
                .entry(project.to_ascii_lowercase())
                .or_default()
                .push(dbnum);
        }
    }
    // 观察那一份：与 sweep 同一个选主函数、同一个闭包项目序、同一个优先级配置。
    let plan = crate::data_interface::project_paths::plan_watch_dirs(option);
    let mut candidates = Vec::new();
    for dir in plan.dirs() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if !path.is_file() {
                continue;
            }
            let Ok(header) = crate::data_interface::db_file_header::DbFileHeader::read(&path)
            else {
                continue;
            };
            if !header.db_type.eq_ignore_ascii_case("CATA") {
                continue;
            }
            let Some(project) = crate::data_interface::project_paths::project_of_path(&path)
            else {
                continue;
            };
            candidates.push(CatalogueCandidate {
                project,
                dbnum: header.dbnum as u32,
                path,
            });
        }
    }
    let selection = select_catalogue_candidates(
        candidates.clone(),
        &crate::data_interface::project_paths::project_names(option),
        &crate::options::catalogue_project_priority(),
    );
    let observed: BTreeMap<u32, (String, PathBuf)> = selection
        .selected
        .iter()
        .map(|candidate| {
            (
                candidate.dbnum,
                (candidate.project.clone(), candidate.path.clone()),
            )
        })
        .collect();
    // 同号多份：生成能看见的副本（MDB 声明 + 遮蔽）与监控目录里的候选，按项目去重。
    let mut copies: BTreeMap<u32, BTreeSet<String>> = BTreeMap::new();
    for ((project, dbnum), file) in project_files.iter() {
        if file.db_type.eq_ignore_ascii_case("CATA") {
            copies.entry(*dbnum).or_default().insert(project.clone());
        }
    }
    for candidate in &candidates {
        copies
            .entry(candidate.dbnum)
            .or_default()
            .insert(candidate.project.to_ascii_lowercase());
    }
    let mut same_number = 0usize;
    let mut pairs = 0usize;
    let mut against_reconcile = 0usize;
    let mut against_observed = 0usize;
    for (&cata, projects) in copies.iter().filter(|(_, projects)| projects.len() > 1) {
        same_number += 1;
        let reconcile = crate::data_interface::model_source::source_file_lookup(cata)?;
        let observed_file = observed.get(&cata);
        let latest = |path: &Path| {
            crate::data_interface::model_source::latest_source_version_of_file(
                cata, "CATA", path,
            )
            .map(|version| version.sesno.to_string())
            .unwrap_or_else(|error| format!("? ({error})"))
        };
        println!(
            "CATA {cata}: copies in {projects:?}; observed {:?}; reconcile (MDB pin) {:?}",
            observed_file.map(|(project, path)| format!(
                "{project} {} @{}",
                path.display(),
                latest(path)
            )),
            reconcile
                .as_ref()
                .map(|(_, path)| format!("{} @{}", path.display(), latest(path))),
        );
        for ((project, dbnum), file) in project_files.iter() {
            if *dbnum == cata {
                println!(
                    "  copy {project}: {} @{}",
                    file.path.display(),
                    latest(&file.path)
                );
            }
        }
        for (project, libraries) in &library_projects {
            pairs += 1;
            let Some(generated) =
                select_dependency_file(&locator, &project_files, Some(project), cata)
            else {
                println!(
                    "  DESI project {project} ({} libs): generation resolves nothing",
                    libraries.len()
                );
                continue;
            };
            let off_reconcile = reconcile
                .as_ref()
                .is_none_or(|(_, path)| !same_file(path, &generated.path));
            let off_observed =
                observed_file.is_none_or(|(_, path)| !same_file(path, &generated.path));
            against_reconcile += usize::from(off_reconcile);
            against_observed += usize::from(off_observed);
            println!(
                "  DESI project {project} ({} libs, e.g. {:?}): generation reads {} {}{}{}",
                libraries.len(),
                &libraries[..libraries.len().min(3)],
                generated.project,
                generated.path.display(),
                if off_reconcile { " ≠reconcile" } else { "" },
                if off_observed { " ≠observed" } else { "" },
            );
        }
    }
    // #46：sweep 观察得到、MDB 没声明的 CATA——生成的 resolver 只认 MDB 声明的库，解不出它。
    let undeclared: Vec<String> = observed
        .iter()
        .filter(|(dbnum, _)| locator.db_type_of(**dbnum).is_none())
        .map(|(dbnum, (project, _))| format!("{dbnum}@{project}"))
        .collect();
    println!(
        "undeclared CATA observed by the sweep (generation cannot resolve them): {} {:?}",
        undeclared.len(),
        &undeclared[..undeclared.len().min(40)]
    );
    println!(
        "CATA_SELECTION_SUMMARY: DESI projects {} / CATA with >1 copy {same_number} / (DESI project, CATA) pairs {pairs} / generation != reconcile {against_reconcile} / generation != observed {against_observed} / observed {} / undeclared observed {} / selection blockers {}",
        library_projects.len(),
        observed.len(),
        undeclared.len(),
        selection.blockers.len()
    );
    Ok(())
}


#[tokio::test]
#[ignore = "real AMS 7997 + the project Dictionary databases"]
async fn ams7997_head_slot_expression_stays_unset_by_key_even_with_the_bran_attached()
-> anyhow::Result<()> {
    use e3d_io::db_param_env::DbElementParamEnv;
    use e3d_io::record::catalogue_eval::{AttributeNumber, ExpressionForm};
    use e3d_io::record::descriptor::DescriptorValue;

    let service = E3dModelService::from_current().await?;
    let set = service.build_set(7997, None)?;
    let dictionary = set
        .uda_catalog()
        .context("MDB 声明的字典库一个都没读出来")?;
    assert_eq!(
        dictionary
            .by_key(0x17EF_4B61)
            .map(|definition| definition.refno),
        Some(RefNo::new(15198, 55)),
        "目录写下的键该由 acp7006 的 /UDA/HVAC/HXYsize（OLDKEY）认下"
    );

    let branch = set.element(RefNo::new(24381, 59287));
    assert_eq!(
        branch.uda_by_key(0x2652_AB52)?,
        Some(DescriptorValue::RealArray(vec![675.0, 600.0])),
        "本项目字典那条键下有值"
    );
    assert_eq!(
        branch.uda_by_key(0x17EF_4B61)?,
        None,
        "目录指的那条键下没值"
    );

    let boxi = set
        .find_named(7002, "/HRTUBE1-BOXI")?
        .into_iter()
        .map(|refno| set.element(refno))
        .next()
        .context("/HRTUBE1-BOXI 在 acp7002 里")?;
    let attached = DbElementParamEnv::new(Some(branch), Some(boxi.clone()));
    assert_eq!(
        boxi.get_number("PXLE", &attached)?,
        AttributeNumber::Unresolved {
            form: ExpressionForm::Pml,
            text: Some("( :HXYsize[2 ] )".into()),
        }
    );
    Ok(())
}


#[test]
fn an_invalid_implied_tube_survives_projection_for_the_ui() {
    let root = RefNo::new(24383, 100);
    let branch = RefNo::new(24383, 73948);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((branch.word0, branch.word1), root),
    ]);
    let mut tube = baked_tube(branch, 0, "diagnostic_tube");
    tube.is_invalid_tubi = true;

    let (commit, _) = project_geometry_delta(7997, 42, vec![tube], Vec::new(), None, &owners)
        .expect("project invalid tube");

    assert!(commit.upserts[0].tube.as_ref().unwrap().invalid);
}


/// 任务 2.3 / R6.15：共用的 bake + project 与它取代的 Legacy 组合
/// `project_geometry_delta(…, bake_elements(…, None), [], None, …)` 产出逐位相同的记录与计数，
/// 不置位的取消标志与不给标志结果相同。
#[test]
fn project_historical_records_matches_the_legacy_bake_then_project() {
    let (elements, owners) = historical_fixture();
    let legacy_dir = tempfile::tempdir().unwrap();
    let (legacy, legacy_report) = project_geometry_delta(
        24383,
        7,
        bake_elements(elements, legacy_dir.path(), None).unwrap(),
        Vec::new(),
        None,
        &owners,
    )
    .unwrap();

    let shared_dir = tempfile::tempdir().unwrap();
    let shared = project_historical_records(
        24383,
        7,
        historical_fixture().0,
        &owners,
        shared_dir.path(),
        None,
    )
    .unwrap();
    assert_eq!(shared.records(), legacy.upserts.as_slice());
    assert_eq!(shared.commit.tube_branch_resets, legacy.tube_branch_resets);
    assert!(shared.commit.removals.is_empty() && shared.commit.receipt.is_none());
    assert_eq!(shared.report.upserted, legacy_report.upserted);
    assert_eq!(shared.report.mesh_ids, legacy_report.mesh_ids);
    assert_eq!(shared.report.baked_instances, legacy_report.baked_instances);

    let flag = std::sync::atomic::AtomicBool::new(false);
    let with_flag = project_historical_records(
        24383,
        7,
        historical_fixture().0,
        &owners,
        shared_dir.path(),
        Some(&flag),
    )
    .unwrap();
    assert_eq!(with_flag.into_records(), legacy.upserts);
}


/// 取消标志在 bake 每个元素之前查：置位后一个网格都不写，错误能按类型认出来。
#[test]
fn project_historical_records_stops_before_baking_once_cancelled() {
    let (elements, owners) = historical_fixture();
    let dir = tempfile::tempdir().unwrap();
    let flag = std::sync::atomic::AtomicBool::new(true);

    let error =
        project_historical_records(24383, 7, elements, &owners, dir.path(), Some(&flag))
            .unwrap_err();

    assert!(
        error
            .downcast_ref::<HistoricalProjectionCancelled>()
            .is_some(),
        "{error:#}"
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}


/// B/T2：bake 时房间判定看到的这件几何（`baked_room_input`）与它随后变成的投影记录（`project_geometry_delta`）
/// 在 `RoomInput` 的五格上**逐字相同**——构件（隐式管身挂容器）、标签（投影记录 id）、世界盒、网格 id、
/// 「网格 → 世界」（与投影记录的 `mesh_to_world()` 同一条公式）。三种形状各一例：烘焙实体、带标准图元的元素、
/// 带标准图元的隐式管身。而且那条公式对三种形状都是**本地摆放只乘一次**：烘焙实体 = 世界变换；标准图元元素
/// = 世界 × 本地；标准管身的本地摆放已由 `persisted_world_transform` 折进存下的世界变换，`mesh_to_world()`
/// 不再乘——此前两边一致地多乘了一次（`world × local × local`），判定点落在 Plant UI 画的网格之外，
/// 与库上 `tubi_relate` 行回读（实例变换单位阵）算出的边也对不上（2026-09-17 修）。
#[test]
fn bake_time_room_input_matches_the_projected_record() {
    use crate::fast_model::room_model::RoomInput;
    let root = RefNo::new(24383, 100);
    let branch = RefNo::new(24383, 73948);
    let equi = RefNo::new(24383, 200);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((branch.word0, branch.word1), root),
        ((equi.word0, equi.word1), root),
    ]);
    let world = DMat4::from_scale_rotation_translation(
        glam::DVec3::new(1.0, 1.0, 1.0),
        glam::DQuat::from_rotation_z(0.7),
        glam::DVec3::new(10.0, 20.0, 30.0),
    );
    let local = DMat4::from_scale(glam::DVec3::new(100.0, 100.0, 3000.0));
    let primitive = e3d_model::primitive_instance::PrimitiveInstance {
        key: e3d_model::primitive_instance::PrimitiveMeshKey::CylinderV3 { segments: 32 },
        local_transform: local,
    };
    let mut baked = baked_element(equi, "baked-mesh");
    baked.world = world;
    baked.world_bounds = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
    let mut canonical = baked_element(equi, "canonical-mesh");
    canonical.world = world;
    canonical.primitive_instance = Some(primitive.clone());
    canonical.local_bounds = Some([[0.0; 3], [1.0; 3]]);
    let mut tube = baked_tube(branch, 3, "tube-mesh");
    tube.world = world;
    tube.primitive_instance = Some(primitive.clone());
    tube.local_bounds = Some([[0.0; 3], [1.0; 3]]);

    for element in [baked, canonical, tube] {
        let shape = format!("{:?}", element.geometry_id);
        let placed_once = if element.primitive_instance.is_some() {
            world * local
        } else {
            world
        };
        let input = baked_room_input(
            &element.geometry_id,
            element.primitive_instance.as_ref(),
            element.world,
            element.world_bounds,
            &element.mesh_id,
        )
        .expect("bake-time room input");
        let (commit, _) =
            project_geometry_delta(24383, 42, vec![element], Vec::new(), None, &owners)
                .expect("project");
        let record = &commit.upserts[0];
        assert_eq!(input.element(), record.element(), "{shape}");
        assert_eq!(input.label(), record.label(), "{shape}");
        assert_eq!(input.world_bounds(), record.world_bounds());
        assert_eq!(input.mesh_id(), record.mesh_id());
        assert_eq!(
            input.mesh_to_world().to_cols_array(),
            record.mesh_to_world().to_cols_array(),
            "「网格 → 世界」同一条公式: {shape}"
        );
        // 「网格 → 世界」从落库的 f32 变换合成，与 f64 的摆放只比到 f32 精度。
        for (got, want) in record
            .mesh_to_world()
            .to_cols_array()
            .into_iter()
            .zip(placed_once.to_cols_array())
        {
            assert!(
                (got - want).abs() <= 1e-3 * (1.0 + want.abs()),
                "本地摆放只乘一次（标准管身的已折进存下的世界变换）: {shape}"
            );
        }
    }
}


/// B/T2 + T5 端到端（真几何、不连库）：一块 1000³ 的面板，两件 cube——完全在内的与跨在 x=1000 那一面上的；
/// `bake_element` 带计算器 → 边随 `BakedElement` 出来（跨边那件真走了点检查，用的是手上的网格），与随后
/// 变成的投影记录经 flush 路（`edges_for_record` 回读盘上 `.mesh`）算出的边**逐字相同**；`bake_snapshot`
/// 把全部构件与收拢后的边装进 `room`。算不出（面板网格缺）= 这件几何 `Err`、文案带「room membership」
/// ——生成 worker 据此把整根记死信、不发布（D2 失败前移）。
#[test]
fn baking_computes_the_same_room_edges_the_flush_would_and_fails_the_root_when_it_cannot() {
    use crate::fast_model::room_model::{
        RoomInput, RoomPanelMap, RoomPanels, box_mesh_for_test,
    };
    use crate::fast_model::room_resident::{
        MeshCache, ResidentForm, ResidentManifest, ResidentRoomModel,
    };
    let dir = tempfile::tempdir().unwrap();
    let mesh_dir = dir.path().to_path_buf();
    box_mesh_for_test(glam::Vec3::ZERO, glam::Vec3::splat(1000.))
        .ser_to_file(&mesh_dir.join("panel.mesh"))
        .unwrap();
    let panel_refno = RefNo::new(7000, 1);
    let panel: RefnoEnum = crate::data_interface::generation_root::refno_from_e3d(panel_refno);
    let calculator = |panel_mesh: &str| {
        let map = RoomPanelMap {
            rooms: vec![RoomPanels {
                room: "7000_2".into(),
                room_num: "R1".into(),
                panels: vec![panel],
            }],
            all_panels: std::collections::HashSet::from([panel]),
        };
        let panel_record = ProjectedGeometry {
            record_id: "7000_1".into(),
            geometry_id: GeometryId::Element {
                refno: "7000/1".into(),
            },
            source_refno: panel_refno,
            dbnum: 7000,
            source_sesno: 1,
            noun: "PANE".into(),
            mesh_id: panel_mesh.into(),
            world_transform: DMat4::IDENTITY,
            world_bounds: [[0.; 3], [1000.; 3]],
            ancestors: vec![],
            shape: ProjectedShape::Baked,
            tube: None,
        };
        let model = Arc::new(ResidentRoomModel::from_projection(
            ResidentManifest {
                form: ResidentForm::Latest,
                key: format!("fixture-{panel_mesh}"),
            },
            vec![],
            map,
            &[panel_record],
            Arc::<MeshCache>::default(),
        ));
        crate::fast_model::room_model::MemoryRoomCalculator::new(model, mesh_dir.clone())
            .expect("calculator")
    };
    let element_at = |seq: u32, center: glam::DVec3| {
        let world = DMat4::from_translation(center) * DMat4::from_rotation_z(0.31);
        let local = e3d_model::csg::Manifold::cube(200.0, 200.0, 200.0, true);
        let parts = vec![local.transform(&dmat4_to_affine4x3(world))];
        GeneratedElement {
            geometry_id: GeometryId::Element {
                refno: format!("8000/{seq}"),
            },
            refno: RefNo::new(8000, seq),
            noun: "EQUI".into(),
            is_invalid_tubi: false,
            name: None,
            solid: e3d_model::csg::Manifold::compose(&parts),
            parts: Some(parts),
            part_catalogue_nouns: Vec::new(),
            degenerate_parts: Vec::new(),
            part_record_repeats: Vec::new(),
            world,
            primitive_instance: None,
            analytic_primitive: None,
            negatives_applied: 0,
            own_ngms_cuts: 0,
            negatives_skipped: vec![],
            joint_cuts_explained: vec![],
            notes: vec![],
            backend: e3d_model::ModelingBackend::default(),
        }
    };
    let rooms = calculator("panel");

    let inside = bake_element(
        element_at(10, glam::DVec3::new(500., 500., 500.)),
        &mesh_dir,
        Some(&rooms),
    )
    .expect("bake inside");
    assert_eq!(inside.room_edges.len(), 1, "完全在内：一条边");
    assert_eq!(inside.room_edges[0].member.inside_count, 8);
    let straddling = bake_element(
        element_at(20, glam::DVec3::new(1000., 500., 500.)),
        &mesh_dir,
        Some(&rooms),
    )
    .expect("bake straddling");
    assert_eq!(straddling.room_edges.len(), 1, "跨在面板边上：点检查判进");
    assert!(straddling.room_edges[0].member.inside_count < 8);
    let outside = bake_element(
        element_at(30, glam::DVec3::new(3000., 500., 500.)),
        &mesh_dir,
        Some(&rooms),
    )
    .expect("bake outside");
    assert!(outside.room_edges.is_empty(), "盒都不交：没有边");

    // flush 路：同一件几何折成投影记录、回读盘上 .mesh 取点 → 边逐字相同。
    let root = RefNo::new(8000, 1);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((8000, 10), root),
        ((8000, 20), root),
        ((8000, 30), root),
    ]);
    for baked in [&inside, &straddling, &outside] {
        let expected = baked.room_edges.clone();
        let clone = BakedElement {
            geometry_id: baked.geometry_id.clone(),
            refno: baked.refno,
            noun: baked.noun.clone(),
            is_invalid_tubi: baked.is_invalid_tubi,
            world: baked.world,
            primitive_instance: baked.primitive_instance.clone(),
            mesh_id: baked.mesh_id.clone(),
            mesh_write: MeshWrite::Reused,
            mesh_triangles: baked.mesh_triangles,
            world_bounds: baked.world_bounds,
            local_bounds: baked.local_bounds,
            room_edges: Vec::new(),
        };
        let (commit, _) =
            project_geometry_delta(8000, 1, vec![clone], Vec::new(), None, &owners)
                .expect("project");
        let record = &commit.upserts[0];
        let from_flush = rooms
            .calculate_for_root(std::slice::from_ref(record))
            .unwrap();
        assert_eq!(
            crate::fast_model::room_model::merge_root_edges(expected),
            from_flush,
            "bake 时的边 == flush 回读算的边: {}",
            record.label()
        );
    }

    // 随根的那一份：全部构件在册、边收拢。
    let snapshot = bake_snapshot(
        GeneratedSnapshot {
            elements: vec![
                element_at(10, glam::DVec3::new(500., 500., 500.)),
                element_at(30, glam::DVec3::new(3000., 500., 500.)),
            ],
            owners: Arc::new(owners.clone()),
            report: Report::default(),
            visited: Vec::new(),
            point_sets: Vec::new(),
            marks: Vec::new(),
        },
        &mesh_dir,
        Some(&rooms),
    )
    .expect("bake snapshot");
    let room = snapshot.room.expect("带计算器就有随根的边");
    assert_eq!(room.generation, rooms.resident_generation());
    assert_eq!(
        room.elements,
        vec!["8000_10".to_string(), "8000_30".to_string()]
    );
    assert_eq!(room.edges.len(), 1);
    assert!(
        bake_snapshot(
            GeneratedSnapshot {
                elements: vec![element_at(10, glam::DVec3::new(500., 500., 500.))],
                owners: Arc::new(owners),
                report: Report::default(),
                visited: Vec::new(),
                point_sets: Vec::new(),
                marks: Vec::new(),
            },
            &mesh_dir,
            None,
        )
        .unwrap()
        .room
        .is_none(),
        "没给计算器 → 不带边，flush 现算"
    );

    // 算不出 = Err（D2）：面板网格缺、构件盒又与它相交 → 这件几何 Err，文案带「room membership」。
    let broken = calculator("missing-panel-mesh");
    let error = bake_element(
        element_at(40, glam::DVec3::new(500., 500., 500.)),
        &mesh_dir,
        Some(&broken),
    )
    .err()
    .expect("面板网格缺就算不出");
    let text = format!("{error:#}");
    assert!(
        text.contains("room membership of 8000_40 could not be computed")
            && text.contains("room panel mesh incomplete"),
        "{text}"
    );
}


/// 源码钉（B/T5）：bake 的 `Err`（含房间算不出）在 `produce_slices` 的消费侧是这一根的**死信**——进
/// `slice.failures`、不 `slice.push`、不发布（`BestEffortFallback`）；`Required` 才整批上抛。
#[test]
fn a_root_whose_rooms_cannot_be_computed_is_a_dead_letter_and_never_published() {
    let source = service_source().leak();
    let produce = source
        .split_once("pub(crate) async fn produce_slices(")
        .expect("produce_slices")
        .1;
    let produce = &produce[..produce
        .find("pub async fn persist_memory_batch(")
        .expect("consumer follows")];
    let dead_letter = produce
        .find("Err(error) if !matches!(failure_policy, GeometryFailurePolicy::Required) => {")
        .expect("非 Required 的 Err 臂");
    let arm = &produce[dead_letter..];
    let arm = &arm[..arm.find("Err(error) => {").expect("Required 臂紧随")];
    assert!(
        arm.contains("slice.failures.push((root, format!(\"{error:#}\")));")
            && !arm.contains("slice.push("),
        "bake Err = 这一根的死信，不进切片、不发布: {arm}"
    );
    let worker = source
        .split_once("fn spawn_generation_worker(")
        .expect("worker")
        .1;
    assert!(
        worker.contains("queue.store(slot, outcome);"),
        "worker 把 bake 的成败原样交给消费侧"
    );
}


/// 源码钉（B/T3）：随回执走的边只有**整根重生成**这一条路带——`bake_snapshot` 用那台计算器的代号把这一根全部
/// 构件与收拢后的边装成 `BakedSnapshot::room`，`persist_memory_batch` 把它挂到 `project_geometry_delta` 折出来的
/// 回执上；刚体前移（`published_via = "transform"`）与单元级局部发布（`"unit"`）的回执 `room: None`——它们没有整根
/// 的边，flush 时现算（Q5 兜底）。
#[test]
fn carried_room_edges_ride_only_on_the_regen_receipt() {
    let source = service_source().leak();
    fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
        let body = source.split_once(start).expect("函数头").1;
        let end = body
            .find("\n}\r\n")
            .or_else(|| body.find("\n}\n"))
            .expect("函数总有结尾");
        &body[..end]
    }
    let bake = function_body(source, "fn bake_snapshot(");
    assert!(
        bake.contains("carry_root_edges(")
            && bake.contains("rooms.resident_generation(),")
            && bake.contains("geometry_source_refno(&element.geometry_id)"),
        "bake_snapshot 用那台计算器的代号、这一根全部构件装随根的边: {bake}"
    );
    let consumer = source
        .split_once("pub async fn persist_memory_batch(")
        .expect("整根重生成的发布段")
        .1;
    let attach = consumer
        .find("receipt.room = carried_room;")
        .expect("挂到回执上");
    let project = consumer
        .find("project_geometry_delta(")
        .expect("折投影记录");
    assert!(project < attach, "先折回执再挂边");
    assert!(
        consumer[..attach].contains("let carried_room = snapshot.room;"),
        "边从 BakedSnapshot 上取"
    );
    // 刚体前移与单元级发布的回执不带边。
    for (path, marker) in [
        ("刚体前移", "published_via: \"transform\".into(),"),
        ("单元级发布", "published_via: \"unit\".into(),"),
    ] {
        let at = source
            .find(marker)
            .unwrap_or_else(|| panic!("{path} 的回执"));
        let after = &source[at + marker.len()..];
        let next = after.trim_start();
        assert!(
            next.starts_with("room: None,"),
            "{path} 的回执 room 必须是 None（没有整根的边，flush 现算）: {}",
            &after[..after.len().min(80)]
        );
    }
    assert_eq!(
        source.matches("receipt.room = carried_room;").count(),
        1,
        "只有整根重生成这一处挂边"
    );
}


/// 源码钉（B/T2）：bake 时的房间判定只走 `edges_for_record` + `world_points_of(&mesh, …)`——取点的是手上
/// **就要写盘的那份网格**，不是为算盒子折出来的 `world_mesh`（f64 → 与盘上回读差几个 ulp，会让贴面板边
/// 的点翻面）；输入配方只有 `baked_room_input` 一处，且与 `project_geometry_delta` 折投影记录用的
/// 同三个函数（`geometry_source_refno` / `geometry_record_id` / `persisted_world_transform`）；
/// 冻好的计算器沿 `produce_slices → spawn_generation_worker → bake_snapshot → bake_elements → bake_element`
/// 一路显式传递，工作线程里不许自己冻。
#[test]
fn bake_computes_room_edges_from_the_mesh_it_is_about_to_write() {
    // 生产段到内联的 `#[cfg(test)] mod tests {` 为止（1043 行那处 `#[path = …]` 只是外置测试声明，不截）。
    let source = service_source().leak();
    fn function_body<'a>(source: &'a str, start: &str) -> &'a str {
        let body = source.split_once(start).expect("函数头").1;
        let end = body
            .find("\n}\r\n")
            .or_else(|| body.find("\n}\n"))
            .expect("函数总有结尾");
        &body[..end]
    }
    let bake = function_body(source, "fn bake_element(");
    let edges = bake
        .find(".edges_for_record(&input, || {")
        .expect("逐元素判定走 edges_for_record");
    assert!(
        bake[edges..].contains("world_points_of(&mesh, input.mesh_to_world)"),
        "取点用手上就要写盘的那份 `mesh`: {bake}"
    );
    assert!(
        !bake.contains("world_mesh.vertices") && !bake.contains("world_points_of(&world_mesh"),
        "不许拿 f64 折出来的 world_mesh 取点: {bake}"
    );
    assert!(
        bake.contains("baked_room_input(") && bake.contains("room_edges,"),
        "输入配方只有 baked_room_input 一处、结果挂到 BakedElement.room_edges: {bake}"
    );
    assert!(
        bake.contains("room membership of {} could not be computed"),
        "失败文案与 flush 时 room_stage 同族、带「room membership」（D2）: {bake}"
    );
    let recipe = function_body(source, "fn baked_room_input(");
    let projection = function_body(source, "fn project_geometry_delta(");
    for shared in [
        "geometry_source_refno(",
        "geometry_record_id(",
        "persisted_world_transform(",
    ] {
        assert!(
            recipe.contains(shared) && projection.contains(shared),
            "bake 输入与投影记录共用 {shared}"
        );
    }
    assert!(
        recipe.contains("projected_mesh_to_world(")
            && projection.contains("world_bounds: element.world_bounds,"),
        "「网格 → 世界」经 room_model::projected_mesh_to_world；世界盒同一份"
    );
    for (function, carries) in [
        ("async fn produce_slices(", "rooms.clone(),"),
        (
            "fn spawn_generation_worker(",
            "bake_snapshot(snapshot, &mesh_dir, rooms.as_deref())",
        ),
        (
            "fn bake_snapshot(",
            "bake_elements(snapshot.elements, mesh_dir, rooms)",
        ),
        (
            "fn bake_elements(",
            "bake_element(element, mesh_dir, rooms)",
        ),
    ] {
        let body = function_body(source, function);
        assert!(
            body.contains(carries),
            "{function} 把冻好的计算器往下传: {body}"
        );
        assert!(
            !body.contains("frozen_room_calculator()"),
            "{function} 不许自己冻计算器（一任务一台）"
        );
    }
}


/// 本模块只生成、只写进程内投影。任何一处库句柄、SQL 片段或事务都是回退：
/// 落库是另一层适配器的事，从这里长回来的第一行 SQL 就是那条边界破了。
#[test]
fn the_generation_service_never_reaches_for_a_database() {
    let source = service_source();
    let production = production_half(&source);
    for forbidden in [
        "SUL_DB",
        "surrealdb",
        "type::thing",
        "UPSERT",
        "INSERT RELATION",
        "BEGIN TRANSACTION",
        "publication_transaction",
        "gen_root",
        "inst_relate",
        "tubi_relate",
    ] {
        assert!(
            !production.contains(forbidden),
            "生成入口不许认识数据库，却出现了 {forbidden}"
        );
    }
}


#[test]
fn baked_persistence_keeps_independent_parts_in_local_coordinates() {
    let world = DMat4::from_translation(glam::DVec3::new(100.0, 200.0, 300.0));
    let local_left = e3d_model::csg::Manifold::cube(20.0, 20.0, 20.0, true);
    let local_right = e3d_model::csg::Manifold::cube(20.0, 20.0, 20.0, true).transform(
        &dmat4_to_affine4x3(DMat4::from_translation(glam::DVec3::new(10.0, 0.0, 0.0))),
    );
    let parts = vec![
        local_left.transform(&dmat4_to_affine4x3(world)),
        local_right.transform(&dmat4_to_affine4x3(world)),
    ];
    let element = GeneratedElement {
        geometry_id: GeometryId::Element {
            refno: "1/2".into(),
        },
        refno: RefNo::new(1, 2),
        noun: "HELE".into(),
        is_invalid_tubi: false,
        name: None,
        solid: e3d_model::csg::Manifold::compose(&parts),
        parts: Some(parts),
        part_catalogue_nouns: Vec::new(),
        degenerate_parts: Vec::new(),
        part_record_repeats: Vec::new(),
        world,
        primitive_instance: None,
        analytic_primitive: None,
        negatives_applied: 0,
        own_ngms_cuts: 0,
        negatives_skipped: vec![],
        joint_cuts_explained: vec![],
        notes: vec![],
        backend: e3d_model::ModelingBackend::default(),
    };

    let mesh = local_generated_mesh(&element);

    assert_eq!(
        mesh.indices.len() / 3,
        24,
        "must not boolean-union the parts"
    );
    let bounds = mesh.aabb.expect("local baked mesh must have bounds");
    assert_eq!([bounds.mins.x, bounds.mins.y, bounds.mins.z], [-10.0; 3]);
    assert_eq!(
        [bounds.maxs.x, bounds.maxs.y, bounds.maxs.z],
        [20.0, 10.0, 10.0]
    );
}


#[test]
fn pure_translation_keeps_baked_catalogue_mesh_id() {
    fn element_at(translation: glam::DVec3) -> GeneratedElement {
        let world =
            DMat4::from_translation(translation) * DMat4::from_rotation_z(30_f64.to_radians());
        let local = e3d_model::csg::Manifold::cube(20.0, 20.0, 20.0, true);
        let parts = vec![local.transform(&dmat4_to_affine4x3(world))];
        GeneratedElement {
            geometry_id: GeometryId::Element {
                refno: "1/2".into(),
            },
            refno: RefNo::new(1, 2),
            noun: "VALV".into(),
            is_invalid_tubi: false,
            name: None,
            solid: e3d_model::csg::Manifold::compose(&parts),
            parts: Some(parts),
            part_catalogue_nouns: Vec::new(),
            degenerate_parts: Vec::new(),
            part_record_repeats: Vec::new(),
            world,
            primitive_instance: None,
            analytic_primitive: None,
            negatives_applied: 0,
            own_ngms_cuts: 0,
            negatives_skipped: vec![],
            joint_cuts_explained: vec![],
            notes: vec![],
            backend: e3d_model::ModelingBackend::default(),
        }
    }

    let before =
        local_generated_mesh(&element_at(glam::DVec3::new(-2685.11, -8478.79, 334.34)));
    let after = local_generated_mesh(&element_at(glam::DVec3::new(-2685.11, -8478.79, 659.34)));

    assert_eq!(baked_mesh_id(&before), baked_mesh_id(&after));
}


#[test]
fn every_incomplete_increment_bucket_blocks_publication() {
    let incident = e3d_model::pipeline::Incident {
        refno: "1/2".into(),
        noun: "TEST".into(),
        detail: "fixture".into(),
    };
    let mut report = IncrementReport::default();
    report.regen_failed.push(incident.clone());
    report.derived_failed.push(incident.clone());
    report.unresolved.push(incident.clone());
    report.derived_stale_unreadable.push(incident);
    assert_eq!(increment_failure_count(&report), 4);
}


/// 一根重投影的完整形状：碰过的分支先清管身，上一轮留下、这一轮没再生成的几何被删，
/// 新几何带着祖先链进存储，回执盖在根上。
#[test]
fn a_reprojected_root_resets_its_branch_tubes_and_drops_stale_geometry() {
    let store = ModelMemoryStore::default();
    let root = RefNo::new(24383, 100);
    let branch = RefNo::new(24383, 73948);
    // 祖先链走到「owner 不在索引里」为止，所以根自己也要在表里（指向自身）。
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((branch.word0, branch.word1), root),
        ((24383, 5), root),
        ((24383, 6), root),
    ]);

    let (first, _) = project_geometry_delta(
        7997,
        42,
        vec![
            baked_element(RefNo::new(24383, 5), "mesh_five"),
            baked_element(RefNo::new(24383, 6), "mesh_six"),
            baked_tube(branch, 0, "mesh_tube_a"),
        ],
        Vec::new(),
        None,
        &owners,
    )
    .expect("first projection");
    store.commit(ProjectionScope::Current, vec![first]);
    assert_eq!(
        store
            .geometry_ids_of_root(ProjectionScope::Current, 7997, root)
            .len(),
        3
    );

    // 第二轮：5 还在、6 没了、分支上换了一段新管身。
    let stale = store
        .geometry_ids_of_root(ProjectionScope::Current, 7997, root)
        .into_iter()
        .filter(|geometry_id| {
            matches!(geometry_id, GeometryId::Element { refno } if refno.contains("/6"))
        })
        .collect::<Vec<_>>();
    let (second, report) = project_geometry_delta(
        7997,
        43,
        vec![
            baked_element(RefNo::new(24383, 5), "mesh_five"),
            baked_tube(branch, 1, "mesh_tube_b"),
        ],
        stale,
        None,
        &owners,
    )
    .expect("second projection");
    assert_eq!((report.upserted, report.removed), (2, 1));
    assert_eq!(
        second.tube_branch_resets,
        vec![branch],
        "碰过的分支要整段重置，而不是逐段增删"
    );
    store.commit(ProjectionScope::Current, vec![second]);

    let records = store.records_of_root(ProjectionScope::Current, root);
    let mut meshes = records
        .iter()
        .map(|record| record.mesh_id.as_str())
        .collect::<Vec<_>>();
    meshes.sort_unstable();
    assert_eq!(meshes, vec!["mesh_five", "mesh_tube_b"]);
    assert!(
        records
            .iter()
            .all(|record| record.ancestors.contains(&packed_refno(root))),
        "每条记录都要带着到根的祖先链，按根查才捞得回来"
    );
    assert_eq!(
        store.published_sesno(ProjectionScope::Current, 7997),
        Some(43)
    );
}


/// ADR-080 D4：闸在产出之前。回执已在 T 的根是**重放**——跳过、按已完成计；回执比规划基线 S 新又不在 T 的根
/// **回退**整根 regen 并说明原因；两种都不叫生产方、不发布、投影一字不动。残缺 / 解析不了的根在闸之前
/// 就回退；生产方报错的根照 D8 回退并记原因。回执停在 S **之前**的根过闸（ADR-089 D7：未触根的常态，
/// 登录写的 DBMDAT 会话让每根都这样；2026-10-24 之前它被当成 drifted 挡回 regen）。
#[test]
fn the_unit_gate_sorts_replays_and_baseline_mismatches_before_anything_is_produced() {
    let store = ModelMemoryStore::default();
    let mesh_dir = unit_publish_mesh_dir();
    let replayed = RefNo::new(24383, 100); // 回执已在 T = 43
    let drifted = RefNo::new(24383, 200); // 回执在 44：比基线 S = 42 新又不在 T（被别的路径推过了头）
    let incomplete = RefNo::new(24383, 300); // 回执数与记录数对不上
    let failing = RefNo::new(24383, 400); // 停在 S，但生产方报错
    let behind = RefNo::new(24383, 500); // 回执停在 41（S 之前）：未触根，过闸、叫生产方
    seed_complete_root(&store, &mesh_dir, replayed, 43);
    seed_complete_root(&store, &mesh_dir, drifted, 44);
    seed_complete_root(&store, &mesh_dir, incomplete, 42);
    seed_complete_root(&store, &mesh_dir, failing, 42);
    seed_complete_root(&store, &mesh_dir, behind, 41);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            receipt: Some((
                incomplete,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: "counts-do-not-match".into(),
                    geometry_count: 99,
                    published_line_count: 0,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            ..ProjectionCommit::default()
        }],
    );
    let roots = [replayed, drifted, incomplete, failing, behind];
    let before = roots.map(|root| store.root_snapshot(ProjectionScope::Current, root));
    let mut units = roots
        .iter()
        .map(|root| UnitPublishUnit {
            root_refno: root.to_string(),
            source_start_sesno: 42,
            no_model_only: false,
        })
        .collect::<Vec<_>>();
    units.push(UnitPublishUnit {
        root_refno: "not-a-refno".into(),
        source_start_sesno: 42,
        no_model_only: false,
    });

    let mut produced = Vec::new();
    let mut published = 0;
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        &units,
        |_, root, _| {
            produced.push(root);
            anyhow::bail!("execute_plan: regen_failed for {root}")
        },
        |_| {
            published += 1;
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(report.replayed, vec![replayed.to_string()]);
    assert_eq!(report.completed, Vec::<String>::new());
    let reasons = report.fallbacks.into_iter().collect::<BTreeMap<_, _>>();
    let drifted_reason = &reasons[&drifted.to_string()];
    assert!(
        drifted_reason.contains("receipt at sesno 44")
            && drifted_reason.contains("baseline 42")
            && drifted_reason.contains("target 43")
            && drifted_reason.contains("falling back to regen"),
        "{drifted_reason}"
    );
    assert_eq!(reasons[&incomplete.to_string()], "projection incomplete");
    assert!(reasons[&failing.to_string()].contains("regen_failed"));
    assert!(
        reasons[&behind.to_string()].contains("regen_failed"),
        "停在基线之前的根过了闸，轮到生产方说话"
    );
    assert!(reasons["not-a-refno"].contains("unparsable root"));
    assert_eq!(
        produced,
        vec![failing, behind],
        "只有过了闸的根才会叫生产方；重放、比基线新、残缺的一件几何都不求"
    );
    assert_eq!(published, 0, "没有一根走到发布");
    for (root, snapshot) in roots.into_iter().zip(before) {
        assert_eq!(
            store.root_snapshot(ProjectionScope::Current, root),
            snapshot,
            "{root}: 没发布的根投影一字不动"
        );
    }
}


/// ADR-080 D4 / D5 / A4：回执停在 S 的根走成局部提交——`scope = Partial`、`published_via = "unit"`、
/// `source_sesno` 前移到 T、章由存储盖、没点名的那件原地不动（还停在旧会话上，正是 D3 放宽 `<=` 要接住的形状）。
/// 同一个计划再提一次：回执已在 T，闸判 `replayed`，生产方一次都不被叫到，投影一字不动。
#[test]
fn a_unit_root_on_its_baseline_publishes_a_partial_commit_and_replays_idempotently() {
    let store = ModelMemoryStore::default();
    let mesh_dir = unit_publish_mesh_dir();
    let root = RefNo::new(24383, 100);
    let owners = seed_complete_root(&store, &mesh_dir, root, 42);
    let unit = UnitPublishUnit {
        root_refno: root.to_string(),
        source_start_sesno: 42,
        no_model_only: false,
    };

    let stamped = std::cell::RefCell::new(Vec::new());
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unit),
        |_, produced_root, old_receipt| {
            assert_eq!(produced_root, root);
            assert_eq!(old_receipt.source_sesno, 42, "生产方拿到的是 S 上的旧回执");
            // 局部产出：106 重建、107 删掉、105 一个字不提。
            let (delta, _) = project_geometry_delta(
                7997,
                43,
                vec![baked_element(RefNo::new(24383, 106), "mesh_six_rebuilt")],
                vec![GeometryId::Element {
                    refno: RefNo::new(24383, 107).to_string(),
                }],
                None,
                &owners,
            )?;
            Ok(UnitDelta {
                tube_branch_resets: delta.tube_branch_resets,
                removals: delta.removals,
                upserts: delta.upserts,
                ..UnitDelta::default()
            })
        },
        |commits| {
            assert_eq!(commits.len(), 1);
            let commit = &commits[0];
            assert_eq!(
                commit.scope,
                CommitScope::Partial,
                "局部提交必须自报 Partial（D2）"
            );
            let (_, placeholder) = commit.receipt.as_ref().expect("局部提交也盖章");
            assert_eq!(placeholder.source_sesno, 43);
            assert_eq!(placeholder.published_via, "unit");
            assert!(
                placeholder.manifest_hash.is_empty() && placeholder.geometry_count == 0,
                "执行体不自己算章，两格留给存储在写锁里盖（D5）"
            );
            stamped
                .borrow_mut()
                .extend(store.try_commit_current(commits));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.completed, vec![root.to_string()]);
    assert!(report.replayed.is_empty() && report.fallbacks.is_empty());

    let records = store.records_of_root(ProjectionScope::Current, root);
    let mut meshes = records
        .iter()
        .map(|record| record.mesh_id.as_str())
        .collect::<Vec<_>>();
    meshes.sort_unstable();
    assert_eq!(
        meshes,
        vec!["mesh_five", "mesh_six_rebuilt"],
        "106 换了、107 没了、105 还在"
    );
    let untouched = records
        .iter()
        .find(|record| record.mesh_id == "mesh_five")
        .unwrap();
    assert_eq!(
        untouched.source_sesno, 42,
        "没点名的那件停在旧会话上——D3 放宽 `<=` 接的就是它"
    );
    let receipt = store
        .receipt(ProjectionScope::Current, root)
        .expect("receipt");
    assert_eq!(
        (receipt.source_sesno, receipt.published_via.as_str()),
        (43, "unit")
    );
    assert_eq!(
        (receipt.manifest_hash.clone(), receipt.geometry_count),
        manifest_hash(&records).unwrap(),
        "章是存储按提交之后的整根盖的"
    );
    assert_eq!(stamped.borrow().as_slice(), &[(root, receipt.clone())]);
    assert!(
        store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir),
        "局部提交之后这根仍是完整的：数对得上、mesh 都在"
    );

    // A4：同一个计划连提第二次。回执已在 T，闸判重放；生产方与发布口一次都不该被叫到。
    let before = store.root_snapshot(ProjectionScope::Current, root);
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unit),
        |_, _, _| panic!("重放不该再要产出"),
        |_| panic!("重放不该再发布"),
    )
    .unwrap();
    assert_eq!(report.replayed, vec![root.to_string()]);
    assert!(report.completed.is_empty() && report.fallbacks.is_empty());
    assert_eq!(
        store.root_snapshot(ProjectionScope::Current, root),
        before,
        "A4：第二次提交投影一字不动"
    );
}


/// ADR-080 D10：带 `no_model_only` 提示的根，生产方回一份**空** delta，执行体照样以 `Partial` 发出去
/// ——一件几何都不动（三条记录原地、`source_sesno` 停在 S），回执推到 T、章按原记录重算逐字不变，
/// `receipt_only` 点名它；同一份计划再提是重放。不带提示的根回出空 delta 是生产方的 bug：回退、不发。
#[test]
fn a_no_model_only_root_publishes_an_empty_partial_that_only_advances_the_receipt() {
    let store = ModelMemoryStore::default();
    let mesh_dir = unit_publish_mesh_dir();
    let root = RefNo::new(24383, 800);
    seed_complete_root(&store, &mesh_dir, root, 42);
    let receipt_at_s = store.receipt(ProjectionScope::Current, root).unwrap();
    let records_at_s = store.records_of_root(ProjectionScope::Current, root);
    assert_eq!(records_at_s.len(), 3);

    // 不带提示：空 delta 不许当「没变」发。
    let unhinted = UnitPublishUnit {
        root_refno: root.to_string(),
        source_start_sesno: 42,
        no_model_only: false,
    };
    let before = store.root_snapshot(ProjectionScope::Current, root);
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unhinted),
        |_, _, _| Ok(UnitDelta::default()),
        |_| panic!("空 delta 没有 no_model_only 提示不该发布"),
    )
    .unwrap();
    assert!(report.completed.is_empty() && report.receipt_only.is_empty());
    assert_eq!(report.fallbacks.len(), 1);
    let reason = &report.fallbacks[0].1;
    assert!(
        reason.contains("not planned as no_model_only")
            && reason.contains("falling back to regen"),
        "{reason}"
    );
    assert_eq!(store.root_snapshot(ProjectionScope::Current, root), before);

    // 带提示：空 Partial 发出去，只推回执。
    let hinted = UnitPublishUnit {
        no_model_only: true,
        ..unhinted.clone()
    };
    let mut published = Vec::new();
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&hinted),
        |unit, produced_root, old_receipt| {
            assert!(unit.no_model_only);
            assert_eq!(produced_root, root);
            assert_eq!(old_receipt.source_sesno, 42);
            Ok(UnitDelta::default())
        },
        |commits| {
            assert_eq!(commits.len(), 1);
            let commit = &commits[0];
            assert_eq!(commit.scope, CommitScope::Partial);
            assert!(
                commit.upserts.is_empty()
                    && commit.removals.is_empty()
                    && commit.tube_branch_resets.is_empty(),
                "空清单：不插、不删、不重写管段"
            );
            let (_, placeholder) = commit.receipt.as_ref().expect("回执照盖");
            assert_eq!(
                (placeholder.source_sesno, placeholder.published_via.as_str()),
                (43, "unit")
            );
            published.extend(store.try_commit_current(commits));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.completed, vec![root.to_string()]);
    assert_eq!(
        report.receipt_only,
        vec![root.to_string()],
        "只推回执的根单列出来，供回执 / 面板观测"
    );
    assert!(report.replayed.is_empty() && report.fallbacks.is_empty());

    let records = store.records_of_root(ProjectionScope::Current, root);
    assert_eq!(
        records, records_at_s,
        "一件几何都没动，`source_sesno` 停在 S"
    );
    let receipt = store.receipt(ProjectionScope::Current, root).unwrap();
    assert_eq!(
        (receipt.source_sesno, receipt.published_via.as_str()),
        (43, "unit")
    );
    assert_eq!(
        (receipt.manifest_hash.as_str(), receipt.geometry_count),
        (
            receipt_at_s.manifest_hash.as_str(),
            receipt_at_s.geometry_count
        ),
        "章按原记录重算，与 S 上的逐字相同"
    );
    assert_eq!(published.as_slice(), &[(root, receipt.clone())]);
    assert!(store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir));

    // 再提一次：重放。
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&hinted),
        |_, _, _| panic!("重放不该再要产出"),
        |_| panic!("重放不该再发布"),
    )
    .unwrap();
    assert_eq!(report.replayed, vec![root.to_string()]);
}


/// ADR-080 D10 的典型形状——**零记录的根**（HANG / SUPPO 那类没有 builder 的根，Q6 语料里 9172 个多算根有
/// 8486 个是它）：回执 `geometry_count = 0`、投影按定义完整。空 delta 对它**不是**「删空」（D2 那条判据
/// 只看真删了东西的清单），照样只推回执；显式删除 / 整段重写才按可能删空回退。
#[test]
fn an_empty_partial_on_a_zero_record_root_is_not_an_emptied_root() {
    // 判据本身：什么都不删的空清单不算「可能删空」，零记录的根也一样。
    assert!(!partial_delta_may_empty_the_root(&UnitDelta::default(), 0));
    assert!(!partial_delta_may_empty_the_root(&UnitDelta::default(), 3));
    assert!(partial_delta_may_empty_the_root(
        &UnitDelta {
            removals: vec!["x".into()],
            ..UnitDelta::default()
        },
        1
    ));
    assert!(partial_delta_may_empty_the_root(
        &UnitDelta {
            tube_branch_resets: vec![RefNo::new(24383, 1)],
            ..UnitDelta::default()
        },
        0
    ));
    assert!(!partial_delta_may_empty_the_root(
        &UnitDelta {
            removals: vec!["x".into()],
            ..UnitDelta::default()
        },
        2
    ));

    // 执行体上走一遍：零记录的根、回执停在 S。
    let store = ModelMemoryStore::default();
    let mesh_dir = unit_publish_mesh_dir();
    let root = RefNo::new(24383, 900);
    let (empty_hash, zero) = manifest_hash(&[]).unwrap();
    assert_eq!(zero, 0);
    store.commit(
        ProjectionScope::Current,
        vec![ProjectionCommit {
            receipt: Some((
                root,
                RootReceipt {
                    source_sesno: 42,
                    model_target: None,
                    manifest_hash: empty_hash.clone(),
                    geometry_count: 0,
                    published_line_count: 0,
                    published_via: "regen".into(),
                    room: None,
                },
            )),
            ..ProjectionCommit::default()
        }],
    );
    assert!(
        store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir),
        "零记录 + 回执数 0 = 完整"
    );
    let unit = UnitPublishUnit {
        root_refno: root.to_string(),
        source_start_sesno: 42,
        no_model_only: true,
    };
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unit),
        |_, _, _| Ok(UnitDelta::default()),
        |commits| {
            store.try_commit_current(commits);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        report.completed,
        vec![root.to_string()],
        "{:?}",
        report.fallbacks
    );
    assert_eq!(report.receipt_only, vec![root.to_string()]);
    let receipt = store.receipt(ProjectionScope::Current, root).unwrap();
    assert_eq!(receipt.source_sesno, 43);
    assert_eq!(
        (receipt.manifest_hash, receipt.geometry_count),
        (empty_hash, 0),
        "零记录的章就是空清单的章"
    );
    let records = store.records_of_root(ProjectionScope::Current, root);
    assert!(records.is_empty(), "零记录的根照旧零记录");
}


/// ADR-080 D10 生产方守卫 [`root_touched_only_by_no_model_candidates`]：只看两个方向（候选就是根、
/// 候选的 T 端 / S 端链经过根），根之上的候选不算；名下候选全是 `no_model` 且至少一个才成立。
///
/// 层级（T 端）：ZONE 1 ─┬─ EQUI 10（根）─── BOX 11 / SUBE 12
///                     └─ EQUI 20（根）─── BOX 21
/// S 端另有 BOX 13 在 EQUI 10 下（T 端删了）。
#[test]
fn the_producer_guard_attributes_ledger_candidates_to_the_root_by_owner_chain() {
    let e = |n: u32| RefNo::new(24383, n);
    let key = |n: u32| (24383u32, n);
    let owners_t = BTreeMap::from([
        (key(1), e(1)),
        (key(10), e(1)),
        (key(11), e(10)),
        (key(12), e(10)),
        (key(20), e(1)),
        (key(21), e(20)),
    ]);
    let mut owners_s = owners_t.clone();
    owners_s.insert(key(13), e(10));
    let guard = |dispositions: &[((u32, u32), Disposition)]| {
        root_touched_only_by_no_model_candidates(dispositions, e(10), &owners_s, &owners_t)
    };

    // 名下一个只戳的候选：成立。候选就是根自己：成立。
    guard(&[(key(11), Disposition::NoModel)]).unwrap();
    guard(&[(key(10), Disposition::NoModel)]).unwrap();
    // 别的根名下的候选不算进来；根之上（ZONE 1）的 RolledUp 候选也不算——两个都不拦。
    guard(&[
        (key(11), Disposition::NoModel),
        (key(21), Disposition::RolledUp),
        (key(1), Disposition::RolledUp),
    ])
    .unwrap();
    // 名下有一个 RolledUp / Unresolved：不成立，点名它。
    let err = guard(&[
        (key(11), Disposition::NoModel),
        (key(12), Disposition::RolledUp),
    ])
    .unwrap_err()
    .to_string();
    assert!(
        err.contains("24383/12") && err.contains("RolledUp"),
        "{err}"
    );
    let err = guard(&[(key(12), Disposition::Unresolved)])
        .unwrap_err()
        .to_string();
    assert!(err.contains("Unresolved"), "{err}");
    // T 端删掉的 BOX 13 只在 S 端链上：照样归到这根名下。
    let err = guard(&[
        (key(11), Disposition::NoModel),
        (key(13), Disposition::RolledUp),
    ])
    .unwrap_err()
    .to_string();
    assert!(err.contains("24383/13"), "{err}");
    // 一个都归不到：不成立。
    let err = guard(&[(key(21), Disposition::NoModel)])
        .unwrap_err()
        .to_string();
    assert!(err.contains("no ledger candidate is attributed"), "{err}");
    assert!(guard(&[]).is_err());
}


/// ADR-080 D6 / 实施约束 4 的三条判据，直接对门本身：不重置就带段、重置了没账、账与段数不符，
/// 三种都拦；重置 + 有账 + 段数对上才放行。只数段数，`route_ordinal` 有洞不算错（退化槽位本就不出几何）。
#[test]
fn the_tube_segment_gate_rejects_unreset_unaccounted_and_short_branches() {
    let root = RefNo::new(24383, 600);
    let branch = RefNo::new(24383, 621);
    let branch_key = (branch.word0, branch.word1);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((branch.word0, branch.word1), root),
    ]);
    let segments = |ordinals: &[u32]| {
        project_geometry_delta(
            7997,
            43,
            ordinals
                .iter()
                .map(|ordinal| baked_tube(branch, *ordinal, &format!("mesh_t{ordinal}")))
                .collect(),
            Vec::new(),
            None,
            &owners,
        )
        .expect("tube projection")
        .0
        .upserts
    };

    // ① 带了段、没重置：旧段会留在新段旁边。
    let unreset = UnitDelta {
        upserts: segments(&[0, 1]),
        tube_segments: BTreeMap::from([(branch_key, 2)]),
        ..UnitDelta::default()
    };
    let reason = tube_segment_completeness(&unreset).unwrap_err();
    assert!(reason.contains("without resetting the branch"), "{reason}");

    // ② 重置了、没账：核不了。
    let unaccounted = UnitDelta {
        tube_branch_resets: vec![branch],
        upserts: segments(&[0, 1]),
        ..UnitDelta::default()
    };
    let reason = tube_segment_completeness(&unaccounted).unwrap_err();
    assert!(reason.contains("no segment count declared"), "{reason}");

    // ③ 重置了、有账、少一段：正是 D6 要拦的静默丢管。只重置不带段（纯删一段）也是这一档。
    let short = UnitDelta {
        tube_branch_resets: vec![branch],
        upserts: segments(&[0]),
        tube_segments: BTreeMap::from([(branch_key, 2)]),
        ..UnitDelta::default()
    };
    let reason = tube_segment_completeness(&short).unwrap_err();
    assert!(
        reason.contains("carries 1 tube segment(s), plan expects 2"),
        "{reason}"
    );
    let reset_only = UnitDelta {
        tube_branch_resets: vec![branch],
        tube_segments: BTreeMap::from([(branch_key, 2)]),
        ..UnitDelta::default()
    };
    assert!(
        tube_segment_completeness(&reset_only)
            .unwrap_err()
            .contains("carries 0 tube segment(s), plan expects 2")
    );

    // ④ 放行：重置 + 有账 + 段数对上。序号 0 / 2 有洞（1 号槽位退化）不算错。
    let complete = UnitDelta {
        tube_branch_resets: vec![branch],
        upserts: segments(&[0, 2]),
        tube_segments: BTreeMap::from([(branch_key, 2)]),
        ..UnitDelta::default()
    };
    assert_eq!(tube_segment_completeness(&complete), Ok(()));
    // 没触到任何管身的局部提交与门无关。
    assert_eq!(tube_segment_completeness(&UnitDelta::default()), Ok(()));
    // 账上说 0 段（容器在 T 端退休）且只重置不带段：合法的整段清空。
    let retired = UnitDelta {
        tube_branch_resets: vec![branch],
        tube_segments: BTreeMap::from([(branch_key, 0)]),
        ..UnitDelta::default()
    };
    assert_eq!(tube_segment_completeness(&retired), Ok(()));
}


/// ADR-080 A3：构造缺一段的 `Partial`，执行体必须在产出与提交之间回退 regen 并报出原因，**不得**发布——
/// 两段旧管身原地不动。补齐那一段再来，同一条 BRAN 就走成局部提交。
#[test]
fn a_partial_delta_missing_one_tube_segment_falls_back_before_publishing() {
    let store = ModelMemoryStore::default();
    let mesh_dir = unit_publish_mesh_dir();
    let root = RefNo::new(24383, 700);
    let branch = RefNo::new(24383, 721);
    let branch_key = (branch.word0, branch.word1);
    let element = RefNo::new(24383, 705);
    let owners = BTreeMap::from([
        ((root.word0, root.word1), root),
        ((branch.word0, branch.word1), root),
        ((element.word0, element.word1), root),
    ]);
    for mesh in ["mesh_e", "mesh_t0", "mesh_t1", "mesh_t0_new", "mesh_t1_new"] {
        std::fs::write(mesh_dir.join(format!("{mesh}.mesh")), b"fixture").unwrap();
    }
    let (mut seed, _) = project_geometry_delta(
        7997,
        42,
        vec![
            baked_element(element, "mesh_e"),
            baked_tube(branch, 0, "mesh_t0"),
            baked_tube(branch, 1, "mesh_t1"),
        ],
        Vec::new(),
        None,
        &owners,
    )
    .expect("seed");
    let (manifest, geometry_count) = manifest_hash(&seed.upserts).unwrap();
    seed.receipt = Some((
        root,
        RootReceipt {
            source_sesno: 42,
            model_target: None,
            manifest_hash: manifest,
            geometry_count,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        },
    ));
    store.commit(ProjectionScope::Current, vec![seed]);
    let unit = UnitPublishUnit {
        root_refno: root.to_string(),
        source_start_sesno: 42,
        no_model_only: false,
    };
    let rebuilt_segments = |ordinals: &[u32]| -> anyhow::Result<UnitDelta> {
        let (delta, _) = project_geometry_delta(
            7997,
            43,
            ordinals
                .iter()
                .map(|ordinal| baked_tube(branch, *ordinal, &format!("mesh_t{ordinal}_new")))
                .collect(),
            Vec::new(),
            None,
            &owners,
        )?;
        Ok(UnitDelta {
            tube_branch_resets: delta.tube_branch_resets,
            removals: delta.removals,
            upserts: delta.upserts,
            // 生产方另记的账：这条 BRAN 在 T 端有两段。
            tube_segments: BTreeMap::from([(branch_key, 2)]),
            ..UnitDelta::default()
        })
    };

    // 只带了 0 号段：门拦下，回退，不发。
    let before = store.root_snapshot(ProjectionScope::Current, root);
    let mut published = 0;
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unit),
        |_, _, _| rebuilt_segments(&[0]),
        |_| {
            published += 1;
            Ok(())
        },
    )
    .unwrap();
    assert!(report.completed.is_empty() && report.replayed.is_empty());
    assert_eq!(report.fallbacks.len(), 1);
    let (fallen, reason) = &report.fallbacks[0];
    assert_eq!(fallen, &root.to_string());
    assert!(
        reason.contains("tube segment completeness")
            && reason.contains(&format!("BRAN {branch}"))
            && reason.contains("carries 1 tube segment(s), plan expects 2")
            && reason.contains("falling back to regen"),
        "{reason}"
    );
    assert_eq!(published, 0, "缺段的局部清单一个字都不许发");
    assert_eq!(
        store.root_snapshot(ProjectionScope::Current, root),
        before,
        "两段旧管身原地不动，回执还停在 S"
    );

    // 补齐两段：同一条 BRAN 走成局部提交，旧段被整段换掉，元素没人提、原地不动。
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        43,
        std::slice::from_ref(&unit),
        |_, _, _| rebuilt_segments(&[0, 1]),
        |commits| {
            store.try_commit_current(commits);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(report.completed, vec![root.to_string()]);
    let mut meshes = store
        .records_of_root(ProjectionScope::Current, root)
        .into_iter()
        .map(|record| record.mesh_id)
        .collect::<Vec<_>>();
    meshes.sort_unstable();
    assert_eq!(meshes, vec!["mesh_e", "mesh_t0_new", "mesh_t1_new"]);
    let receipt = store.receipt(ProjectionScope::Current, root).unwrap();
    assert_eq!((receipt.source_sesno, receipt.geometry_count), (43, 3));
}


/// ADR-080 D6 第一条：产出里每一条 removal 都要回溯到子计划（`remove` / 画不出的 `regenerate` /
/// 派生旧键）。多出来的一条就是 `execute_plan` 在别处推出了删除——局部提交下等于静默丢件。
#[test]
fn a_removal_that_does_not_trace_back_to_the_plan_is_refused() {
    let branch = RefNo::new(24383, 21);
    let stale = GeometryId::ImpliedTube {
        container_refno: branch.to_string(),
        route_ordinal: 0,
        from_refno: "24383/10".into(),
        to_refno: "24383/20".into(),
    };
    let sets = RootPlanSets {
        regenerate: BTreeSet::from([(24383, 5)]),
        remove: BTreeSet::from([(24383, 6)]),
        derived_stale: BTreeSet::from([stale.clone()]),
        retired_containers: BTreeSet::new(),
    };
    let element = |n: u32| GeometryId::Element {
        refno: RefNo::new(24383, n).to_string(),
    };
    // 三处合法来源都放行：删除的单元、画不出而被擦掉的重建单元、派生旧键。
    removals_trace_back_to_the_plan(&sets, &[element(6), element(5), stale.clone()]).unwrap();
    removals_trace_back_to_the_plan(&sets, &[]).unwrap();
    // 计划里没提过的单元 / 别的容器的旧键：拒收，原因点名那一条。
    let err = removals_trace_back_to_the_plan(&sets, &[element(6), element(7)]).unwrap_err();
    assert!(err.to_string().contains("24383/7"), "{err:#}");
    let other = GeometryId::ImpliedTube {
        container_refno: RefNo::new(24383, 22).to_string(),
        route_ordinal: 0,
        from_refno: "24383/10".into(),
        to_refno: "24383/20".into(),
    };
    let err = removals_trace_back_to_the_plan(&sets, &[other]).unwrap_err();
    assert!(err.to_string().contains("24383/22"), "{err:#}");
}


/// ADR-080 D8 ① ② / Q4：退化成整库重建的窗计划切出来的子计划是空产出，不许当「没变」发；计划期有读挂的
/// 一窗也不许。两种都在叫 `execute_plan` 之前拦下。
#[test]
fn a_degraded_or_unreadable_window_plan_admits_no_partial_publish() {
    let clean = WindowPlanSets {
        key: WindowPlanKey::new(8000, Path::new("ams8000_0001"), 10, 11),
        regenerate: BTreeSet::from([(24383, 5)]),
        remove: BTreeSet::new(),
        regenerate_derived: BTreeSet::new(),
        derived_stale: BTreeSet::new(),
        regenerate_marks: BTreeSet::new(),
        remove_marks: BTreeSet::new(),
        full_rebuild: None,
        unreadable: 0,
        dispositions: Vec::new(),
        inputs: None,
    };
    clean.admits_partial_publish().unwrap();

    let degraded = WindowPlanSets {
        key: WindowPlanKey::new(8000, Path::new("ams8000_0001"), 10, 11),
        regenerate: BTreeSet::new(),
        remove: BTreeSet::new(),
        regenerate_derived: BTreeSet::new(),
        derived_stale: BTreeSet::new(),
        regenerate_marks: BTreeSet::new(),
        remove_marks: BTreeSet::new(),
        full_rebuild: Some("candidates 30000 > max_candidates 20000".into()),
        unreadable: 0,
        dispositions: Vec::new(),
        inputs: None,
    };
    let err = degraded.admits_partial_publish().unwrap_err().to_string();
    assert!(
        err.contains("full rebuild") && err.contains("max_candidates"),
        "{err}"
    );

    let unreadable = WindowPlanSets {
        unreadable: 2,
        ..clean
    };
    let err = unreadable.admits_partial_publish().unwrap_err().to_string();
    assert!(err.contains("2 unreadable"), "{err}");
}


/// ADR-080 生产方守卫 3：只有 `design.session` / `design.digest` 前移是局部发布该看到的那一格；
/// 目录会话、模板、生成器指纹、细分档任何一格变了都不是一窗 DESI 差分能覆盖的。
#[test]
fn a_target_change_outside_the_design_window_disqualifies_a_partial_delta() {
    let file = |dbnum: u32, db_type: &str, session: u32, digest: &str| ModelFileTarget {
        dbnum,
        db_type: db_type.into(),
        file: format!("{db_type}-{dbnum}"),
        session,
        digest: digest.into(),
    };
    let published = ModelTarget {
        project: "AMS".into(),
        design: file(8000, "DESI", 42, "design@42"),
        catalogue: vec![file(7000, "CATA", 9, "cata@9")],
        template_attlib_digest: "attlib".into(),
        generator_fingerprint: "gen-v1".into(),
        tessellation_profile: "e3d-default-v1".into(),
    };
    let mut advanced = published.clone();
    advanced.design = file(8000, "DESI", 43, "design@43");
    assert!(
        same_target_outside_the_design_window(&published, &advanced),
        "设计文件的会话与摘要前移正是设计窗该带来的变化"
    );
    let mut catalogue_moved = advanced.clone();
    catalogue_moved.catalogue = vec![file(7000, "CATA", 10, "cata@10")];
    assert!(!same_target_outside_the_design_window(
        &published,
        &catalogue_moved
    ));
    // 本窗设计改动引进的新目录依赖（生成途中才懒开）同样不是局部清单记得下的。
    let mut catalogue_added = advanced.clone();
    catalogue_added
        .catalogue
        .push(file(7010, "CATA", 3, "cata7010@3"));
    assert!(!same_target_outside_the_design_window(
        &published,
        &catalogue_added
    ));
    let mut generator_changed = advanced.clone();
    generator_changed.generator_fingerprint = "gen-v2".into();
    assert!(!same_target_outside_the_design_window(
        &published,
        &generator_changed
    ));
    let mut template_changed = advanced.clone();
    template_changed.template_attlib_digest = "attlib-2".into();
    assert!(!same_target_outside_the_design_window(
        &published,
        &template_changed
    ));
    let mut tessellation_changed = advanced;
    tessellation_changed.tessellation_profile = "fine".into();
    assert!(!same_target_outside_the_design_window(
        &published,
        &tessellation_changed
    ));
}


/// 同一个文件两种写法不是「变了」：冻结源服务钉的是 `canonicalize` 过的 `\\?\D:\…`，普通 MDB 服务记项目清单里的
/// `D:\…`——8023 2026-10-24 `db-20261024-200916-000003` 就是这一格把刚体前移拒成 regen（GitHub #64）。摘要、会话、
/// 库号任一不同仍是变了；回退理由要点名是哪一格。
#[test]
fn the_windows_verbatim_prefix_is_not_a_target_difference() {
    let file =
        |dbnum: u32, db_type: &str, path: &str, session: u32, digest: &str| ModelFileTarget {
            dbnum,
            db_type: db_type.into(),
            file: path.into(),
            session,
            digest: digest.into(),
        };
    let published = ModelTarget {
        project: "AMS".into(),
        design: file(
            8000,
            "DESI",
            r"\\?\D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001",
            692,
            "design@692",
        ),
        catalogue: vec![file(
            7000,
            "CATA",
            r"\\?\D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7000_0001",
            9,
            "cata@9",
        )],
        template_attlib_digest: "attlib".into(),
        generator_fingerprint: "gen-v1".into(),
        tessellation_profile: "e3d-default-v1".into(),
    };
    let mut current = published.clone();
    current.design = file(
        8000,
        "DESI",
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001",
        694,
        "design@694",
    );
    current.catalogue[0].file =
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7000_0001".into();
    assert!(
        same_target_outside_the_design_window(&published, &current),
        "{}",
        describe_target_difference(&published, &current)
    );
    assert_eq!(
        describe_target_difference(&published, &current),
        "no difference"
    );
    let receipt = receipt_at(692, Some(published.clone()));
    rigid_motion_target_at(&receipt, current.clone(), 694)
        .expect("the verbatim prefix alone must not refuse rigid motion");

    // 真变了仍要拦，而且说得出是哪一格。
    let mut catalogue_moved = current.clone();
    catalogue_moved.catalogue[0].session = 10;
    catalogue_moved.catalogue[0].digest = "cata@10".into();
    let error = rigid_motion_target_at(&receipt, catalogue_moved, 694).unwrap_err();
    let text = format!("{error:#}");
    assert!(text.contains("immutable target changed"), "{text}");
    assert!(
        text.contains("catalogue CATA 7000: session 9 -> 10, digest cata@9 -> cata@10"),
        "{text}"
    );
    let mut other_file = current;
    other_file.design.file = r"D:\elsewhere\ams8000_0001".into();
    assert!(
        describe_target_difference(&published, &other_file)
            .starts_with("design file DESI 8000"),
        "{}",
        describe_target_difference(&published, &other_file)
    );
}


#[test]
fn plain_file_path_strips_only_the_verbatim_prefix() {
    assert_eq!(
        plain_file_path(Path::new(r"\\?\D:\proj\ams000\ams8000_0001")),
        r"D:\proj\ams000\ams8000_0001"
    );
    assert_eq!(
        plain_file_path(Path::new(r"\\?\UNC\server\share\ams000\ams8000_0001")),
        r"\\server\share\ams000\ams8000_0001"
    );
    assert_eq!(
        plain_file_path(Path::new(r"D:\proj\ams000\ams8000_0001")),
        r"D:\proj\ams000\ams8000_0001"
    );
    assert_eq!(
        plain_file_path(Path::new("/srv/ams000/ams8000_0001")),
        "/srv/ams000/ams8000_0001"
    );
}


/// ADR-080 真库探针（手动）：一窗 S→T 里挑一根 regen 根，S 端整根重算灌进本地投影当基线（回执停在 S、
/// 目标是 S 的），再走单元级发布（真生产方 [`UnitDeltaProducer`] → 执行体），最后与 T 端整根重算比
/// **整根 `manifest_hash`**（D9 ①：逐字相同；不等时按 `geometry_id` 逐条报差异）。
///
/// 旋钮：`AIOS_UNIT_PUBLISH_PROBE_DBNUM`（默认 8000）、`AIOS_UNIT_PUBLISH_PROBE_WINDOW=S:T`（默认该库
/// 最新两个会话）、`AIOS_UNIT_PUBLISH_PROBE_ROOT=a/b`（默认：规划器 regen 名单里第一根 S 端也有的）、
/// `AIOS_UNIT_PUBLISH_PROBE_FILE=<DESI 文件>`（MDB 没声明的语料库挂成额外的 DESI pin，目录依赖仍经当前 MDB 解；
/// Q6 那六个库要配 `DB_OPTION_FILE=db_options/DbOption-aps.toml`）。D10 的分桶随 `AIOS_MODEL_UNIT_LEVEL_PUBLISH=1`
/// **且三条级联同开**（`AIOS_MODEL_STRUCTURAL_CONNECTION_CASCADE=1` / `AIOS_MODEL_CABLE_ENDPOINT_CASCADE=1` /
/// `AIOS_MODEL_DESIGN_REFERENCE_CASCADE=1`，用户 0917 拍板「级联关着 ⇒ D10 不分桶」）收候选表——缺一个候选表为空、
/// `no_model_only` 恒假，空子计划照旧回退。
/// 要配置好的 MDB（`from_current`）与 E3D 模板目录。烘焙写的是真 mesh 目录（内容寻址，与整根重算同一处）。
#[tokio::test]
#[ignore = "manual live: needs the configured MDB and the E3D template directory; run with --ignored --nocapture"]
async fn probe_unit_publish_one_root_against_regen() -> anyhow::Result<()> {
    use std::time::Instant;

    use crate::data_interface::generation_root::{
        enumerate_generation_roots, refno_to_e3d, resolve_delivery_unit_types,
    };
    use crate::data_interface::window_root_plan::{
        PersistedRoot, WindowRootSources, plan_window_roots,
    };
    use e3d_io::engine::ReadOnlyEngine;

    let env_u32 = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
    };
    let dbnum = env_u32("AIOS_UNIT_PUBLISH_PROBE_DBNUM").unwrap_or(8000);
    let mut service = E3dModelService::from_current().await?;
    // `AIOS_UNIT_PUBLISH_PROBE_FILE=<DESI 文件>`：MDB 没声明的语料库（Q6 那六个库都是）挂成一枚
    // 额外的 DESI pin，目录依赖仍经当前 MDB 的定位器解——文件所属项目的 CATA / PROP 得在 MDB 里。
    if let Ok(file) = std::env::var("AIOS_UNIT_PUBLISH_PROBE_FILE") {
        use crate::data_interface::direct_store::DbPin;

        let file = PathBuf::from(file);
        anyhow::ensure!(file.is_file(), "{} is not a file", file.display());
        service.pins.retain(|pin| pin.dbnum != dbnum as i32);
        service.pins.push(DbPin {
            dbnum: dbnum as i32,
            db_type: "DESI".into(),
            file,
            sesno: None,
        });
    }
    let pin = service.pin(dbnum)?;
    let (base_sesno, target_sesno) = match std::env::var("AIOS_UNIT_PUBLISH_PROBE_WINDOW") {
        Ok(window) => {
            let (base, target) = window
                .split_once(':')
                .context("AIOS_UNIT_PUBLISH_PROBE_WINDOW=S:T")?;
            (base.trim().parse::<u32>()?, target.trim().parse::<u32>()?)
        }
        Err(_) => {
            // 引擎给的是新→旧序：[0] 最新。
            let sessions: Vec<u32> = ReadOnlyEngine::open(&pin.file)?
                .sessions()?
                .iter()
                .map(|session| session.session_id)
                .collect();
            anyhow::ensure!(
                sessions.len() >= 2,
                "{} has fewer than two sessions",
                pin.file.display()
            );
            (sessions[1], sessions[0])
        }
    };
    println!(
        "probe dbnum={dbnum} file={} window {base_sesno}→{target_sesno}",
        pin.file.display()
    );

    let base = generation_input(&service, dbnum, base_sesno)?;
    let target = generation_input(&service, dbnum, target_sesno)?;
    let unit_types = resolve_delivery_unit_types(&[]);
    let sources = WindowRootSources::collect(
        &pin.file,
        base_sesno,
        target_sesno,
        &base.set,
        &target.set,
        &unit_types,
        &[],
    )?;
    let roots_s: Vec<PersistedRoot> =
        enumerate_generation_roots(&base.set, &base.index.roots, &unit_types)?
            .into_iter()
            .map(|root| PersistedRoot {
                refno: root.root,
                noun: root.noun,
            })
            .collect();
    let impact = sources.impact(&roots_s);
    let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
    println!(
        "planner: regen roots {} degraded {:?}",
        plan.regen.len(),
        plan.degraded
    );
    // D10 分桶：探针没有进程内账本，S 端根全算安定。候选表随 `model_unit_level_publish` 开关收集——
    // 开关关着（没设 `AIOS_MODEL_UNIT_LEVEL_PUBLISH=1`）时表空、一根都判不出来，探针照旧走老路。
    let settled: BTreeSet<_> = roots_s.iter().map(|root| root.refno).collect();
    let no_model_only = sources.no_model_only(&roots_s, &settled, &impact, &plan);
    println!(
        "planner: no_model_only roots {} of regen {} (D10; unit-level switch {}; candidates {})",
        no_model_only.roots.len(),
        plan.regen.len(),
        crate::options::model_unit_level_publish(),
        sources.rigid.candidates.len()
    );
    for root in &no_model_only.roots {
        println!("  no_model_only {}", root.to_pdms_str());
    }
    let root = match std::env::var("AIOS_UNIT_PUBLISH_PROBE_ROOT") {
        Ok(text) => parse_refno(&text)?,
        Err(_) => {
            let at_s = roots_s
                .iter()
                .map(|root| {
                    let refno = refno_to_e3d(root.refno);
                    (refno.word0, refno.word1)
                })
                .collect::<BTreeSet<_>>();
            plan.regen
                .iter()
                .map(|root| refno_to_e3d(root.root))
                .find(|root| at_s.contains(&(root.word0, root.word1)))
                .context(
                    "no regen root that also exists at S; pass AIOS_UNIT_PUBLISH_PROBE_ROOT",
                )?
        }
    };
    let noun = plan
        .regen
        .iter()
        .find(|candidate| refno_to_e3d(candidate.root) == root)
        .map(|candidate| candidate.noun.clone())
        .unwrap_or_default();
    println!("root {root} `{noun}`");

    // 基线：S 端整根重算 → 本地投影，回执停在 S、目标是 S 的（生产方要拿它核设计窗之外没变）。
    let store = ModelMemoryStore::default();
    let mesh_dir = service.mesh_dir.clone();
    let mut cache = CatalogueMeshCache::default();
    let regen_at = |sesno: u32,
                    input: &GenerationInput,
                    cache: &mut CatalogueMeshCache|
     -> anyhow::Result<(ProjectionCommit, usize)> {
        let snapshot = generate_snapshot_from_set(&input.set, &input.index, root, cache)?;
        anyhow::ensure!(
            snapshot.report.failed.is_empty(),
            "regen at {sesno} has {} failed element(s)",
            snapshot.report.failed.len()
        );
        let owners = snapshot.owners.clone();
        let baked = bake_snapshot(snapshot, &mesh_dir, None)?;
        let count = baked.elements.len();
        let (commit, _) =
            project_geometry_delta(dbnum, sesno, baked.elements, Vec::new(), None, &owners)?;
        Ok((commit, count))
    };
    let clock = Instant::now();
    let (mut seed, seed_count) = regen_at(base_sesno, &base, &mut cache)?;
    let regen_s_secs = clock.elapsed().as_secs_f64();
    let (seed_hash, seed_geometry_count) = manifest_hash(&seed.upserts)?;
    seed.receipt = Some((
        root,
        RootReceipt {
            source_sesno: base_sesno,
            model_target: Some(service.model_target(
                dbnum,
                base_sesno,
                &base.dependency_sessions,
            )?),
            manifest_hash: seed_hash,
            geometry_count: seed_geometry_count,
            published_line_count: 0,
            published_via: "regen".into(),
            room: None,
        },
    ));
    store.commit(ProjectionScope::Current, vec![seed]);
    anyhow::ensure!(
        store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir),
        "seed projection incomplete"
    );
    println!(
        "seed@{base_sesno}: {seed_count} element(s), {seed_geometry_count} manifest entries, {regen_s_secs:.2}s"
    );

    // 单元路：真生产方 + 执行体（无锁本体；探针自己就是唯一写者）。
    let clock = Instant::now();
    let mut producer = UnitDeltaProducer::open(&service, dbnum, base_sesno, target_sesno)?;
    let plan_secs = clock.elapsed().as_secs_f64();
    let (planned_regenerate, planned_remove, planned_derived) = producer.planned();
    println!(
        "window plan: regenerate {planned_regenerate} remove {planned_remove} derived {planned_derived} ({plan_secs:.2}s)"
    );
    let root_enum = crate::data_interface::generation_root::refno_from_e3d(root);
    let root_no_model_only = no_model_only.roots.contains(&root_enum);
    if let Some((_, reason)) = no_model_only
        .rejected
        .iter()
        .find(|(candidate, _)| refno_to_e3d(*candidate) == root)
    {
        println!("root is not no_model_only: {reason}");
    }
    let unit = UnitPublishUnit {
        root_refno: root.to_string(),
        source_start_sesno: base_sesno,
        no_model_only: root_no_model_only,
    };
    let delta_shape = std::cell::RefCell::new((0usize, 0usize, 0usize));
    let clock = Instant::now();
    let report = republish_roots_by_unit_delta_on(
        &store,
        &mesh_dir,
        target_sesno,
        std::slice::from_ref(&unit),
        |unit, root, old_receipt| producer.produce(root, old_receipt, unit.no_model_only),
        |commits| {
            let commit = &commits[0];
            *delta_shape.borrow_mut() = (
                commit.upserts.len(),
                commit.removals.len(),
                commit.tube_branch_resets.len(),
            );
            store.try_commit_current(commits);
            Ok(())
        },
    )?;
    let unit_secs = clock.elapsed().as_secs_f64();
    println!(
        "unit path: completed {:?} (receipt-only {:?}) replayed {:?} fallbacks {:?} ({unit_secs:.2}s); delta upserts / removals / branch resets = {:?}",
        report.completed,
        report.receipt_only,
        report.replayed,
        report.fallbacks,
        delta_shape.borrow()
    );

    // 对拍：T 端整根重算的章。
    let clock = Instant::now();
    let (regen_t, regen_t_count) = regen_at(target_sesno, &target, &mut cache)?;
    let regen_t_secs = clock.elapsed().as_secs_f64();
    let (regen_hash, regen_geometry_count) = manifest_hash(&regen_t.upserts)?;
    println!(
        "regen@{target_sesno}: {regen_t_count} element(s), {regen_geometry_count} manifest entries, {regen_t_secs:.2}s"
    );
    if report.completed.is_empty() {
        println!("root did not go the unit path (replayed / fell back); no parity to check");
        return Ok(());
    }
    let receipt = store
        .receipt(ProjectionScope::Current, root)
        .context("receipt")?;
    let records = store.records_of_root(ProjectionScope::Current, root);
    println!(
        "unit receipt: sesno {} via {} count {} hash {}",
        receipt.source_sesno,
        receipt.published_via,
        receipt.geometry_count,
        receipt.manifest_hash
    );
    println!("regen hash:   {regen_hash}");
    if receipt.manifest_hash != regen_hash {
        let unit_entries = records
            .iter()
            .map(manifest_entry)
            .collect::<anyhow::Result<BTreeMap<String, Value>>>()?;
        let regen_entries = regen_t
            .upserts
            .iter()
            .map(manifest_entry)
            .collect::<anyhow::Result<BTreeMap<String, Value>>>()?;
        for key in unit_entries
            .keys()
            .chain(regen_entries.keys())
            .collect::<BTreeSet<_>>()
        {
            match (unit_entries.get(key), regen_entries.get(key)) {
                (Some(unit), Some(regen)) if unit == regen => {}
                (Some(_), Some(_)) => println!("DIFF    {key}"),
                (Some(_), None) => println!("EXTRA   {key} (unit path has it, regen does not)"),
                (None, Some(_)) => println!("MISSING {key} (regen has it, unit path does not)"),
                (None, None) => unreachable!(),
            }
        }
    }
    assert_eq!(
        receipt.geometry_count, regen_geometry_count,
        "geometry_count"
    );
    assert_eq!(
        receipt.manifest_hash, regen_hash,
        "D9 ①：单元路与 regen 路的整根 manifest_hash 必须逐字相同"
    );
    println!(
        "PARITY OK: unit path == regen@{target_sesno} for root {root} `{noun}` ({} records); unit {unit_secs:.2}s (plan {plan_secs:.2}s) vs regen {regen_t_secs:.2}s",
        records.len()
    );
    Ok(())
}


/// ADR-066 验收 1 的**生产记录半边** = S4b 计划 §5 门 3（手动，真库）：钉一窗 S→T、开着 `model_transform_cheap_path`
/// 跑生产同款选根 + 刚体分桶（`WindowRootSources::collect` → `impact` → `plan_window_roots` → `rigid_motion`），对每个
/// 判成 transform 的根：S 端整根重算灌进本地投影当基线（回执停在 S、目标是 S 的），走**真执行体**
/// （[`E3dModelService::republish_roots_by_rigid_motion_on`]：闸 → pin@T 目标核对 → `republish_records` + 盒闭包 → 回执），
/// 再与 T 端整根重算的投影记录逐条比。**判死三条**（§5 门 3，09-20 改口）：`record_id` 集合相同；`world_transform`
/// 逐元素 `|Δ| < 1e-9`；`world_bounds` 逐分量 `|Δ| ≤ max(1e-3 mm, 2·ulp_f32(max(|a|,|b|) + |t_c|))`——1e-3 是绝对底线，
/// 坐标量级上去了按 f32 ulp 放行（两边各自舍入最多 2 ulp；`t_c` 是该记录命中锚点的平移在这一分量上的值）。`mesh_id`：
/// Canonical 按 id 判死；Baked **一律按内容判**——id 不等时读两份网格，顶点数同、顶点 / 法线最大偏差 < 1e-3、索引逐位同
/// 记 `DRIFT`（CAS id 漂、几何同，观察项），否则判死。`manifest_hash` 相等只作观察项。另核 D4 回执：`source_sesno == T`、
/// `published_via == "transform"`、`model_target` 与 regen@T 会落的那份逐字段相等。另印每根盒差的最大值与该量级下
/// f32 的 ulp、以及「≥ 1e-3 mm 但被 ulp 臂放过」的分量数——改口前后的差别就在这一格。
///
/// 旋钮：`AIOS_TRANSFORM_WINDOW=S:T`（必填）、`AIOS_RIGID_PROBE_DBNUM`（默认 8000）、`AIOS_RIGID_PROBE_FILE`（MDB 没声明的
/// 库挂成额外 DESI pin）、`AIOS_RIGID_PROBE_ROOTS=w0/w1,…`（只执行这几根；嵌套根共有记录时用它挑最内层）；
/// 开关 `AIOS_MODEL_TRANSFORM_CHEAP_PATH=1` 必须开，否则分桶为空。要配置好的 MDB（`from_current`）
/// 与 E3D 模板目录；烘焙写真 mesh 目录（内容寻址，与整根重算同一处）。
#[tokio::test]
#[ignore = "manual live: AIOS_TRANSFORM_WINDOW=S:T on the configured MDB with AIOS_MODEL_TRANSFORM_CHEAP_PATH=1; run with --ignored --nocapture"]
async fn probe_rigid_motion_gate3_for_window() -> anyhow::Result<()> {
    use std::time::Instant;

    use crate::data_interface::generation_root::{
        enumerate_generation_roots, resolve_delivery_unit_types,
    };
    use crate::data_interface::rigid_motion::pure_translation;
    use crate::data_interface::window_root_plan::{
        PersistedRoot, WindowRootSources, plan_window_roots,
    };

    let env_u32 = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
    };
    let dbnum = env_u32("AIOS_RIGID_PROBE_DBNUM").unwrap_or(8000);
    anyhow::ensure!(
        crate::options::model_transform_cheap_path(),
        "set AIOS_MODEL_TRANSFORM_CHEAP_PATH=1: with the switch off the planner classifies nothing"
    );
    let window = std::env::var("AIOS_TRANSFORM_WINDOW")
        .context("AIOS_TRANSFORM_WINDOW=S:T is required")?;
    let (base_sesno, target_sesno) = {
        let (base, target) = window
            .split_once(':')
            .context("AIOS_TRANSFORM_WINDOW=S:T")?;
        (base.trim().parse::<u32>()?, target.trim().parse::<u32>()?)
    };
    let mut service = E3dModelService::from_current().await?;
    if let Ok(file) = std::env::var("AIOS_RIGID_PROBE_FILE") {
        use crate::data_interface::direct_store::DbPin;

        let file = PathBuf::from(file);
        anyhow::ensure!(file.is_file(), "{} is not a file", file.display());
        service.pins.retain(|pin| pin.dbnum != dbnum as i32);
        service.pins.push(DbPin {
            dbnum: dbnum as i32,
            db_type: "DESI".into(),
            file,
            sesno: None,
        });
    }
    let pin = service.pin(dbnum)?;
    println!(
        "probe dbnum={dbnum} file={} window {base_sesno}→{target_sesno}",
        pin.file.display()
    );

    // 生产同款选根 + 刚体分桶（探针没有进程内账本：S 端根全算安定）。
    let base = generation_input(&service, dbnum, base_sesno)?;
    let target = generation_input(&service, dbnum, target_sesno)?;
    let unit_types = resolve_delivery_unit_types(&[]);
    let sources = WindowRootSources::collect(
        &pin.file,
        base_sesno,
        target_sesno,
        &base.set,
        &target.set,
        &unit_types,
        &[],
    )?;
    let roots_s: Vec<PersistedRoot> =
        enumerate_generation_roots(&base.set, &base.index.roots, &unit_types)?
            .into_iter()
            .map(|root| PersistedRoot {
                refno: root.root,
                noun: root.noun,
            })
            .collect();
    let impact = sources.impact(&roots_s);
    let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
    let settled: BTreeSet<_> = roots_s.iter().map(|root| root.refno).collect();
    let rigid = sources.rigid_motion(&roots_s, &settled, &impact);
    println!(
        "planner: regen {} degraded {:?} | transform {} rejected {} | placement candidates {}",
        plan.regen.len(),
        plan.degraded,
        rigid.transform.len(),
        rigid.rejected.len(),
        sources.rigid.candidates.len()
    );
    for (root, reason) in rigid.rejected.iter().take(10) {
        println!("  rejected {} : {reason}", root.to_pdms_str());
    }
    anyhow::ensure!(
        !rigid.transform.is_empty(),
        "no root classified transform in {base_sesno}→{target_sesno}"
    );
    // `AIOS_RIGID_PROBE_ROOTS=w0/w1,w0/w1`：只把这几根交给执行体（嵌套根共有记录时挑最内层那根，
    // 把「两根各乘一次 Δ」与几何 / f32 的题分开量）；不给 = 规划器判成 transform 的全部。
    let only_roots: Option<BTreeSet<String>> =
        std::env::var("AIOS_RIGID_PROBE_ROOTS").ok().map(|value| {
            value
                .split(',')
                .map(|root| root.trim().to_string())
                .filter(|root| !root.is_empty())
                .collect()
        });
    let units: Vec<RigidMotionUnit> = rigid
        .transform
        .iter()
        .map(|(root, anchors)| RigidMotionUnit {
            root_refno: root.to_pdms_str(),
            source_start_sesno: base_sesno,
            anchors: anchors.clone(),
        })
        .filter(|unit| {
            only_roots
                .as_ref()
                .is_none_or(|roots| roots.contains(&unit.root_refno))
        })
        .collect();
    if let Some(roots) = &only_roots {
        println!(
            "  AIOS_RIGID_PROBE_ROOTS={roots:?}: executing {} of {} transform root(s)",
            units.len(),
            rigid.transform.len()
        );
        anyhow::ensure!(
            !units.is_empty(),
            "none of AIOS_RIGID_PROBE_ROOTS was classified transform"
        );
    }
    for unit in &units {
        let shapes = unit
            .anchors
            .iter()
            .map(|anchor| match pure_translation(&anchor.delta) {
                Some(t) => format!(
                    "{} t=({:.3}, {:.3}, {:.3})",
                    anchor.refno.to_pdms_str(),
                    t.x,
                    t.y,
                    t.z
                ),
                None => format!("{} rotation", anchor.refno.to_pdms_str()),
            })
            .collect::<Vec<_>>();
        println!("  transform {} anchors {:?}", unit.root_refno, shapes);
    }

    // 基线：每根 S 端整根重算 → 本地投影，回执停在 S、目标是 S 的。
    let store = ModelMemoryStore::default();
    let mesh_dir = service.mesh_dir.clone();
    let mut cache = CatalogueMeshCache::default();
    // 两端整根重算里画不出的件（生成器本来就画不出的那几件）不拦对拍，只记——与全语料单元级对拍同一口径：
    // 生产路照样按已画出的件发布（`partial_roots`），刚体前移挪的也只是这些记录。两端画不出的不是同一批时，
    // 逐条比对自然对不上（多一条 / 少一条），照样判红。
    let regen_at = |root: RefNo,
                    sesno: u32,
                    input: &GenerationInput,
                    cache: &mut CatalogueMeshCache|
     -> anyhow::Result<(ProjectionCommit, usize)> {
        let snapshot = generate_snapshot_from_set(&input.set, &input.index, root, cache)?;
        let failed = snapshot.report.failed.len();
        if failed > 0 {
            println!(
                "  regen of {root} at {sesno}: {failed} element(s) failed to evaluate (kept out of both sides)"
            );
        }
        let owners = snapshot.owners.clone();
        let baked = bake_snapshot(snapshot, &mesh_dir, None)?;
        let (commit, _) =
            project_geometry_delta(dbnum, sesno, baked.elements, Vec::new(), None, &owners)?;
        Ok((commit, failed))
    };
    // 两端都先整根重算完再落款：目录会话表是生成时按需填的（`E3dDbResolver` 开到哪个目录库才登记哪个），
    // `model_target` 的 `catalogue` 列就是「此刻表里有什么」——逐根边生成边落款，早生成的根落款里目录少几行，
    // 与 regen@T 的落款比就是假阴性。表填满之后 S / T 两端各算一次，所有根共用。
    let clock = Instant::now();
    let mut seeds = Vec::new();
    let mut regen_t_by_root = BTreeMap::<String, ProjectionCommit>::new();
    let mut failed_elements = (0usize, 0usize);
    for unit in &units {
        let root = parse_refno(&unit.root_refno)?;
        let (seed, seed_failed) = regen_at(root, base_sesno, &base, &mut cache)?;
        let (regen_t, target_failed) = regen_at(root, target_sesno, &target, &mut cache)?;
        failed_elements.0 += seed_failed;
        failed_elements.1 += target_failed;
        seeds.push((root, unit.root_refno.clone(), seed));
        regen_t_by_root.insert(unit.root_refno.clone(), regen_t);
    }
    let target_at_s = service.model_target(dbnum, base_sesno, &base.dependency_sessions)?;
    let target_at_t = service.model_target(dbnum, target_sesno, &target.dependency_sessions)?;
    // 嵌套根（STRU ⊃ FRMW ⊃ SBFR 一类）名下记录互相包含：`records_of_root` 按祖先链取，两根共有的记录
    // 会被两根各处理一遍。先把重叠数出来，对拍失败时好归因。
    let seed_ids: Vec<(String, BTreeSet<String>)> = seeds
        .iter()
        .map(|(_, root_refno, seed)| {
            (
                root_refno.clone(),
                seed.upserts
                    .iter()
                    .map(|record| record.record_id.clone())
                    .collect(),
            )
        })
        .collect();
    let mut shared_records = BTreeMap::<String, usize>::new();
    for (i, (root_a, ids_a)) in seed_ids.iter().enumerate() {
        for (root_b, ids_b) in seed_ids.iter().skip(i + 1) {
            let shared = ids_a.intersection(ids_b).count();
            if shared > 0 {
                println!(
                    "  NESTED  {root_a} ∩ {root_b}: {shared} shared record(s) (both roots will republish them)"
                );
                *shared_records.entry(root_a.clone()).or_default() += shared;
                *shared_records.entry(root_b.clone()).or_default() += shared;
            }
        }
    }
    for (root, _, mut seed) in seeds {
        let (hash, count) = manifest_hash(&seed.upserts)?;
        seed.receipt = Some((
            root,
            RootReceipt {
                source_sesno: base_sesno,
                model_target: Some(target_at_s.clone()),
                manifest_hash: hash,
                geometry_count: count,
                published_line_count: 0,
                published_via: "regen".into(),
                room: None,
            },
        ));
        store.commit(ProjectionScope::Current, vec![seed]);
        anyhow::ensure!(
            store.root_projection_complete(ProjectionScope::Current, root, &mesh_dir),
            "seed projection of {root} incomplete"
        );
    }
    println!(
        "seed@{base_sesno}: {} root(s) regenerated into the local projection; regen@{target_sesno} reference ready ({:.2}s); nested roots sharing records: {}",
        units.len(),
        clock.elapsed().as_secs_f64(),
        shared_records.len()
    );

    // 真执行体（无锁本体；探针自己是唯一写者），发布口直接提交本地投影。
    let clock = Instant::now();
    let report = service.republish_roots_by_rigid_motion_on(
        &store,
        dbnum,
        target_sesno,
        &units,
        |commits| {
            store.try_commit_current(commits);
            Ok(())
        },
    )?;
    let transform_secs = clock.elapsed().as_secs_f64();
    println!(
        "executor: completed {:?} replayed {:?} fallbacks {:?} ({transform_secs:.2}s)",
        report.completed, report.replayed, report.fallbacks
    );

    // 门 3：与 T 端整根重算的投影记录逐条比。
    let mut failures = Vec::new();
    let mut total_ulp_arm_passes = 0usize;
    let mut total_drift = 0usize;
    let clock = Instant::now();
    for root_refno in &report.completed {
        let root = parse_refno(root_refno)?;
        let unit = units
            .iter()
            .find(|unit| &unit.root_refno == root_refno)
            .context("unit of a completed root")?;
        let pure = unit
            .anchors
            .iter()
            .all(|anchor| pure_translation(&anchor.delta).is_some());
        let moved: BTreeMap<String, ProjectedGeometry> = store
            .records_of_root(ProjectionScope::Current, root)
            .into_iter()
            .map(|record| (record.record_id.clone(), record))
            .collect();
        let regen_t = regen_t_by_root
            .get(root_refno)
            .context("regen@T reference of a completed root")?;
        let regen: BTreeMap<String, ProjectedGeometry> = regen_t
            .upserts
            .iter()
            .cloned()
            .map(|record| (record.record_id.clone(), record))
            .collect();
        let receipt = store
            .receipt(ProjectionScope::Current, root)
            .context("receipt after transform")?;
        let (regen_hash, _) = manifest_hash(&regen_t.upserts)?;
        // D4：transform 落地后的回执要与一次 regen@T 落地后一模一样——凭证在 T、目标是 pin@T 的。
        let receipt_target_equal = receipt.model_target.as_ref() == Some(&target_at_t);
        let receipt_ok = receipt.source_sesno == target_sesno
            && receipt.published_via == "transform"
            && receipt_target_equal;
        println!(
            "    receipt: source_sesno {} published_via {} model_target.design.session {:?} | == regen@{target_sesno} target: {}",
            receipt.source_sesno,
            receipt.published_via,
            receipt
                .model_target
                .as_ref()
                .map(|target| target.design.session),
            if receipt_target_equal { "yes" } else { "NO" }
        );
        if !receipt_target_equal {
            if let Some(stamped) = receipt.model_target.as_ref() {
                let differing: Vec<&str> = [
                    ("project", stamped.project == target_at_t.project),
                    ("design", stamped.design == target_at_t.design),
                    ("catalogue", stamped.catalogue == target_at_t.catalogue),
                    (
                        "template_attlib_digest",
                        stamped.template_attlib_digest == target_at_t.template_attlib_digest,
                    ),
                    (
                        "generator_fingerprint",
                        stamped.generator_fingerprint == target_at_t.generator_fingerprint,
                    ),
                    (
                        "tessellation_profile",
                        stamped.tessellation_profile == target_at_t.tessellation_profile,
                    ),
                ]
                .into_iter()
                .filter_map(|(name, equal)| (!equal).then_some(name))
                .collect();
                println!(
                    "    TARGET  fields differing from regen@{target_sesno}: {differing:?} (catalogue rows: transform {} vs regen {})",
                    stamped.catalogue.len(),
                    target_at_t.catalogue.len()
                );
            }
        }

        let only_moved: Vec<_> = moved
            .keys()
            .filter(|key| !regen.contains_key(*key))
            .cloned()
            .collect();
        let only_regen: Vec<_> = regen
            .keys()
            .filter(|key| !moved.contains_key(*key))
            .cloned()
            .collect();
        let mut max_matrix = 0f64;
        let mut max_bounds = 0f32;
        let mut max_bounds_ulps = 0f32;
        let mut magnitude = 0f32;
        // §5 门 3 `world_bounds` 判法（09-20 改口）：逐分量 `|Δ| ≤ max(1e-3 mm, 2·ulp_f32(max(|a|,|b|) + |t_c|))`。
        // 1e-3 的绝对底线保留，坐标量级上去了按 ulp 放行：两边各自 f32 舍入——transform 侧纯平移是 f32(f32(盒_S) + t_c)
        // （S 端一次、T 端一次，S 端量级 ≤ |a| + |t_c|），regen 侧 f32(f64 紧盒) 一次，最多 2 ulp（按两端量级较大者）；
        // 含旋转两边都是 f32(f64 紧盒)，`+ |t_c|` 只是多给一点余量。超容差的分量判死；≥ 1e-3 但被 ulp 臂放过的记观察项。
        let mut bounds_over: Vec<(String, &'static str, f32, f32, f32)> = Vec::new();
        let mut ulp_arm_passes = 0usize;
        let mut mesh_mismatch = Vec::new();
        // Baked 网格是「世界求值 → 乘 world⁻¹ 本地化」存 CAS 的：位置一变，本地化后的顶点末位就可能翻，regen@T
        // 落出内容相同、id 不同的新网格——纯平移也漂（09-20 270→271 四条）。§5 门 3（09-20 改口）：Baked **一律按内容判**，
        // 不再分纯平移 / 含旋转：id 不等时读两份网格，顶点数同、顶点 / 法线最大偏差 < 1e-3、索引逐位同 = 同一份几何、
        // 只是 CAS id 漂（`DRIFT` 观察项），否则判死。Canonical 的 `mesh_id` 是标准网格，仍按 id 判死。
        let mut mesh_drift = Vec::new();
        let mut matrix_diffs: Vec<(f64, String)> = Vec::new();
        // 盒差最大的那一格：(记录, 分量名, regen 值, transform 值)——看 1e-3 是撞在哪个量级上。
        let mut worst_bounds: Option<(String, &'static str, f32, f32)> = None;
        let mut worst_ulps: Option<(String, &'static str, f32, f32)> = None;
        const COMPONENTS: [&str; 6] = ["min.x", "min.y", "min.z", "max.x", "max.y", "max.z"];
        for (key, after) in &moved {
            let Some(expected) = regen.get(key) else {
                continue;
            };
            let matrix = expected
                .world_transform
                .to_cols_array()
                .iter()
                .zip(after.world_transform.to_cols_array().iter())
                .map(|(x, y)| (x - y).abs())
                .fold(0f64, f64::max);
            max_matrix = max_matrix.max(matrix);
            matrix_diffs.push((matrix, key.clone()));
            // 这条记录命中的锚点的平移列——容差里的 `t_c` 按分量取；不在任何锚点之下的记录 t = 0。
            let translation =
                crate::data_interface::rigid_motion::nearest_anchor(after, &unit.anchors)
                    .map(|anchor| anchor.delta.w_axis.truncate())
                    .unwrap_or(glam::DVec3::ZERO);
            for (component, (x, y)) in expected
                .world_bounds
                .iter()
                .flatten()
                .zip(after.world_bounds.iter().flatten())
                .enumerate()
            {
                let diff = (x - y).abs();
                let scale = x.abs().max(y.abs());
                let t_c = translation[component % 3].abs() as f32;
                let tolerance = 1e-3f32.max(2.0 * f32_ulp(scale + t_c));
                if diff > max_bounds {
                    worst_bounds = Some((key.clone(), COMPONENTS[component], *x, *y));
                }
                let ulps = diff / f32_ulp(scale);
                if ulps > max_bounds_ulps {
                    worst_ulps = Some((key.clone(), COMPONENTS[component], *x, *y));
                }
                max_bounds = max_bounds.max(diff);
                magnitude = magnitude.max(scale);
                max_bounds_ulps = max_bounds_ulps.max(ulps);
                if diff > tolerance {
                    bounds_over.push((key.clone(), COMPONENTS[component], *x, *y, tolerance));
                } else if diff >= 1e-3 {
                    ulp_arm_passes += 1;
                }
            }
            let canonical = matches!(expected.shape, ProjectedShape::Canonical { .. });
            if expected.mesh_id != after.mesh_id {
                // (顶点数, 顶点数', 顶点最大偏差 mm, 法线最大偏差, 索引是否逐位相同)
                let verdict = if canonical {
                    None
                } else {
                    let read = |mesh_id: &str| {
                        read_mesh_file(&mesh_dir.join(format!("{mesh_id}.mesh")))
                    };
                    let max_delta = |ours: &[glam::Vec3], theirs: &[glam::Vec3]| {
                        if ours.len() != theirs.len() {
                            return f32::INFINITY;
                        }
                        ours.iter()
                            .zip(theirs.iter())
                            .map(|(a, b)| (*a - *b).abs().max_element())
                            .fold(0f32, f32::max)
                    };
                    match (read(&after.mesh_id), read(&expected.mesh_id)) {
                        (Ok(ours), Ok(theirs)) => Some((
                            ours.vertices.len(),
                            theirs.vertices.len(),
                            max_delta(&ours.vertices, &theirs.vertices),
                            max_delta(&ours.normals, &theirs.normals),
                            ours.indices == theirs.indices,
                        )),
                        _ => None,
                    }
                };
                match verdict {
                    Some((n, m, delta, normal_delta, same_indices))
                        if n == m && delta < 1e-3 && normal_delta < 1e-3 && same_indices =>
                    {
                        mesh_drift.push((key.clone(), n, delta, normal_delta));
                    }
                    _ => mesh_mismatch.push((key.clone(), verdict)),
                }
            }
        }
        let bounds_ok = bounds_over.is_empty();
        total_ulp_arm_passes += ulp_arm_passes;
        total_drift += mesh_drift.len();
        let records_off = matrix_diffs
            .iter()
            .filter(|(diff, _)| *diff >= 1e-9)
            .count();
        println!(
            "root {root_refno} ({} records, {} anchor(s), {}{}): ids +{} −{} | world_transform max |Δ| {max_matrix:.3e} ({records_off} record(s) ≥ 1e-9) | world_bounds max diff {max_bounds:.6} mm = {max_bounds_ulps:.2} ulp (|coord| ≤ {magnitude:.1} mm, ulp there {:.6} mm; over tolerance {}, ≥ 1e-3 passed by ulp arm {ulp_arm_passes}) | mesh_id mismatches {} + drift {} | manifest_hash {}",
            moved.len(),
            unit.anchors.len(),
            if pure { "pure translation" } else { "rotation" },
            match shared_records.get(root_refno) {
                Some(shared) => format!(", {shared} record(s) shared with nested root(s)"),
                None => String::new(),
            },
            only_moved.len(),
            only_regen.len(),
            f32_ulp(magnitude),
            bounds_over.len(),
            mesh_mismatch.len(),
            mesh_drift.len(),
            if receipt.manifest_hash == regen_hash {
                "equal"
            } else {
                "DIFFERENT (observation only)"
            }
        );
        if max_bounds > 0.0 {
            if let Some((key, component, regen_value, transform_value)) = &worst_bounds {
                println!(
                    "    BOUNDS  worst abs: {key} {component} regen {regen_value:.6} vs transform {transform_value:.6} (diff {:.6} mm = {:.2} ulp at that magnitude)",
                    (regen_value - transform_value).abs(),
                    (regen_value - transform_value).abs()
                        / f32_ulp(regen_value.abs().max(transform_value.abs()))
                );
            }
            if let Some((key, component, regen_value, transform_value)) = &worst_ulps {
                println!(
                    "    BOUNDS  worst ulp: {key} {component} regen {regen_value:.6} vs transform {transform_value:.6} (diff {:.6} mm = {:.2} ulp at that magnitude)",
                    (regen_value - transform_value).abs(),
                    (regen_value - transform_value).abs()
                        / f32_ulp(regen_value.abs().max(transform_value.abs()))
                );
            }
        }
        for (key, component, regen_value, transform_value, tolerance) in
            bounds_over.iter().take(3)
        {
            println!(
                "    BOUNDS  OVER: {key} {component} regen {regen_value:.6} vs transform {transform_value:.6} (diff {:.6} mm > tolerance {tolerance:.6} mm = max(1e-3, 2 ulp))",
                (regen_value - transform_value).abs()
            );
        }
        for key in only_moved.iter().take(5) {
            println!("    EXTRA   {key} (transform has it, regen@T does not)");
        }
        for key in only_regen.iter().take(5) {
            println!("    MISSING {key} (regen@T has it, transform does not)");
        }
        for (key, verdict) in mesh_mismatch.iter().take(5) {
            println!(
                "    MESH    {key}: transform {} vs regen {} | content: {}",
                moved[key].mesh_id,
                regen[key].mesh_id,
                match verdict {
                    Some((n, m, delta, normal_delta, same_indices)) => format!(
                        "{n} vs {m} vertices, max |Δv| {delta:.6} mm, max |Δn| {normal_delta:.3e}, indices {}",
                        if *same_indices { "same" } else { "DIFFER" }
                    ),
                    None => "unreadable / canonical".to_string(),
                }
            );
        }
        for (key, n, delta, normal_delta) in mesh_drift.iter().take(3) {
            println!(
                "    DRIFT   {key}: Baked mesh id differs, content equal ({n} vertices, max |Δv| {delta:.3e} mm, max |Δn| {normal_delta:.3e}, indices same) — transform {} vs regen {}",
                moved[key].mesh_id, regen[key].mesh_id
            );
        }
        // 矩阵不等的记录：印最差的三条——它在哪条祖先链上、命中了哪个锚点、两边的平移列各是什么。
        matrix_diffs.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (diff, key) in matrix_diffs
            .iter()
            .filter(|(diff, _)| *diff >= 1e-9)
            .take(3)
        {
            let after = &moved[key];
            let expected = &regen[key];
            let chain: Vec<String> = after
                .ancestors
                .iter()
                .map(|packed| {
                    let packed = *packed as u64;
                    format!("{}/{}", packed >> 32, packed as u32)
                })
                .collect();
            let anchor =
                crate::data_interface::rigid_motion::nearest_anchor(after, &unit.anchors)
                    .map(|anchor| anchor.refno.to_pdms_str());
            println!(
                "    OFF     {key} {} source_sesno {} |Δ| {diff:.3e}: transform t=({:.3}, {:.3}, {:.3}) vs regen t=({:.3}, {:.3}, {:.3}) | nearest anchor {:?} | ancestors {}",
                after.noun,
                after.source_sesno,
                after.world_transform.w_axis.x,
                after.world_transform.w_axis.y,
                after.world_transform.w_axis.z,
                expected.world_transform.w_axis.x,
                expected.world_transform.w_axis.y,
                expected.world_transform.w_axis.z,
                anchor,
                chain.join(" → ")
            );
        }
        if !only_moved.is_empty() || !only_regen.is_empty() {
            failures.push(format!(
                "{root_refno}: record_id sets differ (+{} −{})",
                only_moved.len(),
                only_regen.len()
            ));
        }
        if max_matrix >= 1e-9 {
            failures.push(format!(
                "{root_refno}: world_transform max |Δ| {max_matrix:.3e} ≥ 1e-9"
            ));
        }
        if !bounds_ok {
            failures.push(format!(
                "{root_refno}: {} world_bounds component(s) over max(1e-3 mm, 2 ulp) — max diff {max_bounds:.6} mm = {max_bounds_ulps:.2} ulp at |coord| ≤ {magnitude:.1} mm",
                bounds_over.len()
            ));
        }
        if !mesh_mismatch.is_empty() {
            failures.push(format!(
                "{root_refno}: {} mesh_id(s) differ (Canonical id / Baked content)",
                mesh_mismatch.len()
            ));
        }
        if !receipt_ok {
            failures.push(format!(
                "{root_refno}: receipt not stamped at T (source_sesno {} published_via {} target == regen@T: {})",
                receipt.source_sesno,
                receipt.published_via,
                receipt.model_target.as_ref() == Some(&target_at_t)
            ));
        }
    }
    println!(
        "parity check {:.2}s; bounds components ≥ 1e-3 mm passed by the ulp arm: {total_ulp_arm_passes}; Baked mesh_id drift with equal content: {total_drift} record(s)",
        clock.elapsed().as_secs_f64()
    );
    anyhow::ensure!(
        !report.completed.is_empty(),
        "no root went the transform path (fallbacks {:?})",
        report.fallbacks
    );
    if failures.is_empty() {
        println!(
            "GATE 3 OK: {} root(s) transform == regen@{target_sesno} (record_id / 1e-9 / bounds ≤ max(1e-3, 2 ulp) / mesh: Canonical id · Baked content / receipt@T){}{}",
            report.completed.len(),
            if total_drift > 0 {
                format!(
                    " — {total_drift} Baked mesh_id drift(s) counted as observation (content equal)"
                )
            } else {
                String::new()
            },
            if failed_elements != (0, 0) {
                format!(
                    " [failed elements S {} / T {} kept out of both sides]",
                    failed_elements.0, failed_elements.1
                )
            } else {
                String::new()
            }
        );
    }
    for failure in &failures {
        println!("GATE 3 FAIL: {failure}");
    }
    assert!(
        failures.is_empty(),
        "gate 3 failed on {} check(s); see GATE 3 FAIL lines",
        failures.len()
    );
    Ok(())
}
