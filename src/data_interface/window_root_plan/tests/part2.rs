use super::*;
use super::super::*;


/// 元数据门谓词的真值表（2026-09-08；S6 两票 + 分档；2026-09-17 Q6 戳）：四条结构条件缺一不可，属性全部过
/// 「字典 DCHC=0 ∧ 生成器不读」才放行；全在老名单上是 `MetadataOnly`，否则 `UnreadAttribute`；戳（`CACHID`）
/// 的第一票由 e3d-model 戳表给，放行不改档，只有戳跳了记 `CacheStamp`。
#[test]
fn a_change_is_metadata_only_when_every_attribute_is_data_only_and_nothing_structural_moved() {
    use e3d_model::element_diff::MemberDelta;
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24384/1".into(),
        noun: "ELBO".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    // 老五个，单个或组合都放行，且记老名单那一档。
    assert_eq!(
        change_metadata_tier(&diff(&["NAME"])),
        Some(NoModelTier::MetadataOnly)
    );
    assert_eq!(
        change_metadata_tier(&diff(&["DESC", "NAME", "PURP", "FUNC", "LCHKDA"])),
        Some(NoModelTier::MetadataOnly)
    );
    assert!(change_is_metadata_only(&diff(&["NAME"])));
    // S6 新档：字典 DCHC=0 且生成器不读的名字（`DUTY`；`SCREF` 同样）放行，记新档；与老名单混合也是新档。
    // `HREF` 自 2026-11-04 起进了读取集合（route 的跨管分支点接管判据），不再走这一档。
    assert_eq!(
        change_metadata_tier(&diff(&["DUTY"])),
        Some(NoModelTier::UnreadAttribute)
    );
    assert_eq!(
        change_metadata_tier(&diff(&["SCREF"])),
        Some(NoModelTier::UnreadAttribute)
    );
    assert_eq!(change_metadata_tier(&diff(&["HREF"])), None);
    assert_eq!(
        change_metadata_tier(&diff(&["DUTY", "NAME"])),
        Some(NoModelTier::UnreadAttribute)
    );
    // 读取集合那一票：DCHC=0 却是我们的几何输入（`DIR`）不放行。
    assert_eq!(change_metadata_tier(&diff(&["DIR"])), None);
    assert_eq!(change_metadata_tier(&diff(&["NAME", "DIR"])), None);
    // 混进一个几何 / 位姿 / 依赖属性就不放行。
    assert!(change_metadata_tier(&diff(&["NAME", "DIAM"])).is_none());
    assert!(change_metadata_tier(&diff(&["NAME", "POS"])).is_none());
    assert!(change_metadata_tier(&diff(&["NAME", "SPRE"])).is_none());
    // 戳（Q6，2026-09-17）：字典没收 `CACHID`，第一票由戳表给——只有戳跳了记第三档，跟着 NAME 记老档；
    // 跟着摆放走的是锚点那条路（`is_placement_only`），这里不放行。
    assert_eq!(
        change_metadata_tier(&diff(&["CACHID"])),
        Some(NoModelTier::CacheStamp)
    );
    assert_eq!(
        change_metadata_tier(&diff(&["NAME", "CACHID"])),
        Some(NoModelTier::MetadataOnly)
    );
    assert!(change_metadata_tier(&diff(&["POS", "CACHID"])).is_none());
    // UDA 不放行。
    assert!(!change_is_metadata_only(&diff(&["UDA:42"])));
    // 没有属性变化不是「只改了元数据」：那是没变，或只动了结构。
    assert_eq!(change_metadata_tier(&diff(&[])), None);
    // 结构四条：类型、属主、成员、opaque，任一动了就不放行，哪怕属性只有 NAME。
    let mut typed = diff(&["NAME"]);
    typed.type_changed = Some(("BRAN".into(), "ELBO".into()));
    assert!(change_metadata_tier(&typed).is_none());
    let mut reparented = diff(&["NAME"]);
    reparented.owner_changed = Some((Some("24384/2".into()), Some("24384/3".into())));
    assert!(change_metadata_tier(&reparented).is_none());
    let mut members = diff(&["NAME"]);
    members.members = Some(MemberDelta {
        added: vec![],
        removed: vec![],
        reordered: true,
    });
    assert!(change_metadata_tier(&members).is_none());
    let mut opaque = diff(&["NAME"]);
    opaque.opaque = true;
    assert!(change_metadata_tier(&opaque).is_none());
}


/// GitHub #76：门放行的候选里，只有**不带戳**的老名单 / 不读属性档不做闭包种子；戳（单独跳、或夹在放行属性里）
/// 照旧做种子（2026-09-17「级联关着 ⇒ 靠戳把引用者的根留在 regen」那条前置不动）；门没放行的本就要做种子。
#[test]
fn only_unstamped_metadata_only_changes_stop_seeding_the_closure() {
    use e3d_model::element_diff::MemberDelta;
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24382/1074".into(),
        noun: "EQUI".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    // 老名单档、不读属性档：不做种子。
    assert!(metadata_only_change_seeds_no_root(&diff(&["NAME"])));
    assert!(metadata_only_change_seeds_no_root(&diff(&["NAME", "DESC"])));
    assert!(metadata_only_change_seeds_no_root(&diff(&["DUTY"])));
    assert!(metadata_only_change_seeds_no_root(&diff(&["NAME", "DUTY"])));
    // 戳：单独跳是第三档，夹在放行属性里也照旧做种子。名单只有 e3d-model 那一份。
    for stamp in e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES
        .iter()
        .copied()
    {
        assert!(
            !metadata_only_change_seeds_no_root(&diff(&[stamp])),
            "{stamp}"
        );
        assert!(
            !metadata_only_change_seeds_no_root(&diff(&["NAME", stamp])),
            "{stamp}"
        );
        assert!(
            !metadata_only_change_seeds_no_root(&diff(&["DUTY", stamp])),
            "{stamp}"
        );
    }
    // 门没放行的（几何 / 摆放 / 读得到的属性 / UDA / 没有属性变化）本就要做种子。
    assert!(!metadata_only_change_seeds_no_root(&diff(&["DIAM"])));
    assert!(!metadata_only_change_seeds_no_root(&diff(&["POS"])));
    assert!(!metadata_only_change_seeds_no_root(&diff(&["NAME", "DIR"])));
    assert!(!metadata_only_change_seeds_no_root(&diff(&["UDA:42"])));
    assert!(!metadata_only_change_seeds_no_root(&diff(&[])));
    // 结构四条任一动了，哪怕属性只有 NAME 也照旧做种子。
    let mut typed = diff(&["NAME"]);
    typed.type_changed = Some(("EQUI".into(), "SUBE".into()));
    assert!(!metadata_only_change_seeds_no_root(&typed));
    let mut reparented = diff(&["NAME"]);
    reparented.owner_changed = Some((Some("24382/1".into()), Some("24382/2".into())));
    assert!(!metadata_only_change_seeds_no_root(&reparented));
    let mut members = diff(&["NAME"]);
    members.members = Some(MemberDelta {
        added: vec![],
        removed: vec![],
        reordered: true,
    });
    assert!(!metadata_only_change_seeds_no_root(&members));
    let mut opaque = diff(&["NAME"]);
    opaque.opaque = true;
    assert!(!metadata_only_change_seeds_no_root(&opaque));
}


/// GitHub #75：窗口规划那一行只印 e3d-model 账的**计划半**。样本是 ams7997 385→387（BRAN `24381/145764` 只改
/// `HPOS`）那一窗规划器真给出的数：1 条候选上卷、1 条 `no_model`、0 个单元、1 条派生容器。`totals_line` 的后半段
/// （`regenerated` / `derived regen` / `tubes`）是 `execute_plan` 的执行账，生产不跑它，印出来恒为 0，读起来就是
/// 「计划重算 1 条派生、执行 0 条」。
#[test]
fn the_window_plan_line_carries_the_plan_half_of_the_increment_account_only() {
    let report = IncrementReport {
        base_sesno: 385,
        target_sesno: 387,
        candidates: 2,
        modified: 2,
        rolled_up: 1,
        no_model: BTreeMap::from([("DBMDAT".to_string(), 1)]),
        derived_to_regenerate: 1,
        ..Default::default()
    };
    let line = plan_totals_line(&report);
    assert_eq!(
        line,
        "window 385→387: candidates=2 (+0 ~2 -0) rolled_up=1 unchanged=0 no_model=1 \
         (metadata_only=0 unread_attribute=0 cache_stamp=0) unresolved=0 cascades=0 units regen=0 \
         remove=0 derived=1"
    );
    // 计划半与 e3d-model 那一行的前半段逐字相同：两边说的是同一本账，只是这里不带没跑过的那一半。
    let full = report.totals_line();
    assert!(
        full.starts_with(&line),
        "计划半要与 totals_line 的前半段逐字相同:\n{line}\n{full}"
    );
    let execution_half = &full[line.len()..];
    for field in [
        "regenerated=",
        "skipped=",
        "derived regen=",
        "retired=",
        "tubes +",
    ] {
        assert!(
            execution_half.contains(field),
            "e3d-model 那一行的后半段应当还是执行账（{field}）: {execution_half}"
        );
        assert!(
            !line.contains(field),
            "计划那一行不带执行账 {field}: {line}"
        );
    }
}


/// GitHub #75 的接线：生产的窗口计划（`build_model_update_plan_from_window`）拼回执用的是
/// [`plan_totals_line`]，不直接调 `IncrementReport::totals_line`。
#[test]
fn the_production_window_plan_does_not_print_the_unexecuted_account() {
    let source = include_str!("../../window_root_plan.rs").replace("\r\n", "\n");
    let body = source
        .split_once(concat!(
            "pub(crate) async fn ",
            "build_model_update_plan_from_window("
        ))
        .expect("窗口计划入口")
        .1
        .split_once(concat!("pub(crate) fn ", "carry_unsettled_generation("))
        .expect("carry_unsettled_generation 紧随其后")
        .0;
    assert!(
        body.contains(concat!("plan_totals_", "line(&sources.plan.report)")),
        "窗口计划那一行要用计划半"
    );
    assert!(
        !body.contains(concat!(".totals_", "line()")),
        "生产的窗口计划不许再印 execute_plan 的执行账（恒为 0）"
    );
}


/// 档位是**整个元素**的一句话（S6）：全落老名单才算老档，有一个靠新档过关这一笔就记进
/// `unread_attribute`。两档的去向相同，档位只决定这一笔记在回执哪一格。
#[test]
fn the_element_tier_is_the_widest_tier_any_of_its_attributes_needed() {
    use e3d_model::element_diff::MemberDelta;
    let diff = |attributes: &[&str]| ElementDiff {
        refno: "24384/1".into(),
        noun: "ELBO".into(),
        type_changed: None,
        owner_changed: None,
        members: None,
        attributes: attributes.iter().map(|name| name.to_string()).collect(),
        opaque: false,
    };
    // 全老名单仍是老档；混了一个新档名字，整个元素记新档。
    assert_eq!(
        change_metadata_tier(&diff(&["NAME", "DESC"])),
        Some(NoModelTier::MetadataOnly)
    );
    assert_eq!(
        change_metadata_tier(&diff(&["SUPP"])),
        Some(NoModelTier::UnreadAttribute)
    );
    assert_eq!(
        change_metadata_tier(&diff(&["NAME", "SUPP", "ACDATE"])),
        Some(NoModelTier::UnreadAttribute)
    );
    // 一票否决：混进一个生成侧读得到的名字，整个元素照旧上卷。
    assert!(change_metadata_tier(&diff(&["SUPP", "DIR"])).is_none());
    assert!(change_metadata_tier(&diff(&["SUPP", "DIAM"])).is_none());
    // 戳跟着新档名字一起跳：记新档，不改档（Q6）。
    assert_eq!(
        change_metadata_tier(&diff(&["SUPP", "CACHID"])),
        Some(NoModelTier::UnreadAttribute)
    );
    // 结构四条对新档一视同仁。
    let mut members = diff(&["SUPP"]);
    members.members = Some(MemberDelta {
        added: vec![],
        removed: vec![],
        reordered: true,
    });
    assert!(change_metadata_tier(&members).is_none());
}


/// 接线的形状：`collect` 只在开关开着时经 `plan_update_with` 把 `change_metadata_tier`
/// 交给 e3d-model（2026-10-24 起套一层只记 refno → 档的闭包给变化清单，判词仍是它、原样返回），
/// 关着时逐位走 `plan_update`；谓词在 `plan_update_with` 之前定义、只读
/// `model_impact` 的两票与分档，不在本文件另写一份名单。
#[test]
fn the_metadata_gate_is_wired_through_plan_update_with_behind_its_switch() {
    let src = include_str!("../../window_root_plan.rs");
    let collect = src
        .split_once("pub fn collect(")
        .expect("WindowRootSources::collect")
        .1
        .split_once("pub fn impact(")
        .expect("impact follows collect")
        .0;
    let gate = collect
        .split_once(concat!("model_skip_metadata_", "only_changes()"))
        .expect("collect 必须问开关")
        .1;
    let on = gate
        .find(concat!("plan_update_", "with("))
        .expect("开着走 plan_update_with");
    let predicate = gate
        .find(concat!("change_metadata_", "tier_with_uda(diff, uda_catalog)"))
        .expect("谓词必须是本文件的 change_metadata_tier_with_uda");
    let off = gate
        .find(concat!("plan_update(", "base, target, &window)"))
        .expect("关着逐位走 plan_update");
    assert!(on < predicate && predicate < off, "开 → 谓词 → 关 的顺序");
    // 包着它的闭包只记档、原样把判词返回，不在这里另写名单、不改判词。
    let wrapper = &gate[on..off];
    assert!(
        wrapper.contains("tiers.borrow_mut().insert(key, tier)")
            && wrapper.contains("\n                    tier\n"),
        "闭包只记 refno → 档，判词原样返回: {wrapper}"
    );
    assert!(
        !wrapper.contains("\"NAME\""),
        "不许在闭包里再写一份属性名单"
    );
    let predicate_body = src
        .split_once(concat!("pub(crate) fn ", "change_metadata_tier("))
        .expect("谓词定义")
        .1
        .split_once("pub(crate) fn owner_chain_t(")
        .expect("owner_chain_t follows predicate")
        .0;
    assert!(
        predicate_body.contains(concat!("model_impact::metadata_", "only_tier_with_uda(")),
        "属性名单与分档只有 model_impact 那一份"
    );
    for structural in ["type_changed", "owner_changed", "members", "opaque"] {
        assert!(
            predicate_body.contains(structural),
            "谓词必须排除 {structural}"
        );
    }
    assert!(
        !predicate_body.contains("\"NAME\""),
        "不许在这里再写一份属性名单"
    );
    // 布尔形态只是包装，不另判。
    let boolean = predicate_body
        .split_once(concat!("pub(crate) fn ", "change_is_metadata_only("))
        .expect("布尔包装")
        .1;
    assert!(
        boolean.contains(concat!("change_metadata_", "tier(diff).is_some()")),
        "change_is_metadata_only 必须是 change_metadata_tier 的包装"
    );
}


/// 元数据门的两态 live 门（2026-09-08，`#[ignore]` 手动）：沿 ams8000 会话链最后 `K` 步
/// （默认 40，`AIOS_METADATA_GATE_STEPS` 可改）逐窗算两份计划——开着（`plan_update_with` +
/// `change_metadata_tier`）与关着（`plan_update`）——钉 [`assert_metadata_gate_two_state`] 的三条契约。
///
/// 语料里有没有「只改名」的自然窗口事先不知道：有就打印出来当证据，没有就如实说
/// 「本机链上 K 步无一窗只改了元数据」——契约 1/2 在每一窗都成立，不靠有没有那种窗。
/// 要验自己在 E3D 里造的改名窗，`AIOS_METADATA_ONLY_WINDOW=base:target` 指定那一窗，
/// 此时**必须**门放行了候选且 `regenerate` 严格变少，否则红。全语料版见
/// [`live_corpus_metadata_only_gate_two_state_over_every_desi_db`]。
#[test]
#[ignore = "manual live: needs the real ams8000 DESI file and the E3D template directory"]
fn live_ams8000_metadata_only_gate_never_adds_and_never_shrinks_the_closure() {
    use std::path::PathBuf;

    use e3d_io::ReadOnlyEngine;
    use e3d_io::db_element::{DbFilePin, template_file_for};

    use crate::data_interface::direct_store::DirectSchema;

    let file = PathBuf::from(std::env::var("AIOS_PROJAMS_GEOMETRY_FILE").unwrap_or_else(
        |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001".into(),
    ));
    if !file.is_file() {
        println!("skip: {} is not installed", file.display());
        return;
    }
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let open = |sesno: u32| -> Arc<DbSet> {
        let set = Arc::new(
            DbSet::with_attlib_file(schema.template_dir().join("attlib.dat")).expect("attlib"),
        );
        set.add_db(DbFilePin {
            file: file.clone(),
            template: template_file_for(schema.template_dir(), "DESI").expect("DESI template"),
            db_type: Some("DESI".into()),
            sesno: Some(sesno),
        })
        .expect("pin DESI");
        set
    };
    let steps: usize = std::env::var("AIOS_METADATA_GATE_STEPS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(40);
    let mut windows: Vec<(u32, u32)> = match std::env::var("AIOS_METADATA_ONLY_WINDOW") {
        Ok(pinned) => {
            let (base, target) = pinned
                .split_once(':')
                .expect("AIOS_METADATA_ONLY_WINDOW=base:target");
            vec![(base.parse().expect("base"), target.parse().expect("target"))]
        }
        Err(_) => {
            let sessions: Vec<u32> = ReadOnlyEngine::open(&file)
                .expect("open ams8000")
                .sessions()
                .expect("session chain")
                .iter()
                .map(|session| session.session_id)
                .collect();
            // 链是新→旧：相邻两项 (older, newer) 就是一步。
            sessions
                .windows(2)
                .take(steps)
                .map(|pair| (pair[1], pair[0]))
                .collect()
        }
    };
    windows.reverse();
    let pinned = std::env::var("AIOS_METADATA_ONLY_WINDOW").is_ok();
    let mut natural = Vec::new();
    let mut tally: BTreeMap<String, DchcZeroTally> = BTreeMap::new();
    for (base_sesno, target_sesno) in windows {
        let (base, target) = (open(base_sesno), open(target_sesno));
        let window = match collect_window(&file, base_sesno, target_sesno) {
            Ok(window) => window,
            Err(error) => {
                println!("skip {base_sesno}→{target_sesno}: {error}");
                continue;
            }
        };
        let label = format!("{base_sesno}→{target_sesno}");
        let outcome = assert_metadata_gate_two_state(&label, &base, &target, &window);
        tally_dchc_zero_attribute_changes(&base, &target, &window, &mut tally);
        println!(
            "{label}: candidates={} metadata_only={} unread_attribute={} regen off={} on={} saved_units={} closure_dropped={} | {}",
            outcome.candidates,
            outcome.metadata_only,
            outcome.unread_attribute,
            outcome.regen_off,
            outcome.regen_on,
            outcome.saved_units,
            outcome.closure_dropped,
            outcome.changes_line
        );
        if outcome.admitted() > 0 {
            natural.push((
                label.clone(),
                outcome.metadata_only,
                outcome.unread_attribute,
                outcome.saved_units,
                outcome.closure_dropped,
            ));
        }
        if pinned {
            assert!(
                outcome.admitted() > 0 && outcome.saved_units > 0,
                "{label}: 指定的改名窗必须有候选被门放行、且 regen 严格变少（metadata_only={} unread_attribute={} saved={}）",
                outcome.metadata_only,
                outcome.unread_attribute,
                outcome.saved_units
            );
        }
    }
    if natural.is_empty() {
        println!(
            "本机 ams8000 链上这些步里没有一窗只改了不影响模型的属性（契约 1/2 在每一窗都过）"
        );
    } else {
        println!(
            "门放行过候选的窗口（label, metadata_only, unread_attribute, saved_units, closure_dropped）：{natural:?}"
        );
    }
    println!("{}", dchc_zero_frequency_table(&tally));
}


/// **S6 验收门**（开发计划 2026-09-15 §4 S6，`#[ignore]` 手动）：元数据门两态门扩到 DESI 全语料——
/// 五个项目目录（与 [`live_corpus_nested_root_and_duplicate_coverage_measurement`] 同一份默认目录，
/// `AIOS_POSREF_DIRS` 可覆盖）下每一个 DESI 库、会话链最后 `K` 步（`AIOS_METADATA_GATE_STEPS_PER_DB`，
/// 默认 0 = 整条链），逐窗跑 [`assert_metadata_gate_two_state`] 的三条契约：新门放行的窗只多不少、
/// 闭包不缩、账本守恒。契约在**每一窗**都断言。
///
/// 顺带收一张「DCHC=0 属性变化频次表」（[`tally_dchc_zero_attribute_changes`]）：哪些 core 不重画的
/// 属性在真实数据里常变、门放行了几次、被读取集合那一票挡了几次——这决定 S6 这一步省多少。频次是
/// 语料的性质，不下数值断言；表打印到 stdout（`--nocapture`），并写到 `AIOS_METADATA_GATE_REPORT`
/// （默认 `docs/evidence/2026-09-15-metadata-gate-two-vote-corpus.md`，按政策不入库）。
#[test]
#[ignore = "manual live: walks every DESI database in the sample corpus; needs the E3D template directory"]
fn live_corpus_metadata_only_gate_two_state_over_every_desi_db() {
    use std::path::PathBuf;
    use std::time::Instant;

    use e3d_io::db_element::{DbFilePin, template_file_for};
    use e3d_io::engine::ReadOnlyEngine;

    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::reverse_reference::sources_in_dir;

    const DEFAULT_DIRS: [&str; 5] = [
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaCatalogue\acp000",
        r"D:\AVEVA\Projects\E3D3.1\ZDJ\ZDJ000",
        r"D:\AVEVA\Projects\E3D3.1\YCYK-E3D\acw000",
    ];
    let dirs: Vec<PathBuf> = match std::env::var("AIOS_POSREF_DIRS") {
        Ok(value) => value.split(';').map(PathBuf::from).collect(),
        Err(_) => DEFAULT_DIRS.iter().map(PathBuf::from).collect(),
    };
    let per_db: usize = std::env::var("AIOS_METADATA_GATE_STEPS_PER_DB")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let report_path = PathBuf::from(std::env::var("AIOS_METADATA_GATE_REPORT").unwrap_or_else(
        |_| {
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/docs/evidence/2026-09-15-metadata-gate-two-vote-corpus.md"
            )
            .into()
        },
    ));

    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let attlib = schema.template_dir().join("attlib.dat");
    let desi_template =
        template_file_for(schema.template_dir(), "DESI").expect("DESI template");

    let started = Instant::now();
    let mut dbs_seen = 0usize;
    let mut dbs_measured = 0usize;
    let mut windows = 0usize;
    let mut windows_skipped = 0usize;
    let mut windows_admitting = 0usize;
    let mut candidates = 0usize;
    let mut diffed = 0usize;
    let mut admitted_candidates = 0usize;
    let mut metadata_only = 0usize;
    let mut unread_attribute = 0usize;
    let mut cache_stamp = 0usize;
    let mut regen_off = 0usize;
    let mut regen_on = 0usize;
    let mut saved_units = 0usize;
    let mut windows_closure_dropped = 0usize;
    let mut closure_dropped = 0usize;
    let mut admitting: Vec<String> = Vec::new();
    let mut tally: BTreeMap<String, DchcZeroTally> = BTreeMap::new();

    for dir in &dirs {
        if !dir.is_dir() {
            println!("skip dir {}: not a directory", dir.display());
            continue;
        }
        let Ok(sources) = sources_in_dir(dir, &["DESI"]) else {
            continue;
        };
        for source in sources {
            dbs_seen += 1;
            let file = source.file.clone();
            let name = file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let sessions: Vec<u32> = match ReadOnlyEngine::open(&file)
                .ok()
                .and_then(|mut engine| engine.sessions().ok())
            {
                Some(sessions) => sessions.iter().map(|session| session.session_id).collect(),
                None => {
                    println!("skip {name}: cannot read the session chain");
                    continue;
                }
            };
            // 链是新→旧：相邻两项 (older, newer) 就是一步；最后 K 步就是链头的 K 对。
            let mut picked: Vec<(u32, u32)> = sessions
                .windows(2)
                .take(if per_db == 0 { usize::MAX } else { per_db })
                .map(|pair| (pair[1], pair[0]))
                .collect();
            picked.reverse();
            if picked.is_empty() {
                continue;
            }
            dbs_measured += 1;
            let open = |sesno: u32| -> Option<Arc<DbSet>> {
                let set = Arc::new(DbSet::with_attlib_file(&attlib).ok()?);
                set.add_db(DbFilePin {
                    file: file.clone(),
                    template: desi_template.clone(),
                    db_type: Some("DESI".into()),
                    sesno: Some(sesno),
                })
                .ok()?;
                Some(set)
            };
            let mut db_admitted = 0usize;
            for (base_sesno, target_sesno) in picked {
                let label = format!("{name} {base_sesno}→{target_sesno}");
                let window = match collect_window(&file, base_sesno, target_sesno) {
                    Ok(window) => window,
                    Err(error) => {
                        windows_skipped += 1;
                        println!("skip {label}: {error}");
                        continue;
                    }
                };
                let (Some(base), Some(target)) = (open(base_sesno), open(target_sesno)) else {
                    windows_skipped += 1;
                    println!("skip {label}: cannot pin both ends");
                    continue;
                };
                let outcome = assert_metadata_gate_two_state(&label, &base, &target, &window);
                let (window_diffed, window_admitted) =
                    tally_dchc_zero_attribute_changes(&base, &target, &window, &mut tally);
                windows += 1;
                candidates += outcome.candidates;
                diffed += window_diffed;
                admitted_candidates += window_admitted;
                metadata_only += outcome.metadata_only;
                unread_attribute += outcome.unread_attribute;
                cache_stamp += outcome.cache_stamp;
                regen_off += outcome.regen_off;
                regen_on += outcome.regen_on;
                saved_units += outcome.saved_units;
                if outcome.closure_dropped > 0 {
                    windows_closure_dropped += 1;
                    closure_dropped += outcome.closure_dropped;
                }
                if outcome.admitted() > 0 {
                    windows_admitting += 1;
                    db_admitted += outcome.admitted();
                    admitting.push(format!(
                        "{label}: candidates={} metadata_only={} unread_attribute={} regen off={} on={} saved_units={} closure_dropped={} | {}",
                        outcome.candidates,
                        outcome.metadata_only,
                        outcome.unread_attribute,
                        outcome.regen_off,
                        outcome.regen_on,
                        outcome.saved_units,
                        outcome.closure_dropped,
                        outcome.changes_line
                    ));
                }
            }
            println!(
                "{name}: sessions={} windows={} admitted_candidates={db_admitted} elapsed={:.1}s",
                sessions.len(),
                sessions.len().saturating_sub(1),
                started.elapsed().as_secs_f64()
            );
        }
    }

    let mut report = String::new();
    report.push_str("# 元数据门两票（S6）· DESI 全语料两态门与 DCHC=0 属性变化频次\n\n");
    report.push_str(&format!(
        "> 生成：`window_root_plan::tests::live_corpus_metadata_only_gate_two_state_over_every_desi_db`，\
         {}；目录 {}；每库步数 {}；耗时 {:.0}s。按政策不入库（`docs/evidence/`）。\n\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M"),
        dirs.iter()
            .map(|dir| format!("`{}`", dir.display()))
            .collect::<Vec<_>>()
            .join("、"),
        if per_db == 0 {
            "整条链".to_string()
        } else {
            per_db.to_string()
        },
        started.elapsed().as_secs_f64()
    ));
    report.push_str("## 两态门\n\n");
    report.push_str(
        "每一窗都断言：开着 `regenerate` / `regenerate_derived` ⊆ 关着、`remove` 相同、祖先闭包只少不多且账本种子\
         逐字相同、闭包少掉的 refno 全是少重建的单元或其祖先（放行候选本来会触发的粗级联扇出，如桥架分支整条重建）、\
         两态账本守恒、`no_model` 只多不少且不超过放行数、`unchanged` 相同、有省下就有放行。\n\n",
    );
    report.push_str(&format!(
        "| 项 | 数 |\n|---|---:|\n| DESI 库（目录里认出的） | {dbs_seen} |\n| 有会话链可走的库 | {dbs_measured} |\n\
         | 两态跑过的窗 | {windows} |\n| 跳过的窗（窗口收集失败 / 端点钉不住） | {windows_skipped} |\n\
         | 门放行过候选的窗 | {windows_admitting} |\n| 索引候选总数 | {candidates} |\n\
         | 做了 L2 差分且真变了的 Modified 候选 | {diffed} |\n| 其中门放行（三档合计） | {admitted_candidates} |\n\
         | `metadata_only`（老名单） | {metadata_only} |\n| `unread_attribute`（S6 新档） | {unread_attribute} |\n\
         | `cache_stamp`（Q6 只戳） | {cache_stamp} |\n\
         | 关着 `regenerate` 合计 | {regen_off} |\n| 开着 `regenerate` 合计 | {regen_on} |\n\
         | 省下的单元（regen + 派生） | {saved_units} |\n\
         | 闭包少收过 refno 的窗（粗级联扇出被放行候选省掉） | {windows_closure_dropped} |\n\
         | 闭包少收的 refno 合计 | {closure_dropped} |\n\n"
    ));
    report.push_str("## DCHC=0 属性变化频次\n\n");
    report.push_str(
        "「变化次数」= 这个名字在多少个真变了的 Modified 候选上值不同；「候选被门放行」= 这些候选里整体过了门的\
         （全部属性两票放行、无结构变化）；「生成器读它」= 在生成读取集合里（读取集合那一票把它挡住）。\n\n",
    );
    report.push_str(&dchc_zero_frequency_table(&tally));
    report.push_str("\n## 门放行过候选的窗\n\n");
    if admitting.is_empty() {
        report.push_str("（无）\n");
    } else {
        for line in &admitting {
            report.push_str(&format!("- {line}\n"));
        }
    }
    println!("{report}");
    if let Some(parent) = report_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&report_path, &report) {
        Ok(()) => println!("report written to {}", report_path.display()),
        Err(error) => println!("report NOT written to {}: {error}", report_path.display()),
    }
    assert!(windows > 0, "语料里一窗都没跑到——目录或模板目录不对");
}


/// **T412 验收门**：ams7999 45→46——老收集器读不动、窗口规划器读得动的那一窗。
///
/// 这一窗是 old-pdms-io 的现场事故：`DabaconSnapshot::contains_refnos_at(46, …)` 对
/// 46 新建的 STRU 子树报 `IndexPageData.noun == 0xCC47DF`（0830 坐实的「`0x18` 是
/// `free_dwords` 不是条目数」那一族解码 bug），而 `apply_one` 此前无条件拿它复核
/// 计划目标 → 整窗 `Err` → 批次 Failed → `prepare_attempt` 行已落 → replay 分支按
/// 固定区间重放同一份计划 → 同一页再报错 → **该库水位永久卡 45**。
///
/// T412 之后窗口规划器的计划带 `window_planned = true`，`apply_one` 不再走那条复核。
/// 本门证明剩下的那条路在同一窗上是通的：e3d-io 两端 `DbSet` 读得出 22 个新建元素，
/// 闭包完整、`unresolved = 0`，新建 STRU 子树的根进 `regen`，且计划确实带着标记。
///
/// 只读文件：`AIOS_PROJSTRU_GEOMETRY_FILE`（默认 ams7999_0001）+ `AIOS_E3D_TEMPLATE_DIR`。
#[test]
#[ignore = "manual live: needs the real ams7999 DESI file and the E3D template directory"]
fn live_ams7999_45_to_46_plans_the_new_stru_roots_without_the_legacy_recheck() {
    use std::path::PathBuf;

    use e3d_io::db_element::{DbFilePin, template_file_for};

    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;

    let file = PathBuf::from(std::env::var("AIOS_PROJSTRU_GEOMETRY_FILE").unwrap_or_else(
        |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7999_0001".into(),
    ));
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let open = |sesno: u32| -> Arc<DbSet> {
        let set = Arc::new(
            DbSet::with_attlib_file(schema.template_dir().join("attlib.dat")).expect("attlib"),
        );
        set.add_db(DbFilePin {
            file: file.clone(),
            template: template_file_for(schema.template_dir(), "DESI").expect("DESI template"),
            db_type: Some("DESI".into()),
            sesno: Some(sesno),
        })
        .expect("pin DESI");
        set
    };
    let unit_types = resolve_delivery_unit_types(&[]);
    let (base, target) = (open(45), open(46));

    let sources = WindowRootSources::collect(&file, 45, 46, &base, &target, &unit_types, &[])
        .expect("窗口规划器必须能收集 ams7999 45→46——老收集器正是死在这一窗");
    assert!(
        sources.closure.is_complete(),
        "闭包不完整: {:?}",
        sources.closure.unreadable
    );
    assert_eq!(sources.plan.report.unresolved.len(), 0);

    // S 时刻每个根都已发布：roots_S = base 端枚举（与上面那条真库门同一手法）。
    let base_index = scan_index(&file, Some(45)).expect("scan base index");
    let roots_s: Vec<PersistedRoot> =
        enumerate_generation_roots(&base, &base_index.roots, &unit_types)
            .expect("enumerate base roots")
            .into_iter()
            .map(|root| PersistedRoot {
                refno: root.root,
                noun: root.noun,
            })
            .collect();
    let impact = sources.impact(&roots_s);
    let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
    let regen: Vec<String> = plan
        .regen
        .iter()
        .map(|root| format!("{} {}", root.root.to_pdms_str(), root.noun))
        .collect();
    println!(
        "ams7999 45→46: roots_S={} roots_T={} touched={} regen={regen:?} delete={} advance={} lazy={} degraded={:?} | {}",
        roots_s.len(),
        sources.roots_t.len(),
        impact.touched.len(),
        plan.delete.len(),
        plan.advance.len(),
        plan.lazy.len(),
        plan.degraded,
        sources.plan.report.totals_line()
    );
    for entry in sources.plan.ledger.entries() {
        println!("  ledger: {} {} {:?}", entry.refno, entry.noun, entry.kind);
    }

    assert_eq!(plan.degraded, None);

    // ① e3d-io 读得出那 22 个新建元素——old-pdms-io 的净窗口在同一窗上一条 Add 都没出
    //    （`docs/evidence/2026-09-02-planner-parity.md` §3）。
    assert_eq!(sources.plan.report.candidates, 23, "索引差分应是 +22 ~1 -0");

    // ② 老读法报 `0xCC47DF` 的那两个 refno 必须出现在账本里。101198 是子树顶（自己成根），
    //    101201 是它下面的 PANE——PANE 不是根，它上卷到 FRMW 101199，所以只查账本在不在。
    let seen: Vec<String> = sources
        .plan
        .ledger
        .entries()
        .iter()
        .map(|entry| entry.refno.to_string())
        .collect();
    for refno in ["24383/101198", "24383/101201"] {
        assert!(
            seen.iter().any(|entry| entry == refno),
            "{refno} 是 46 新建的元素，账本里必须有它: {seen:?}"
        );
    }

    // ③ 新建子树只出两个根（子树顶 STRU + 它下面那个 FRMW），其余 4429 个根凭证前移。
    assert_eq!(
        regen,
        vec![
            "24383/101198 STRU".to_string(),
            "24383/101199 FRMW".to_string()
        ],
        "新建 STRU 子树应当只排出子树顶与其下的 FRMW 两个根"
    );
    assert!(plan.delete.is_empty(), "这一窗没有元素消失");
    assert_eq!(
        plan.regen.len() + plan.advance.len() + plan.lazy.len(),
        sources.roots_t.len(),
        "每个候选根恰好落一个桶"
    );

    // 计划要带着标记走，`apply_one` 才会跳过 old-pdms-io 的存活复核。
    let base_roots = sources.roots_s.len();
    let out = plan.into_model_update_plan(7999, "DESI", 46, base_roots, Vec::new());
    assert!(
        out.window_planned,
        "窗口规划器的计划必须自报家门，否则 apply_one 还会去跑那条会炸的复核"
    );
}


/// **GitHub #76 的真库门**（`#[ignore]`，手动）：2026-10-27 那一轮增量夹具的 `data` 例留在 ams7998 里的两窗——
/// 547 把 EQUI `24382/1074`（`/AIOS-INC-DATA-EQ`）改名、549 改回，各带一个只动 `DBMDAT` 的尾会话。只改 `NAME` 的候选
/// 门放行、不带戳，不做闭包种子：两窗都一根不重算，这台 EQUI 留在 `advance`。修之前它是 `touched=1 regen=1`。
///
/// 只读文件：`AIOS_INCREMENT_FIXTURE_7998_FILE`（默认 ams7998_0001）+ E3D 模板目录。
#[test]
#[ignore = "manual live: needs the real ams7998 DESI file and the E3D template directory"]
fn live_ams7998_a_name_only_change_regenerates_no_root() {
    let file = std::path::PathBuf::from(
        std::env::var("AIOS_INCREMENT_FIXTURE_7998_FILE").unwrap_or_else(|_| {
            r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7998_0001".into()
        }),
    );
    let renamed = RefnoEnum::from(RefU64::from_two_nums(24382, 1074));
    for (base_sesno, target_sesno) in [(546, 548), (548, 550)] {
        let (sources, plan) = live_window_plan(&file, base_sesno, target_sesno);
        println!(
            "ams7998 {base_sesno}→{target_sesno}: regen={:?} delete={} advance={} lazy={} degraded={:?} | {}",
            plan.regen
                .iter()
                .map(|root| root.root.to_pdms_str())
                .collect::<Vec<_>>(),
            plan.delete.len(),
            plan.advance.len(),
            plan.lazy.len(),
            plan.degraded,
            plan_totals_line(&sources.plan.report)
        );
        assert_eq!(plan.degraded, None);
        assert_eq!(
            sources.plan.report.candidates, 2,
            "这一窗是 EQUI 改 NAME + DBMDAT 改 DBMVAL 两条"
        );
        assert_eq!(
            sources.plan.report.metadata_only, 1,
            "EQUI 只改 NAME：老名单档、门放行（元数据门关着的话这条门不成立）"
        );
        assert!(
            plan.regen.is_empty(),
            "只改 NAME 不该让任何根重算: {:?}",
            plan.regen
        );
        assert!(plan.delete.is_empty());
        assert!(
            plan.advance.contains(&renamed),
            "改名的那台 EQUI 是已发布的根，这一窗按 advance 走"
        );
    }
}


/// **GitHub #75 的真库门**（`#[ignore]`，手动）：ams7997 385→387——2026-10-26 23:13 那一次 SAVEWORK，BRAN
/// 真文件门：`enumerate_generation_roots`（串行）与 `_parallel`（前沿展开 + map_init 分段）
/// 在 ams7997 上产出**逐字相等**的根集（含顺序）——并行版默认路径跑在 7997 重链上，
/// `AIOS_ROOT_ENUMERATION_PARITY` 对拍只盖 T 端增量半边，串行基线靠这条钉。
/// 只读文件：`AIOS_PROJAMS_7997_FILE`（默认 ams7997_0001）+ E3D 模板目录。
#[test]
#[ignore = "manual live: needs the real ams7997 DESI file and the E3D template directory"]
fn live_ams7997_enumeration_serial_matches_parallel() {
    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::e3d_collector::open_pinned_set;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;
    use crate::fast_model::e3d_model_service::scan_index;

    let file =
        std::path::PathBuf::from(std::env::var("AIOS_PROJAMS_7997_FILE").unwrap_or_else(
            |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7997_0001".into(),
        ));
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let index = scan_index(&file, None).expect("scan index");
    let sesno = e3d_io::ReadOnlyEngine::open(&file)
        .expect("open 7997")
        .session()
        .sesno;
    let started = std::time::Instant::now();
    let set = open_pinned_set(&schema, &file, "DESI", sesno).expect("pin DESI");
    let pin_once_ms = started.elapsed().as_millis();
    let unit_types = resolve_delivery_unit_types(&[]);
    let started = std::time::Instant::now();
    let serial =
        enumerate_generation_roots(&set, &index.roots, &unit_types).expect("serial roots");
    let serial_ms = started.elapsed().as_millis();
    // 审核 N2 附带的量：并行版一共开了几次库（引导句柄 1 次 + `map_init` 每个 rayon 分段 1 次）。
    // 只量不判：分段数随线程数与切分变。
    let reads_before = e3d_io::read_stats::snapshot();
    let started = std::time::Instant::now();
    let parallel = enumerate_generation_roots_parallel(
        &file,
        sesno,
        &index.db_type,
        &index.roots,
        &unit_types,
    )
    .expect("parallel roots");
    let parallel_ms = started.elapsed().as_millis();
    let parallel_opens = e3d_io::read_stats::snapshot()
        .delta_from(reads_before)
        .database_opens;
    assert_eq!(
        serial,
        parallel,
        "并行枚举必须与串行逐字相等（根 {} 个）",
        serial.len()
    );
    println!(
        "ams7997 生成根枚举：serial={serial_ms}ms parallel={parallel_ms}ms roots={} \
         parallel_database_opens={parallel_opens} pin_once={pin_once_ms}ms rayon_threads={}",
        serial.len(),
        rayon::current_num_threads()
    );
}


/// `24381/145764` 只把 `HPOS` 的 U 从 450 改到 950（连带 `CACHID`），紧跟一个只动 `DBMDAT` 的尾会话。
/// 规划器的账：这条 BRAN 上卷、不出单元、记 1 条派生容器，根进 `regen`；回执那一行只有计划半。
/// （执行结果是另一回事：管身落在已存的管件点之间，这一窗几何一条都不变，E3D 的 RVM 也不变。）
///
/// 只读文件：`AIOS_HPOS_ONLY_7997_FILE`（默认 ams7997_0001）+ E3D 模板目录。
#[test]
#[ignore = "manual live: needs the real ams7997 DESI file and the E3D template directory"]
fn live_ams7997_385_to_387_a_bran_hpos_only_change_plans_one_derived_container() {
    let file =
        std::path::PathBuf::from(std::env::var("AIOS_HPOS_ONLY_7997_FILE").unwrap_or_else(
            |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7997_0001".into(),
        ));
    let (sources, plan) = live_window_plan(&file, 385, 387);
    let line = plan_totals_line(&sources.plan.report);
    println!(
        "ams7997 385→387: regen={:?} delete={} advance={} lazy={} degraded={:?} | {line}",
        plan.regen
            .iter()
            .map(|root| format!("{} {}", root.root.to_pdms_str(), root.noun))
            .collect::<Vec<_>>(),
        plan.delete.len(),
        plan.advance.len(),
        plan.lazy.len(),
        plan.degraded,
    );
    for entry in sources.plan.ledger.entries() {
        println!("  ledger: {} {} {:?}", entry.refno, entry.noun, entry.kind);
    }
    assert_eq!(plan.degraded, None);
    assert_eq!(
        plan.regen
            .iter()
            .map(|root| format!("{} {}", root.root.to_pdms_str(), root.noun))
            .collect::<Vec<_>>(),
        vec!["24381/145764 BRAN".to_string()],
        "只有改了 HPOS 的那条 BRAN 进 regen"
    );
    assert_eq!(sources.plan.report.units_to_regenerate, 0);
    assert_eq!(sources.plan.report.derived_to_regenerate, 1);
    assert_eq!(
        line,
        "window 385→387: candidates=2 (+0 ~2 -0) rolled_up=1 unchanged=0 no_model=1 \
         (metadata_only=0 unread_attribute=0 cache_stamp=0) unresolved=0 cascades=0 units regen=0 \
         remove=0 derived=1",
        "回执那一行只印计划半（没跑过的执行账不在里面）"
    );
}


/// **W3.2 的「先量再定」那一步**（核对表 §9「慢」档 R17–R20 / 开发计划 W3.2）。
///
/// 祖先抢占去重要不要立项，定性早就有了——「多做不是漏做」。缺的是量：真实窗口里
/// 嵌套根**多常见**、被两个以上根盖住的元素**多到什么程度**。两个观测量
/// [`WindowRootSources::nested_roots`] / [`WindowRootSources::duplicate_coverage_elements`]
/// 早就在算、也早就随窗口 warning 打出来了，但从来没有人在整个语料上收过一遍。
///
/// 这条测试只做收集：**一个断言都不下在数值上**。它不是回归门——嵌套根多少是语料的
/// 性质，不是代码的契约，钉住它只会在换语料那天红一次然后被人改掉。它是一次可复跑的
/// 测量，产物是打印出来的分布。
///
/// 五个开关全默认关（级联零 I/O），所以量到的就是今天生产路径上的形状。
///
/// 环境变量：`AIOS_POSREF_DIRS`（`;` 分隔，覆盖语料目录）、`AIOS_NESTED_WINDOWS_PER_DB`
/// （每库取最后几步，默认 3）、`AIOS_E3D_TEMPLATE_DIR`。
#[test]
#[ignore = "manual live: measures nested-root cost across the DESI corpus; needs the E3D template directory"]
fn live_corpus_nested_root_and_duplicate_coverage_measurement() {
    use std::path::PathBuf;

    use e3d_io::db_element::{DbFilePin, template_file_for};
    use e3d_io::engine::ReadOnlyEngine;
    use e3d_io::session::SessionSelector;

    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;
    use crate::data_interface::reverse_reference::sources_in_dir;

    const DEFAULT_DIRS: [&str; 5] = [
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaCatalogue\acp000",
        r"D:\AVEVA\Projects\E3D3.1\ZDJ\ZDJ000",
        r"D:\AVEVA\Projects\E3D3.1\YCYK-E3D\acw000",
    ];
    let dirs: Vec<PathBuf> = match std::env::var("AIOS_POSREF_DIRS") {
        Ok(value) => value.split(';').map(PathBuf::from).collect(),
        Err(_) => DEFAULT_DIRS.iter().map(PathBuf::from).collect(),
    };
    let per_db: usize = std::env::var("AIOS_NESTED_WINDOWS_PER_DB")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(3);

    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let unit_types = resolve_delivery_unit_types(&[]);
    let attlib = schema.template_dir().join("attlib.dat");
    let desi_template =
        template_file_for(schema.template_dir(), "DESI").expect("DESI template");

    let mut windows = 0usize;
    let mut windows_with_nesting = 0usize;
    let mut dbs_measured = 0usize;
    let mut nested_total = 0usize;
    let mut nested_max = (0usize, String::new());
    let mut duplicate_total = 0usize;
    let mut duplicate_max = (0usize, String::new());
    let mut roots_total = 0usize;
    let mut indexed_total = 0usize;

    for dir in &dirs {
        if !dir.is_dir() {
            continue;
        }
        let Ok(sources) = sources_in_dir(dir, &["DESI"]) else {
            continue;
        };
        for source in sources {
            let file = source.file.clone();
            let Ok(mut engine) = ReadOnlyEngine::open(&file) else {
                continue;
            };
            let Ok(sessions) = engine.sessions() else {
                continue;
            };
            let mut sesnos: Vec<u32> =
                sessions.iter().map(|session| session.session_id).collect();
            sesnos.sort_unstable();
            sesnos.dedup();
            if sesnos.len() < 2 {
                continue;
            }
            let Ok(steps) =
                engine.diff_steps(SessionSelector::Exact(sesnos[0]), SessionSelector::Latest)
            else {
                continue;
            };
            let picked: Vec<(u32, u32)> = steps
                .iter()
                .rev()
                .take(per_db)
                .rev()
                .map(|step| (step.from.sesno, step.to.sesno))
                .collect();
            drop(engine);
            if picked.is_empty() {
                continue;
            }
            dbs_measured += 1;

            let open = |sesno: u32| -> Option<Arc<DbSet>> {
                let set = Arc::new(DbSet::with_attlib_file(&attlib).ok()?);
                set.add_db(DbFilePin {
                    file: file.clone(),
                    template: desi_template.clone(),
                    db_type: Some("DESI".into()),
                    sesno: Some(sesno),
                })
                .ok()?;
                Some(set)
            };
            for (base_sesno, target_sesno) in picked {
                let (Some(base), Some(target)) = (open(base_sesno), open(target_sesno)) else {
                    continue;
                };
                let Ok(sources) = WindowRootSources::collect(
                    &file,
                    base_sesno,
                    target_sesno,
                    &base,
                    &target,
                    &unit_types,
                    &[],
                ) else {
                    continue;
                };
                let label = format!(
                    "{} {base_sesno}→{target_sesno}",
                    file.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default()
                );
                windows += 1;
                roots_total += sources.roots_t.len();
                indexed_total += sources.index_keys;
                nested_total += sources.nested_roots;
                duplicate_total += sources.duplicate_coverage_elements;
                if sources.nested_roots > nested_max.0 {
                    nested_max = (sources.nested_roots, label.clone());
                }
                if sources.duplicate_coverage_elements > duplicate_max.0 {
                    duplicate_max = (sources.duplicate_coverage_elements, label.clone());
                }
                if sources.nested_roots > 0 {
                    windows_with_nesting += 1;
                    println!(
                        "  {label}: roots_T={} index_keys={} nested_roots={} duplicate_coverage_elements={}",
                        sources.roots_t.len(),
                        sources.index_keys,
                        sources.nested_roots,
                        sources.duplicate_coverage_elements
                    );
                }
            }
        }
    }

    println!("=========== W3.2 嵌套根成本基线 ===========");
    println!(
        "语料目录 {} 个，量到 {dbs_measured} 个 DESI 库 / {windows} 窗（每库最后 {per_db} 步）",
        dirs.len()
    );
    println!(
        "有嵌套根的窗：{windows_with_nesting} / {windows}（{:.1}%）",
        if windows == 0 {
            0.0
        } else {
            windows_with_nesting as f64 * 100.0 / windows as f64
        }
    );
    println!(
        "nested_roots 合计 {nested_total}（占 roots_T 合计 {roots_total} 的 {:.2}%），单窗最大 {} @ {}",
        if roots_total == 0 {
            0.0
        } else {
            nested_total as f64 * 100.0 / roots_total as f64
        },
        nested_max.0,
        nested_max.1
    );
    println!(
        "duplicate_coverage_elements 合计 {duplicate_total}（占索引键合计 {indexed_total} 的 {:.2}%），单窗最大 {} @ {}",
        if indexed_total == 0 {
            0.0
        } else {
            duplicate_total as f64 * 100.0 / indexed_total as f64
        },
        duplicate_max.0,
        duplicate_max.1
    );
    assert!(windows > 0, "一窗都没量到：语料目录或模板目录不对");
}


/// **S8 探针**（开发计划 2026-09-15 §4 S8 / 取证文档 §7 P4，`#[ignore]` 手动、只作结论不接线）：沿五个项目目录
/// （与 [`live_corpus_metadata_only_gate_two_state_over_every_desi_db`] 同一份默认目录，`AIOS_POSREF_DIRS` 可覆盖）
/// 每个 DESI 库的整条会话链（`AIOS_CACHID_PROBE_STEPS_PER_DB` 限每库最后 K 步，默认 0 = 整条链），对每一个
/// 真变了的 Modified 候选记三维：**`CACHID` 四态**（变 / 有值未变 / 0·unset 未变 / noun 无此属性）×
/// **除 `CACHID` 之外的变更类别**（换类型改挂 / 含 DCHC 4 / 1·2 / 3 / 字典外 / 只 0 / 只成员表 / 只 CACHID / opaque）×
/// **我方判定**（skip / transform / regen，按候选、不问开关）。
///
/// 要回答的（取证文档 §7 P4）：「有 DCHC≠0 属性变 ⇒ `CACHID` 变」在语料上成不成立——成立则 `CACHID` 可作分类器的
/// **离线校验 oracle**（不是判据：写它的一方不在 core，缓存模式关着时不一定写）；顺带答 §4.4 的开放问题（哪些 noun 上
/// 真有值、"1" 是计数还是旗标），「只 CACHID」的跳动能不能用同窗子树内的变化解释，以及 `CACHID` 混进差分对我方三档的
/// 影响（字典没收它 → 混进来就不放行、也不刚）。
///
/// 结论是语料的性质，不下数值断言；报告写到 `AIOS_CACHID_PROBE_REPORT`
/// （默认 `docs/evidence/2026-09-16-cachid-consistency-corpus.md`，按政策不入库）。
#[test]
#[ignore = "manual live: walks every DESI database in the sample corpus; needs the E3D template directory"]
fn probe_cachid_consistency() {
    use std::path::PathBuf;
    use std::time::Instant;

    use e3d_io::db_element::{DbElementError, DbFilePin, template_file_for};
    use e3d_io::engine::ReadOnlyEngine;
    use e3d_io::index::IndexCandidate;

    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::reverse_reference::sources_in_dir;

    const DEFAULT_DIRS: [&str; 5] = [
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaCatalogue\acp000",
        r"D:\AVEVA\Projects\E3D3.1\ZDJ\ZDJ000",
        r"D:\AVEVA\Projects\E3D3.1\YCYK-E3D\acw000",
    ];
    const EXAMPLE_LIMIT: usize = 60;
    const EXAMPLES_PER_NOUN: usize = 6;
    /// 一窗变的元素超过这么多就不算祖先链（只 CACHID 的成因记 `Unjudged`）。
    const ANCESTRY_LIMIT: usize = 5000;
    /// N2 / t-334 的三分栏（只在额外戳旋钮非空时用到）。
    const STAMP_TODAY: &str = "只 CACHID（今天的口径）";
    const STAMP_WITH_CACHID: &str = "CACHID + 额外名字（题 A）";
    const STAMP_WITHOUT_CACHID: &str = "只额外名字、CACHID 没动（题 B 新增）";
    let dirs: Vec<PathBuf> = match std::env::var("AIOS_POSREF_DIRS") {
        Ok(value) => value.split(';').map(PathBuf::from).collect(),
        Err(_) => DEFAULT_DIRS.iter().map(PathBuf::from).collect(),
    };
    let per_db: usize = std::env::var("AIOS_CACHID_PROBE_STEPS_PER_DB")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    // N2 / t-334：额外当成戳的名字。缺省空——空的时候下面那一段整段不跑、报告也不多一个字。
    let extra_stamp = extra_stamp_names("AIOS_CACHID_PROBE_EXTRA_STAMP_NAMES");
    let report_path = PathBuf::from(std::env::var("AIOS_CACHID_PROBE_REPORT").unwrap_or_else(
        |_| {
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/docs/evidence/2026-09-16-cachid-consistency-corpus.md"
            )
            .into()
        },
    ));

    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let attlib = schema.template_dir().join("attlib.dat");
    let desi_template =
        template_file_for(schema.template_dir(), "DESI").expect("DESI template");

    let started = Instant::now();
    let mut dbs_seen = 0usize;
    let mut dbs_measured = 0usize;
    let mut windows = 0usize;
    let mut windows_skipped = 0usize;
    let mut windows_with_cachid_change = 0usize;
    let mut candidates = 0usize;
    let mut diffed = 0usize;
    let mut cachid_unreadable = 0usize;
    let mut placement_excluded = 0usize;
    let mut cells: BTreeMap<(ProbeChangeClass, ProbeVerdict), ProbeCell> = BTreeMap::new();
    let mut nouns: BTreeMap<String, CachidNounTally> = BTreeMap::new();
    let mut shapes: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut transitions: BTreeMap<String, usize> = BTreeMap::new();
    // 「只 DCHC=0」候选上的属性名 × CACHID 四态；「含字典外名字」候选上的字典外名字 × CACHID 四态。
    let mut zero_names: BTreeMap<String, ProbeCell> = BTreeMap::new();
    let mut non_dictionary_names: BTreeMap<String, ProbeCell> = BTreeMap::new();
    // N2 / t-334：「若额外名字也算戳」的候选级三分栏 + 被挡住的那些是被什么挡的。旋钮空时全程不填。
    let mut stamp_totals: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut stamp_by_noun: BTreeMap<(&'static str, String), usize> = BTreeMap::new();
    let mut stamp_by_db: BTreeMap<(&'static str, String), usize> = BTreeMap::new();
    let mut stamp_blocked: BTreeMap<&'static str, usize> = BTreeMap::new();
    // `CACHID` 混进差分把我方判定从「若忽略它」推到了哪里：`(忽略它的判定, 实际判定)`。
    let mut verdict_shifts: BTreeMap<(ProbeVerdict, ProbeVerdict), usize> = BTreeMap::new();
    // Q5 的地（2026-09-19 `SPAMAP` 进戳表之后加的桶）：只动了摆放的候选里，戳跟着跳的是哪几个——
    // 形状（[`placement_stamp_shape`]）× 我方判定 `[transform, regen, skip]`，再按 noun / 库 / 被排除的原因拆。
    let mut placement_shapes: BTreeMap<String, [usize; 3]> = BTreeMap::new();
    let mut placement_shape_nouns: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut placement_shape_anchor_nouns: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut placement_shape_dbs: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut placement_shape_excluded: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut cachid_only_causes: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut cachid_only_examples: Vec<String> = Vec::new();
    let mut cachid_only_examples_per_noun: BTreeMap<String, usize> = BTreeMap::new();
    let mut zero_with_cachid_examples: Vec<String> = Vec::new();
    let mut silent_change_examples: Vec<String> = Vec::new();

    for dir in &dirs {
        if !dir.is_dir() {
            println!("skip dir {}: not a directory", dir.display());
            continue;
        }
        let Ok(sources) = sources_in_dir(dir, &["DESI"]) else {
            continue;
        };
        for source in sources {
            dbs_seen += 1;
            let file = source.file.clone();
            let name = file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let sessions: Vec<u32> = match ReadOnlyEngine::open(&file)
                .ok()
                .and_then(|mut engine| engine.sessions().ok())
            {
                Some(sessions) => sessions.iter().map(|session| session.session_id).collect(),
                None => {
                    println!("skip {name}: cannot read the session chain");
                    continue;
                }
            };
            // 链是新→旧：相邻两项 (older, newer) 就是一步；最后 K 步就是链头的 K 对。
            let mut picked: Vec<(u32, u32)> = sessions
                .windows(2)
                .take(if per_db == 0 { usize::MAX } else { per_db })
                .map(|pair| (pair[1], pair[0]))
                .collect();
            picked.reverse();
            if picked.is_empty() {
                continue;
            }
            dbs_measured += 1;
            let open = |sesno: u32| -> Option<Arc<DbSet>> {
                let set = Arc::new(DbSet::with_attlib_file(&attlib).ok()?);
                set.add_db(DbFilePin {
                    file: file.clone(),
                    template: desi_template.clone(),
                    db_type: Some("DESI".into()),
                    sesno: Some(sesno),
                })
                .ok()?;
                Some(set)
            };
            let mut db_cachid_changes = 0usize;
            for (base_sesno, target_sesno) in picked {
                let label = format!("{name} {base_sesno}→{target_sesno}");
                let window = match collect_window(&file, base_sesno, target_sesno) {
                    Ok(window) => window,
                    Err(error) => {
                        windows_skipped += 1;
                        println!("skip {label}: {error}");
                        continue;
                    }
                };
                let (Some(base), Some(target)) = (open(base_sesno), open(target_sesno)) else {
                    windows_skipped += 1;
                    println!("skip {label}: cannot pin both ends");
                    continue;
                };
                windows += 1;
                candidates += window.diff.changes.len();

                // 第一遍：每个真变了的 Modified 候选记一行；新建 / 删除的只留 refno（给「只 CACHID」找成因用）。
                let mut rows: Vec<ProbeRow> = Vec::new();
                let mut inserted: Vec<RefNo> = Vec::new();
                let mut deleted: Vec<RefNo> = Vec::new();
                for candidate in &window.diff.changes {
                    let refno = match candidate {
                        IndexCandidate::Inserted { refno, .. } => {
                            inserted.push(*refno);
                            continue;
                        }
                        IndexCandidate::Deleted { refno, .. } => {
                            deleted.push(*refno);
                            continue;
                        }
                        IndexCandidate::Modified { refno, .. } => *refno,
                    };
                    let Ok(diff) = e3d_model::diff_element(&base, &target, refno) else {
                        continue;
                    };
                    if diff.is_unchanged() {
                        continue;
                    }
                    diffed += 1;
                    let cachid_changed = diff.attributes.iter().any(|name| name == "CACHID");
                    let read = |set: &Arc<DbSet>| set.element(refno).attribute("CACHID");
                    let (state, values) = match (read(&base), read(&target)) {
                        (Err(DbElementError::UnknownAttribute { .. }), _)
                        | (_, Err(DbElementError::UnknownAttribute { .. })) => {
                            (CachidState::Absent, None)
                        }
                        (Ok(before), Ok(after)) => {
                            if cachid_changed {
                                (CachidState::Changed, Some((before, after)))
                            } else if cachid_is_blank(&before) && cachid_is_blank(&after) {
                                (CachidState::UnchangedUnset, None)
                            } else {
                                (CachidState::UnchangedSet, None)
                            }
                        }
                        _ => {
                            cachid_unreadable += 1;
                            continue;
                        }
                    };
                    let class = probe_change_class(&diff, cachid_changed);
                    if !extra_stamp.is_empty() {
                        let bucket = if stamp_only(&diff) {
                            Some(STAMP_TODAY)
                        } else if stamp_only_with(&diff, &extra_stamp) {
                            if cachid_changed {
                                Some(STAMP_WITH_CACHID)
                            } else {
                                Some(STAMP_WITHOUT_CACHID)
                            }
                        } else {
                            None
                        };
                        match bucket {
                            Some(bucket) => {
                                *stamp_totals.entry(bucket).or_default() += 1;
                                *stamp_by_noun
                                    .entry((bucket, diff.noun.clone()))
                                    .or_default() += 1;
                                *stamp_by_db.entry((bucket, name.clone())).or_default() += 1;
                            }
                            // 题 A 的余数：戳与额外名字都跳了、却仍不算「只戳」——记下挡住它的是什么。
                            None if cachid_changed
                                && diff.attributes.iter().any(|attribute| {
                                    extra_stamp
                                        .iter()
                                        .any(|allowed| allowed == attribute.as_str())
                                }) =>
                            {
                                let reason = if diff.type_changed.is_some()
                                    || diff.owner_changed.is_some()
                                {
                                    "换类型 / 改挂"
                                } else if diff.members.is_some() {
                                    "成员表也变了"
                                } else if diff.opaque {
                                    "opaque"
                                } else {
                                    "还动了别的属性"
                                };
                                *stamp_blocked.entry(reason).or_default() += 1;
                            }
                            None => {}
                        }
                    }
                    let (verdict, excluded) = probe_verdict(&base, &target, refno, &diff);
                    if excluded.is_some() {
                        placement_excluded += 1;
                    }
                    if diff.is_placement_only() {
                        let shape = placement_stamp_shape(&diff);
                        let slot = placement_shapes.entry(shape.clone()).or_default();
                        slot[match verdict {
                            ProbeVerdict::Transform => 0,
                            ProbeVerdict::Regen => 1,
                            ProbeVerdict::Skip => 2,
                        }] += 1;
                        *placement_shape_nouns
                            .entry((shape.clone(), diff.noun.clone()))
                            .or_default() += 1;
                        if verdict == ProbeVerdict::Transform {
                            *placement_shape_anchor_nouns
                                .entry((shape.clone(), diff.noun.clone()))
                                .or_default() += 1;
                        }
                        *placement_shape_dbs
                            .entry((shape.clone(), name.clone()))
                            .or_default() += 1;
                        if let Some(reason) = &excluded {
                            *placement_shape_excluded
                                .entry((shape, anonymize_refnos(reason)))
                                .or_default() += 1;
                        }
                    }
                    let transition = values.as_ref().map(|(before, after)| {
                        *shapes
                            .entry(cachid_transition_shape(before, after))
                            .or_default() += 1;
                        format!("{} → {}", render_cachid(before), render_cachid(after))
                    });
                    let verdict_sans_cachid =
                        if cachid_changed && class != ProbeChangeClass::CachidOnly {
                            // 忽略 `CACHID` 再判一次：差的就是它把我方推到哪儿去了。
                            let mut sans = diff.clone();
                            sans.attributes.retain(|name| name != "CACHID");
                            Some(probe_verdict(&base, &target, refno, &sans).0)
                        } else {
                            None
                        };
                    rows.push(ProbeRow {
                        refno,
                        noun: diff.noun.clone(),
                        state,
                        class,
                        verdict,
                        verdict_sans_cachid,
                        transition,
                        other_names: diff
                            .attributes
                            .iter()
                            .filter(|name| name.as_str() != "CACHID")
                            .cloned()
                            .collect(),
                        members_changed: diff.members.is_some(),
                    });
                }

                // 「只 CACHID」的成因：同窗别的变化（真变了的 Modified、新建、删除）的严格祖先集合。
                let has_cachid_only = rows
                    .iter()
                    .any(|row| row.class == ProbeChangeClass::CachidOnly);
                let changed_below: Option<BTreeSet<(u32, u32)>> = if !has_cachid_only {
                    None
                } else {
                    let others: Vec<(RefNo, &Arc<DbSet>)> = rows
                        .iter()
                        .filter(|row| row.class != ProbeChangeClass::CachidOnly)
                        .map(|row| (row.refno, &target))
                        .chain(inserted.iter().map(|refno| (*refno, &target)))
                        .chain(deleted.iter().map(|refno| (*refno, &base)))
                        .collect();
                    if others.len() > ANCESTRY_LIMIT {
                        None
                    } else {
                        let mut ancestors = BTreeSet::new();
                        for (refno, set) in others {
                            if let Ok(chain) = owner_chain_in_set(set, refno) {
                                ancestors.extend(chain.iter().map(|ancestor| {
                                    let ancestor = refno_to_e3d(*ancestor);
                                    (ancestor.word0, ancestor.word1)
                                }));
                            }
                        }
                        Some(ancestors)
                    }
                };
                let mut window_other_nouns: BTreeMap<String, usize> = BTreeMap::new();
                for row in &rows {
                    if row.class != ProbeChangeClass::CachidOnly {
                        *window_other_nouns.entry(row.noun.clone()).or_default() += 1;
                    }
                }
                let others_total: usize =
                    window_other_nouns.values().sum::<usize>() + inserted.len() + deleted.len();
                let context = {
                    let mut by_count: Vec<(&String, &usize)> =
                        window_other_nouns.iter().collect();
                    by_count.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
                    let mut parts: Vec<String> = by_count
                        .iter()
                        .take(6)
                        .map(|(noun, count)| format!("{noun}×{count}"))
                        .collect();
                    if !inserted.is_empty() {
                        parts.push(format!("新建×{}", inserted.len()));
                    }
                    if !deleted.is_empty() {
                        parts.push(format!("删除×{}", deleted.len()));
                    }
                    parts.join(" ")
                };

                // 第二遍：记账。
                let mut window_cachid_changes = 0usize;
                for row in &rows {
                    cells.entry((row.class, row.verdict)).or_insert([0; 4])
                        [row.state.index()] += 1;
                    if row.class == ProbeChangeClass::DchcZeroOnly {
                        for name in &row.other_names {
                            zero_names.entry(name.clone()).or_insert([0; 4])
                                [row.state.index()] += 1;
                        }
                    }
                    if row.class == ProbeChangeClass::NonDictionary {
                        for name in &row.other_names {
                            if crate::data_interface::model_impact::raw_dchc_code(name)
                                .is_none()
                            {
                                non_dictionary_names.entry(name.clone()).or_insert([0; 4])
                                    [row.state.index()] += 1;
                            }
                        }
                    }
                    let cause =
                        (row.class == ProbeChangeClass::CachidOnly).then(
                            || match &changed_below {
                                None => CachidOnlyCause::Unjudged,
                                Some(ancestors)
                                    if ancestors
                                        .contains(&(row.refno.word0, row.refno.word1)) =>
                                {
                                    CachidOnlyCause::SubtreeChanged
                                }
                                Some(_) => CachidOnlyCause::NothingBelow,
                            },
                        );
                    if let Some(cause) = cause {
                        *cachid_only_causes
                            .entry(match cause {
                                CachidOnlyCause::SubtreeChanged => {
                                    "子树内同窗有变（真变 / 新建 / 删除）"
                                }
                                CachidOnlyCause::NothingBelow => "子树内一个都没变",
                                CachidOnlyCause::Unjudged => "未判（同窗变的元素太多）",
                            })
                            .or_default() += 1;
                    }
                    if row.state.carries() {
                        let noun = nouns.entry(row.noun.clone()).or_default();
                        noun.carrying += 1;
                        if row.state.maintained() {
                            noun.maintained += 1;
                        }
                        if row.state == CachidState::Changed {
                            noun.changed += 1;
                            if row.class == ProbeChangeClass::CachidOnly {
                                noun.cachid_only += 1;
                                if cause == Some(CachidOnlyCause::SubtreeChanged) {
                                    noun.cachid_only_explained += 1;
                                }
                            }
                            if row.class.core_redraws() {
                                noun.changed_core_redraws += 1;
                            } else if row.class.core_silent() {
                                noun.changed_core_silent += 1;
                            }
                            if let Some(transition) = &row.transition {
                                *noun.transitions.entry(transition.clone()).or_default() += 1;
                            }
                        } else if row.state == CachidState::UnchangedSet
                            && row.class.core_redraws()
                        {
                            noun.unchanged_core_redraws += 1;
                        }
                    }
                    let Some(transition) = &row.transition else {
                        continue;
                    };
                    window_cachid_changes += 1;
                    *transitions.entry(transition.clone()).or_default() += 1;
                    if let Some(sans) = row.verdict_sans_cachid {
                        if sans != row.verdict {
                            *verdict_shifts.entry((sans, row.verdict)).or_default() += 1;
                        }
                    }
                    let others_note = if others_total > 0 {
                        format!("｜ 同窗其它变化 {others_total}（{context}）")
                    } else {
                        "｜ 同窗没有别的变化".to_string()
                    };
                    match row.class {
                        ProbeChangeClass::CachidOnly => {
                            let per_noun = cachid_only_examples_per_noun
                                .entry(row.noun.clone())
                                .or_default();
                            if *per_noun < EXAMPLES_PER_NOUN
                                && cachid_only_examples.len() < EXAMPLE_LIMIT
                            {
                                *per_noun += 1;
                                cachid_only_examples.push(format!(
                                    "{label}: {} {} `{transition}` ｜ {} {others_note}",
                                    row.refno,
                                    row.noun,
                                    match cause {
                                        Some(CachidOnlyCause::SubtreeChanged) => "子树内有变",
                                        Some(CachidOnlyCause::NothingBelow) => "子树内无变",
                                        _ => "未判",
                                    }
                                ));
                            }
                        }
                        ProbeChangeClass::DchcZeroOnly => {
                            if zero_with_cachid_examples.len() < EXAMPLE_LIMIT {
                                zero_with_cachid_examples.push(format!(
                                    "{label}: {} {} `{transition}` 其它变更 {:?}{} → 我方 {}（忽略 CACHID 则 {}）{others_note}",
                                    row.refno,
                                    row.noun,
                                    row.other_names,
                                    if row.members_changed { "（成员表也变了）" } else { "" },
                                    row.verdict.label(),
                                    row.verdict_sans_cachid.map(ProbeVerdict::label).unwrap_or("—"),
                                ));
                            }
                        }
                        class if class.core_silent() => {
                            if silent_change_examples.len() < EXAMPLE_LIMIT {
                                silent_change_examples.push(format!(
                                    "{label}: {} {} `{transition}` 其它变更 {:?}{}",
                                    row.refno,
                                    row.noun,
                                    row.other_names,
                                    if row.members_changed {
                                        "（成员表也变了）"
                                    } else {
                                        ""
                                    },
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                if window_cachid_changes > 0 {
                    windows_with_cachid_change += 1;
                    db_cachid_changes += window_cachid_changes;
                }
            }
            println!(
                "{name}: sessions={} windows={} cachid_changes={db_cachid_changes} elapsed={:.1}s",
                sessions.len(),
                sessions.len().saturating_sub(1),
                started.elapsed().as_secs_f64()
            );
        }
    }

    // 汇总：oracle 两个方向的分子分母。
    let sum_cells = |pick: &dyn Fn(ProbeChangeClass, ProbeVerdict) -> bool| -> ProbeCell {
        let mut total: ProbeCell = [0; 4];
        for ((class, verdict), cell) in &cells {
            if pick(*class, *verdict) {
                for (slot, value) in total.iter_mut().zip(cell) {
                    *slot += value;
                }
            }
        }
        total
    };
    let all = sum_cells(&|_, _| true);
    let redraws = sum_cells(&|class, _| class.core_redraws());
    let silent = sum_cells(&|class, _| class.core_silent());
    let cachid_only = sum_cells(&|class, _| class == ProbeChangeClass::CachidOnly);
    let cachid_changed_total = cell_changed(&all);
    let cachid_changed_redraws = cell_changed(&redraws);
    let cachid_changed_silent = cell_changed(&silent);
    let cachid_changed_only = cell_changed(&cachid_only);

    let mut report = String::new();
    report.push_str("# `CACHID` 一致性普查（S8）· DESI 全语料三维交叉表\n\n");
    report.push_str(&format!(
        "> 生成：`window_root_plan::tests::probe_cachid_consistency`，{}；目录 {}；每库步数 {}；耗时 {:.0}s。\
         按政策不入库（`docs/evidence/`）。只作结论，不接线。\n\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M"),
        dirs.iter()
            .map(|dir| format!("`{}`", dir.display()))
            .collect::<Vec<_>>()
            .join("、"),
        if per_db == 0 {
            "整条链".to_string()
        } else {
            per_db.to_string()
        },
        started.elapsed().as_secs_f64()
    ));
    report.push_str("## 口径\n\n");
    report.push_str(
        "每个真变了的 Modified 候选（L2 差分 `is_unchanged` 为假）记三维：**`CACHID` 四态**——两端值不同 / noun 带它且至少一端非 0 \
         / noun 带它但两端都是 0 或 unset（没人写过） / noun 的模板里没有它（`UnknownAttribute`）；**除 `CACHID` 之外的变更类别**——先结构\
         （换类型 / 改挂）再按变更属性的字典 DCHC 取最重一档（4 > 1/2 > 3 > 字典外 > 0），属性没变时看成员表，再看是不是只有 `CACHID`，\
         最后 `opaque`；**我方判定**——`change_metadata_tier` 放行 = skip、`is_placement_only` ∧ `rigid_anchor` 判刚 = transform、其余 regen\
         （按候选判，不问 `model_transform_cheap_path` 开关）。「core 会重画」= 换类型 / 改挂或含 DCHC ≠ 0 的属性（取证文档 §3–§4 的交互路口径）；\
         「core 不重画」= 只 DCHC=0 / 只字典外名字 / 只成员表。`CACHID` 是 `WORD` 型、无反哈希文本，原始字按整数印。\
         「只 CACHID」的候选另判成因：同一窗里真变了 / 新建 / 删除的元素有没有以它为严格祖先的。\n\n",
    );
    report.push_str("## 规模\n\n");
    report.push_str(&format!(
        "| 项 | 数 |\n|---|---:|\n| DESI 库（目录里认出的） | {dbs_seen} |\n| 有会话链可走的库 | {dbs_measured} |\n\
         | 跑过的窗 | {windows} |\n| 跳过的窗（窗口收集失败 / 端点钉不住） | {windows_skipped} |\n\
         | 索引候选总数 | {candidates} |\n| 做了 L2 差分且真变了的 Modified 候选 | {diffed} |\n\
         | 其中 noun 带 `CACHID` | {} |\n| 其中 `CACHID` 被写过（任一端非 0） | {} |\n| 其中 `CACHID` 变了 | {cachid_changed_total} |\n\
         | `CACHID` 变过的窗 | {windows_with_cachid_change} |\n| 只有 `CACHID` 变的候选 | {cachid_changed_only} |\n\
         | 位姿候选被锚点排除（或算不出）而落 regen | {placement_excluded} |\n\
         | `CACHID` 读不出（两端之一非 `UnknownAttribute` 的读错，未入表） | {cachid_unreadable} |\n\n",
        cell_carrying(&all),
        cell_maintained(&all),
    ));
    report.push_str("## 三维交叉表：变更类别 × 我方判定 × `CACHID` 四态\n\n");
    report.push_str(&cachid_cross_table(&cells));
    report.push_str("\n## Oracle 两个方向\n\n");
    report.push_str(
        "「带 CACHID」= noun 的模板里有它；「有值」= 任一端非 0 / unset（有人在维护）。\n\n\
         | 问题 | 分母（带 CACHID） | 分母（有值） | 分子 | 占比（带 CACHID） | 占比（有值） |\n|---|---:|---:|---:|---:|---:|\n",
    );
    report.push_str(&format!(
        "| **有 DCHC≠0 属性变（或换类型 / 改挂）⇒ `CACHID` 变？** | {} | {} | {} | {} | {} |\n",
        cell_carrying(&redraws),
        cell_maintained(&redraws),
        cachid_changed_redraws,
        percent(cachid_changed_redraws, cell_carrying(&redraws)),
        percent(cachid_changed_redraws, cell_maintained(&redraws)),
    ));
    report.push_str(&format!(
        "| 只动了 DCHC=0 / 字典外 / 成员表 ⇒ `CACHID` 变？ | {} | {} | {} | {} | {} |\n\n",
        cell_carrying(&silent),
        cell_maintained(&silent),
        cachid_changed_silent,
        percent(cachid_changed_silent, cell_carrying(&silent)),
        percent(cachid_changed_silent, cell_maintained(&silent)),
    ));
    report.push_str(&format!(
        "| 反向：`CACHID` 变了的 {cachid_changed_total} 个候选里 | 数 | 占比 |\n|---|---:|---:|\n\
         | 除它之外 core 会重画（换类型 / 改挂、DCHC 4 / 1 / 2 / 3） | {cachid_changed_redraws} | {} |\n\
         | 除它之外 core 不重画（只 DCHC=0 / 字典外 / 成员表） | {cachid_changed_silent} | {} |\n\
         | 除它之外一个字没变（只 CACHID） | {cachid_changed_only} | {} |\n\n",
        percent(cachid_changed_redraws, cachid_changed_total),
        percent(cachid_changed_silent, cachid_changed_total),
        percent(cachid_changed_only, cachid_changed_total),
    ));
    report.push_str("### 按类别看\n\n");
    report.push_str(
        "| 变更类别（除 CACHID） | 候选 | 带 CACHID | 有值 | 其中 CACHID 变 | 占比（带 CACHID） | 占比（有值） |\n|---|---:|---:|---:|---:|---:|---:|\n",
    );
    for class in ProbeChangeClass::ALL {
        let cell = sum_cells(&|c, _| c == class);
        if cell_total(&cell) == 0 {
            continue;
        }
        report.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} |\n",
            class.label(),
            cell_total(&cell),
            cell_carrying(&cell),
            cell_maintained(&cell),
            cell_changed(&cell),
            percent(cell_changed(&cell), cell_carrying(&cell)),
            percent(cell_changed(&cell), cell_maintained(&cell)),
        ));
    }
    report.push_str("\n### 按我方判定看\n\n");
    report.push_str(
        "| 我方判定 | 候选 | 带 CACHID | 有值 | 其中 CACHID 变 | 占比（有值） |\n|---|---:|---:|---:|---:|---:|\n",
    );
    for verdict in ProbeVerdict::ALL {
        let cell = sum_cells(&|_, v| v == verdict);
        report.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            verdict.label(),
            cell_total(&cell),
            cell_carrying(&cell),
            cell_maintained(&cell),
            cell_changed(&cell),
            percent(cell_changed(&cell), cell_maintained(&cell)),
        ));
    }
    report.push_str("\n## 「只 CACHID」的成因\n\n");
    report.push_str(
        "写 `CACHID` 的那一方单独动了它、元素自己的记录一个字没变。看同一窗里有没有真变了 / 新建 / 删除的元素以它为严格祖先。\n\n\
         | 成因 | 候选数 |\n|---|---:|\n",
    );
    for (cause, count) in &cachid_only_causes {
        report.push_str(&format!("| {cause} | {count} |\n"));
    }
    report.push_str("\n## `CACHID` 混进差分对我方三档的影响\n\n");
    report.push_str(
        "字典没收 `CACHID`（`raw_dchc_code` 回 `None`），它一混进差分，元数据门就不放行、`is_placement_only` 也不成立。\
         下表是「忽略 `CACHID` 再判一次」与实际判定不同的候选数（只 `CACHID` 的候选不在此列——忽略它就是「没变」，实际全 regen）。\n\n",
    );
    if verdict_shifts.is_empty() {
        report.push_str("（无：`CACHID` 从没单独把一个候选从 skip / transform 推到 regen）\n");
    } else {
        report.push_str("| 忽略 CACHID 的判定 | 实际判定 | 候选数 |\n|---|---|---:|\n");
        for ((sans, actual), count) in &verdict_shifts {
            report.push_str(&format!(
                "| {} | {} | {count} |\n",
                sans.label(),
                actual.label()
            ));
        }
    }
    report.push_str(&format!(
        "\n只有 `CACHID` 变的候选 **{cachid_changed_only}** 个今天全部 regen（上卷、级联照走）——若 `CACHID` 不是可靠的几何信号，这是白算；\
         若它是（写方在 Design 应用侧、我们从文件差分看不见的那次几何变化），这是唯一的线索。\n\n"
    ));
    report.push_str("## 按 noun：哪些 noun 上真有 `CACHID`、谁在写它\n\n");
    report.push_str(
        "只列真变了的 Modified 候选里 noun 带 `CACHID` 的；「反例」= `CACHID` 有值却没变、而 core 会重画的候选数；\
         「只 CACHID·子树有变」= 只 `CACHID` 的候选里同窗子树内有变的。\n\n\
         | noun | 带 CACHID 的候选 | 有值 | CACHID 变 | 只 CACHID | 只 CACHID·子树有变 | 变且 core 重画 | 变但 core 不重画 | 反例 | 常见值变化 |\n\
         |---|---:|---:|---:|---:|---:|---:|---:|---:|---|\n",
    );
    let mut noun_rows: Vec<(&String, &CachidNounTally)> = nouns.iter().collect();
    noun_rows.sort_by(|a, b| {
        b.1.changed
            .cmp(&a.1.changed)
            .then_with(|| b.1.maintained.cmp(&a.1.maintained))
            .then_with(|| b.1.carrying.cmp(&a.1.carrying))
            .then_with(|| a.0.cmp(b.0))
    });
    for (noun, tally) in noun_rows.iter().take(60) {
        let mut common: Vec<(&String, &usize)> = tally.transitions.iter().collect();
        common.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
        let common = common
            .iter()
            .take(3)
            .map(|(transition, count)| format!("`{transition}` ×{count}"))
            .collect::<Vec<_>>()
            .join("，");
        report.push_str(&format!(
            "| `{noun}` | {} | {} | {} | {} | {} | {} | {} | {} | {common} |\n",
            tally.carrying,
            tally.maintained,
            tally.changed,
            tally.cachid_only,
            tally.cachid_only_explained,
            tally.changed_core_redraws,
            tally.changed_core_silent,
            tally.unchanged_core_redraws
        ));
    }
    if noun_rows.len() > 60 {
        report.push_str(&format!(
            "| …（另 {} 个 noun 略） | | | | | | | | | |\n",
            noun_rows.len() - 60
        ));
    }
    report.push_str("\n## 值的形状：\"1\" 是计数还是旗标\n\n");
    report.push_str("| 形状 | 次数 |\n|---|---:|\n");
    let mut shape_rows: Vec<(&&str, &usize)> = shapes.iter().collect();
    shape_rows.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    for (shape, count) in shape_rows {
        report.push_str(&format!("| {shape} | {count} |\n"));
    }
    report.push_str("\n最常见的值变化（前 25）：\n\n| 前 → 后 | 次数 |\n|---|---:|\n");
    let mut transition_rows: Vec<(&String, &usize)> = transitions.iter().collect();
    transition_rows.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    for (transition, count) in transition_rows.iter().take(25) {
        report.push_str(&format!("| `{transition}` | {count} |\n"));
    }
    report.push_str("\n## 「只 DCHC=0」候选上的属性 × `CACHID` 四态\n\n");
    report.push_str(
        "这些候选除 `CACHID` 外只改了字典 DCHC=0 的属性（core 交互路不动）。「有值者里变的占比」高的名字，是 E3D 认为改了图形、\
         而字典与两票门都说不影响模型的——S6 两票门的反向核对就看这一列。\n\n",
    );
    report.push_str(&attribute_state_table(&zero_names, 30));
    report.push_str("\n## 「含字典外名字」候选上的字典外名字 × `CACHID` 四态\n\n");
    report.push_str(
        "这些名字 `raw_dchc_code` 回 `None`（UDA / 伪属性 / 字典快照没有的 3.1 新名）：core `IDCHNG` 读不到类别 → 0 → 不重画；\
         我方两票门也不放行（字典没投票）→ regen。同一列的读法同上。\n\n",
    );
    report.push_str(&attribute_state_table(&non_dictionary_names, 30));
    report.push_str(&format!(
        "\n## 只动了摆放的候选（`is_placement_only`）：戳跟着跳的形状 × 我方判定（Q5 的地）\n\n\
         `is_placement_only` = 至少一项摆放属性变了、其余只允许 `PLACEMENT_STAMP_ATTRIBUTES` 里的戳（今天 = {:?}）。\
         形状标签按常量现算：「摆放」= 一个戳都没跟着跳，「摆放 + X」= X 跟着跳了；2026-09-19 `SPAMAP` 进表之后，\
         带 `SPAMAP` 的那几行就是**新放进这一档的候选**（之前判 regen、进不了 `transform` 桶）。\
         transform = `rigid_anchor` 判刚的合格锚点；regen = 被排除或算不出（原因在下面按规则并行，refno 抹成 `#`）；\
         按候选判，不问 `model_transform_cheap_path` 开关。\n\n",
        e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES
    ));
    report.push_str(
        "| 形状 | 候选 | transform（合格锚点） | regen（被排除 / 算不出） | skip |\n|---|---:|---:|---:|---:|\n",
    );
    let mut placement_total = [0usize; 3];
    for (shape, slot) in &placement_shapes {
        for (sum, value) in placement_total.iter_mut().zip(slot) {
            *sum += value;
        }
        report.push_str(&format!(
            "| {shape} | {} | {} | {} | {} |\n",
            slot.iter().sum::<usize>(),
            slot[0],
            slot[1],
            slot[2]
        ));
    }
    report.push_str(&format!(
        "| **合计** | **{}** | **{}** | **{}** | **{}** |\n",
        placement_total.iter().sum::<usize>(),
        placement_total[0],
        placement_total[1],
        placement_total[2]
    ));
    for (title, rows, limit) in [
        ("候选按 noun", &placement_shape_nouns, 15usize),
        (
            "transform（合格锚点）按 noun",
            &placement_shape_anchor_nouns,
            15,
        ),
        ("候选按库", &placement_shape_dbs, 15),
        ("regen 的原因（按规则并行）", &placement_shape_excluded, 20),
    ] {
        report.push_str(&format!("\n### {title}（每形状前 {limit}）\n\n"));
        report.push_str("| 形状 | 键 | 候选数 |\n|---|---|---:|\n");
        for shape in placement_shapes.keys() {
            let mut hits: Vec<(&String, &usize)> = rows
                .iter()
                .filter(|((slot, _), _)| slot == shape)
                .map(|((_, key), count)| (key, count))
                .collect();
            hits.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
            if hits.is_empty() {
                report.push_str(&format!("| {shape} | （无） | 0 |\n"));
            }
            for (key, count) in hits.into_iter().take(limit) {
                report.push_str(&format!("| {shape} | `{key}` | {count} |\n"));
            }
        }
    }
    if !extra_stamp.is_empty() {
        // 旋钮没给时这一整节不出现：缺省口径下本报告与 S8 那一跑逐字节相同。
        let joined = extra_stamp.join(" / ");
        report.push_str(&format!(
            "\n## N2 / t-334：若 `{joined}` 也算戳（候选级）\n\n"
        ));
        report.push_str(&format!(
            "旋钮 `AIOS_CACHID_PROBE_EXTRA_STAMP_NAMES={joined}`（缺省空 = 本报告其余各节的口径，一字不动）。\
             判据与 Q6 共用同一份代码 `stamp_only_with`：记录真变了、没换类型 / 没改挂 / 成员表没动 / 不 `opaque`，\
             且**每一个**变了的属性都落在 `PLACEMENT_STAMP_ATTRIBUTES` ∪ 额外名单里。\
             分母是「做了 L2 差分且真变了的 Modified 候选」。\n\n"
        ));
        report.push_str("| 分栏 | 候选数 | 占真变了的候选 |\n|---|---:|---:|\n");
        let mut widened = 0usize;
        for bucket in [STAMP_TODAY, STAMP_WITH_CACHID, STAMP_WITHOUT_CACHID] {
            let count = stamp_totals.get(bucket).copied().unwrap_or_default();
            if bucket != STAMP_TODAY {
                widened += count;
            }
            report.push_str(&format!(
                "| {bucket} | {count} | {} |\n",
                percent(count, diffed)
            ));
        }
        let today = stamp_totals.get(STAMP_TODAY).copied().unwrap_or_default();
        report.push_str(&format!(
            "| **合计（放宽后的 stamp-only）** | **{}** | {} |\n",
            today + widened,
            percent(today + widened, diffed)
        ));
        report.push_str(&format!(
            "\n题 A 的余数（`CACHID` 与额外名字都跳了、却仍**不算**只戳的候选，共 {}）按挡住它的原因拆：\n\n",
            stamp_blocked.values().sum::<usize>()
        ));
        report.push_str("| 挡住它的 | 候选数 |\n|---|---:|\n");
        for (reason, count) in &stamp_blocked {
            report.push_str(&format!("| {reason} | {count} |\n"));
        }
        for (title, rows) in [("按 noun", &stamp_by_noun), ("按库", &stamp_by_db)] {
            report.push_str(&format!("\n### {title}（每栏前 20）\n\n"));
            report.push_str("| 分栏 | 键 | 候选数 |\n|---|---|---:|\n");
            for bucket in [STAMP_TODAY, STAMP_WITH_CACHID, STAMP_WITHOUT_CACHID] {
                let mut hits: Vec<(&String, &usize)> = rows
                    .iter()
                    .filter(|((slot, _), _)| *slot == bucket)
                    .map(|((_, key), count)| (key, count))
                    .collect();
                hits.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
                if hits.is_empty() {
                    report.push_str(&format!("| {bucket} | （无） | 0 |\n"));
                }
                for (key, count) in hits.into_iter().take(20) {
                    report.push_str(&format!("| {bucket} | `{key}` | {count} |\n"));
                }
            }
        }
    }
    report.push_str(&format!(
        "\n## 只有 `CACHID` 变的候选（每 noun 最多 {EXAMPLES_PER_NOUN} 例、共 {EXAMPLE_LIMIT} 例，带成因与同窗上下文）\n\n"
    ));
    if cachid_only_examples.is_empty() {
        report.push_str("（无）\n");
    } else {
        for line in &cachid_only_examples {
            report.push_str(&format!("- {line}\n"));
        }
    }
    report.push_str(&format!(
        "\n## `CACHID` 变了、除它之外只改了 DCHC=0 属性的候选（前 {EXAMPLE_LIMIT} 例）\n\n"
    ));
    if zero_with_cachid_examples.is_empty() {
        report.push_str("（无）\n");
    } else {
        for line in &zero_with_cachid_examples {
            report.push_str(&format!("- {line}\n"));
        }
    }
    report.push_str(&format!(
        "\n## `CACHID` 变了、除它之外只有字典外名字 / 成员表变化的候选（前 {EXAMPLE_LIMIT} 例）\n\n"
    ));
    if silent_change_examples.is_empty() {
        report.push_str("（无）\n");
    } else {
        for line in &silent_change_examples {
            report.push_str(&format!("- {line}\n"));
        }
    }
    println!("{report}");
    if let Some(parent) = report_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&report_path, &report) {
        Ok(()) => println!("report written to {}", report_path.display()),
        Err(error) => println!("report NOT written to {}: {error}", report_path.display()),
    }
    assert!(windows > 0, "语料里一窗都没跑到——目录或模板目录不对");
}


/// 探针读法（S4 E3D 造窗 db8000 609→610 的教训）：被属主消费的类相等且 `moved == 0` 报「属主不变量未变」，
/// 别的类照旧报「无判别力」；两种都不算有判别力（`is_powerless`）。
#[test]
fn consumed_by_owner_equal_reads_as_owner_invariants_unchanged() {
    for category in [
        "负体（属主 CSG 消费）",
        "非单元挂在消费成员的属主下",
        "剖面 / 路径数据",
        "几何集成员",
    ] {
        assert!(category_consumed_by_owner(category), "{category}");
    }
    for category in [
        "rigid（合格锚点）",
        "P23 摆放派生 noun",
        "桥架件（位姿是伪属性）",
        "规则 M 结构件之下",
        "路由容器之内",
    ] {
        assert!(!category_consumed_by_owner(category), "{category}");
    }
    let equal_without_records = ParityOutcome::Equal {
        elements: 1,
        moved: 0,
        tubes: 0,
    };
    let consumed = equal_without_records.summary(true);
    assert!(consumed.contains("属主不变量未变"), "{consumed}");
    assert!(!consumed.contains("无判别力"), "{consumed}");
    let plain = equal_without_records.summary(false);
    assert!(plain.contains("无判别力"), "{plain}");
    assert!(!plain.contains("属主不变量未变"), "{plain}");
    assert!(equal_without_records.is_powerless());
    // 子树里有记录的相等不受类别影响。
    let equal_with_records = ParityOutcome::Equal {
        elements: 3,
        moved: 2,
        tubes: 0,
    };
    assert_eq!(
        equal_with_records.summary(true),
        equal_with_records.summary(false)
    );
    assert!(!equal_with_records.is_powerless());
}


/// **S4 探针 / ADR-066 验收 1 的对拍门**（开发计划 2026-09-15 §4 S4，`#[ignore]` 手动）：沿语料每一窗找出**只动了摆放**的候选
/// （`ElementDiff::is_placement_only`；`AIOS_RIGID_PROBE_IGNORE_CACHID=1` 时把 `CACHID` 剔掉再判，见计划 §8 Q5），逐个过
/// [`rigid_anchor`]，按判决分类（合格 / 十种排除），再按生成根归组（一根里所有只动了摆放的候选一起前移——生产就是一根多锚点一次
/// 前移；被排除的锚点同根几个一起问才分得清谁带动了谁），合格锚点的根全拍（`AIOS_RIGID_PROBE_RIGID_SAMPLES`），被排除的每类抽
/// `AIOS_RIGID_PROBE_SAMPLES_PER_CATEGORY`（默认 10）个有判别力的根做**两态对拍**：A = 在 T 上整根重算；B = 在 S 上整根生成、每件记录
/// 左乘最近锚点的 `Δ = W_T·W_S⁻¹`——逐件比 `GeometryId` 集合、体积 / 三角数 / 亏格 / 包围盒 / 世界矩阵（容差 1e-6）。
///
/// 要回答的：(1) **合格锚点两态必须相等**——这是开 `model_transform_cheap_path` 的门（ADR-066 验收 1）；一个不等就是刚体前移的
/// 假设破了或漏了一条排除。(2) **被排除的锚点若照 Δ 前移会不会错**——不等（子树内或属主链上的记录长得不一样）= 这条排除有内容
/// （S2 / S3 落地前该样本必红）；相等 = 这条排除在这形状上保守，记下。根里别处也变了的样本不干净，单独记。
///
/// 语料里若没有自然的纯位姿窗，`AIOS_PROJAMS_GEOMETRY_FILE` + `AIOS_TRANSFORM_WINDOW=base:target` 指定用户在 E3D 里造的一窗。
/// 结论是语料的性质，默认不下断言；`AIOS_RIGID_PROBE_STRICT=1` 时合格锚点有一个不等就红。报告写到 `AIOS_RIGID_PROBE_REPORT`
/// （默认 `docs/evidence/2026-09-16-rigid-exclusion-parity.md`，按政策不入库）。总时长 `AIOS_RIGID_PROBE_BUDGET_SECS`（默认 1500）到了
/// 就不再开新的对拍，只数不拍。
#[test]
#[ignore = "manual live: walks the sample corpus and regenerates roots at both ends; needs the E3D template directory"]
fn probe_rigid_exclusion_windows() {
    use std::path::PathBuf;
    use std::time::Instant;

    use e3d_io::db_element::{DbFilePin, template_file_for};
    use e3d_io::engine::ReadOnlyEngine;
    use e3d_io::index::IndexCandidate;

    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;
    use crate::data_interface::reverse_reference::sources_in_dir;

    const DEFAULT_DIRS: [&str; 5] = [
        r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000",
        r"D:\AVEVA\Projects\E3D3.1\AvevaCatalogue\acp000",
        r"D:\AVEVA\Projects\E3D3.1\ZDJ\ZDJ000",
        r"D:\AVEVA\Projects\E3D3.1\YCYK-E3D\acw000",
    ];
    let env_usize = |name: &str, default: usize| -> usize {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    };
    let dirs: Vec<PathBuf> = match std::env::var("AIOS_POSREF_DIRS") {
        Ok(value) => value.split(';').map(PathBuf::from).collect(),
        Err(_) => DEFAULT_DIRS.iter().map(PathBuf::from).collect(),
    };
    let per_db = env_usize("AIOS_RIGID_PROBE_STEPS_PER_DB", 0);
    // 被排除的每类抽几个有判别力的样本；合格锚点是开门的门，默认全拍（对拍一根 0.1–1s）。
    let per_category = env_usize("AIOS_RIGID_PROBE_SAMPLES_PER_CATEGORY", 10);
    let rigid_samples = env_usize("AIOS_RIGID_PROBE_RIGID_SAMPLES", usize::MAX);
    let budget_secs = env_usize("AIOS_RIGID_PROBE_BUDGET_SECS", 1500) as f64;
    let ignore_cachid =
        std::env::var("AIOS_RIGID_PROBE_IGNORE_CACHID").is_ok_and(|value| value == "1");
    let strict = std::env::var("AIOS_RIGID_PROBE_STRICT").is_ok_and(|value| value == "1");
    let pinned: Option<(PathBuf, u32, u32)> =
        std::env::var("AIOS_TRANSFORM_WINDOW").ok().map(|window| {
            let (base, target) = window
                .split_once(':')
                .expect("AIOS_TRANSFORM_WINDOW=base:target");
            let file = PathBuf::from(
                std::env::var("AIOS_PROJAMS_GEOMETRY_FILE").unwrap_or_else(|_| {
                    r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams8000_0001".into()
                }),
            );
            (
                file,
                base.parse().expect("base"),
                target.parse().expect("target"),
            )
        });
    let report_path = PathBuf::from(std::env::var("AIOS_RIGID_PROBE_REPORT").unwrap_or_else(
        |_| {
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/docs/evidence/2026-09-16-rigid-exclusion-parity.md"
            )
            .into()
        },
    ));

    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let attlib = schema.template_dir().join("attlib.dat");
    let desi_template =
        template_file_for(schema.template_dir(), "DESI").expect("DESI template");
    let unit_types = resolve_delivery_unit_types(&[]);
    let started = Instant::now();
    let existing: Vec<PathBuf> = dirs.iter().filter(|dir| dir.is_dir()).cloned().collect();
    let resolver = Arc::new(
        e3d_model::DirectoryDbResolver::scan(&existing, schema.template_dir())
            .expect("scan the corpus directories into a dbno → file table"),
    );
    println!("{}", resolver.summary());
    println!("resolver ready in {:.1}s", started.elapsed().as_secs_f64());

    // 一库的会话链最后 K 步（新→旧链取链头 K 对，再倒回旧→新）。
    let chain_steps = |file: &Path| -> Option<Vec<(u32, u32)>> {
        let sessions: Vec<u32> = ReadOnlyEngine::open(file)
            .ok()?
            .sessions()
            .ok()?
            .iter()
            .map(|session| session.session_id)
            .collect();
        let mut picked: Vec<(u32, u32)> = sessions
            .windows(2)
            .take(if per_db == 0 { usize::MAX } else { per_db })
            .map(|pair| (pair[1], pair[0]))
            .collect();
        picked.reverse();
        Some(picked)
    };
    let mut jobs: Vec<(PathBuf, Vec<(u32, u32)>)> = Vec::new();
    match &pinned {
        Some((file, base, target)) => jobs.push((file.clone(), vec![(*base, *target)])),
        None => {
            for dir in &existing {
                let Ok(sources) = sources_in_dir(dir, &["DESI"]) else {
                    continue;
                };
                for source in sources {
                    if let Some(steps) = chain_steps(&source.file) {
                        if !steps.is_empty() {
                            jobs.push((source.file.clone(), steps));
                        }
                    }
                }
            }
        }
    }

    let mut windows = 0usize;
    let mut windows_skipped = 0usize;
    let mut placement_only = 0usize;
    let mut placement_only_after_strip = 0usize;
    let mut by_category: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut by_category_noun: BTreeMap<(&'static str, String), usize> = BTreeMap::new();
    let mut negligible_by_category: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut sampled: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut sampled_noun: BTreeMap<(&'static str, String), usize> = BTreeMap::new();
    let mut samples: Vec<RigidParitySample> = Vec::new();
    let mut budget_exhausted = false;
    /// 同一类里同一 noun 最多抽几个有判别力的样本（免得 50 个 NCYL 把名额占满）。
    const PER_NOUN: usize = 2;

    for (file, steps) in jobs {
        let name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let open = |sesno: u32| -> Option<Arc<DbSet>> {
            let set = Arc::new(
                DbSet::with_attlib_file_and_resolver(
                    &attlib,
                    Box::new(ProbeResolver(resolver.clone())),
                )
                .ok()?,
            );
            set.add_db(DbFilePin {
                file: file.clone(),
                template: desi_template.clone(),
                db_type: Some("DESI".into()),
                sesno: Some(sesno),
            })
            .ok()?;
            Some(set)
        };
        for (base_sesno, target_sesno) in steps {
            let label = format!("{name} {base_sesno}→{target_sesno}");
            let window = match collect_window(&file, base_sesno, target_sesno) {
                Ok(window) => window,
                Err(error) => {
                    windows_skipped += 1;
                    println!("skip {label}: {error}");
                    continue;
                }
            };
            let (Some(base), Some(target)) = (open(base_sesno), open(target_sesno)) else {
                windows_skipped += 1;
                println!("skip {label}: cannot pin both ends");
                continue;
            };
            windows += 1;
            // 先只找候选，找到了才扫索引枚举根。顺手记下这一窗真变了 / 新建 / 删除的全部元素——对拍时分「邻件被带动」与「窗内另改过」。
            let mut anchors: Vec<(RefNo, ElementDiff, bool)> = Vec::new();
            let mut changed_in_window: BTreeSet<(u32, u32)> = BTreeSet::new();
            for candidate in &window.diff.changes {
                let refno = match candidate {
                    IndexCandidate::Modified { refno, .. } => *refno,
                    IndexCandidate::Inserted { refno, .. }
                    | IndexCandidate::Deleted { refno, .. } => {
                        changed_in_window.insert((refno.word0, refno.word1));
                        continue;
                    }
                };
                let Ok(diff) = e3d_model::diff_element(&base, &target, refno) else {
                    continue;
                };
                if diff.is_unchanged() {
                    continue;
                }
                changed_in_window.insert((refno.word0, refno.word1));
                let refno = &refno;
                if diff.is_placement_only() {
                    placement_only += 1;
                    anchors.push((*refno, diff, false));
                } else if ignore_cachid && diff.attributes.iter().any(|name| name == "CACHID") {
                    let mut sans = diff.clone();
                    sans.attributes.retain(|name| name != "CACHID");
                    if sans.is_placement_only() {
                        placement_only_after_strip += 1;
                        anchors.push((*refno, sans, true));
                    }
                }
            }
            if anchors.is_empty() {
                continue;
            }
            let roots_t = match scan_index(&file, Some(target_sesno)).and_then(|index| {
                enumerate_generation_roots(&target, &index.roots, &unit_types)
            }) {
                Ok(roots) => roots,
                Err(error) => {
                    println!("{label}: cannot enumerate generation roots: {error}");
                    Vec::new()
                }
            };
            // 先逐个判决，再按生成根归组：一根里所有只动了摆放的候选一起前移（生产里就是一根多锚点一次前移；被排除的
            // 锚点问的是「若也把它们前移对不对」，同根几个一起问才分得清是谁带动了谁）。
            struct Judged {
                refno: RefNo,
                noun: String,
                cachid_stripped: bool,
                chain_t: Vec<RefnoEnum>,
                delta: glam::DMat4,
                rigid: Result<(), String>,
            }
            let mut judged: Vec<Judged> = Vec::new();
            for (refno, diff, cachid_stripped) in anchors {
                let chain_t = match owner_chain_in_set(&target, refno) {
                    Ok(chain) => chain,
                    Err(error) => {
                        *by_category
                            .entry("其它（世界矩阵 / 属主链算不出）")
                            .or_default() += 1;
                        println!("{label}: {refno} owner chain: {error}");
                        continue;
                    }
                };
                let (delta, rigid) = match rigid_anchor(&base, &target, refno, &chain_t) {
                    Ok(CandidateKind::Anchor { delta, rigid }) => (delta, rigid),
                    Ok(CandidateKind::Other(reason) | CandidateKind::NoModel(reason)) => {
                        (glam::DMat4::IDENTITY, Err(reason))
                    }
                    Err(error) => (glam::DMat4::IDENTITY, Err(error.to_string())),
                };
                let category = rigid_exclusion_category(&rigid);
                *by_category.entry(category).or_default() += 1;
                *by_category_noun
                    .entry((category, diff.noun.clone()))
                    .or_default() += 1;
                if category == "其它（世界矩阵 / 属主链算不出）" {
                    // Δ 都算不出，没法对拍。
                    continue;
                }
                // `Δ` 小到看不见（|t| < 1e-3 mm 的纯平移）= 存储噪声（重写 POS 的末位），对拍没有判别力，只数不拍。
                if crate::data_interface::rigid_motion::pure_translation(&delta)
                    .is_some_and(|t| t.length() < 1e-3)
                {
                    *negligible_by_category.entry(category).or_default() += 1;
                    continue;
                }
                judged.push(Judged {
                    refno,
                    noun: diff.noun.clone(),
                    cachid_stripped,
                    chain_t,
                    delta,
                    rigid,
                });
            }
            // 生成根：锚点即根 / 最近的祖先根 / 锚点之上（取它名下最多 3 个根）。
            let roots_of =
                |refno: RefNo, chain_t: &[RefnoEnum]| -> Vec<(RefNo, String, &'static str)> {
                    let anchor_enum = refno_from_e3d(refno);
                    let mut out: Vec<(RefNo, String, &'static str)> = Vec::new();
                    if let Some(root) = roots_t.iter().find(|root| root.root == anchor_enum) {
                        out.push((refno, root.noun.clone(), "锚点即根"));
                    } else if let Some(root) = chain_t
                        .iter()
                        .find_map(|ancestor| roots_t.iter().find(|root| root.root == *ancestor))
                    {
                        out.push((refno_to_e3d(root.root), root.noun.clone(), "锚点在根之下"));
                    } else {
                        for root in &roots_t {
                            if out.len() >= 3 {
                                break;
                            }
                            let root_refno = refno_to_e3d(root.root);
                            if owner_chain_in_set(&target, root_refno)
                                .map(|chain| chain.contains(&anchor_enum))
                                .unwrap_or(false)
                            {
                                out.push((root_refno, root.noun.clone(), "锚点在根之上"));
                            }
                        }
                    }
                    out
                };
            let anchor_label = |item: &Judged| -> String {
                format!(
                    "{} `{}`{}",
                    item.refno,
                    item.noun,
                    if item.cachid_stripped {
                        "（剔 CACHID）"
                    } else {
                        ""
                    }
                )
            };
            let mut groups: BTreeMap<(u32, u32), (RefNo, String, &'static str, Vec<&Judged>)> =
                BTreeMap::new();
            for item in &judged {
                let roots_here = roots_of(item.refno, &item.chain_t);
                if roots_here.is_empty() {
                    samples.push(RigidParitySample {
                        label: label.clone(),
                        anchors: anchor_label(item),
                        category: rigid_exclusion_category(&item.rigid),
                        reason: item.rigid.clone().err().unwrap_or_default(),
                        cachid_stripped: item.cachid_stripped,
                        delta_note: describe_delta(&item.delta),
                        placement: "无根",
                        root: None,
                        outcome: ParityOutcome::NoRoot,
                        elapsed_secs: 0.0,
                    });
                    continue;
                }
                for (root_refno, root_noun, placement) in roots_here {
                    groups
                        .entry((root_refno.word0, root_refno.word1))
                        .or_insert_with(|| (root_refno, root_noun, placement, Vec::new()))
                        .3
                        .push(item);
                }
            }
            for (_, (root_refno, root_noun, placement, items)) in groups {
                // 样本的类别：全是合格锚点 → rigid；否则按第一个被排除的锚点算，别的排除类别附注「混合」。
                let excluded: Vec<&&Judged> =
                    items.iter().filter(|item| item.rigid.is_err()).collect();
                let category: &'static str = match excluded.first() {
                    None => "rigid（合格锚点）",
                    Some(item) => rigid_exclusion_category(&item.rigid),
                };
                let is_rigid = excluded.is_empty();
                let mixed: Vec<&'static str> = {
                    let mut out: Vec<&'static str> = excluded
                        .iter()
                        .map(|item| rigid_exclusion_category(&item.rigid))
                        .filter(|other| *other != category)
                        .collect();
                    out.sort_unstable();
                    out.dedup();
                    out
                };
                let reason = excluded
                    .first()
                    .and_then(|item| item.rigid.clone().err())
                    .unwrap_or_default();
                let sample_noun = excluded
                    .first()
                    .map(|item| item.noun.clone())
                    .unwrap_or_default();
                // 每类抽样（有判别力的才计数；被排除的类里同一 noun 最多 PER_NOUN 个；合格锚点不限 noun）；预算用完只数不拍。
                let taken = sampled.entry(category).or_default();
                if *taken
                    >= if is_rigid {
                        rigid_samples
                    } else {
                        per_category
                    }
                {
                    continue;
                }
                let per_noun = sampled_noun.entry((category, sample_noun)).or_default();
                if !is_rigid && *per_noun >= PER_NOUN {
                    continue;
                }
                if started.elapsed().as_secs_f64() > budget_secs {
                    budget_exhausted = true;
                    continue;
                }
                let parity_anchors: Vec<ParityAnchor> = items
                    .iter()
                    .map(|item| ParityAnchor {
                        refno: item.refno,
                        chain_t: item.chain_t.clone(),
                        delta: item.delta,
                    })
                    .collect();
                let clock = Instant::now();
                let outcome = rigid_parity_of_root(
                    &base,
                    &target,
                    root_refno,
                    &parity_anchors,
                    &changed_in_window,
                );
                let elapsed_secs = clock.elapsed().as_secs_f64();
                let anchors_note = {
                    let shown: Vec<String> = items
                        .iter()
                        .take(4)
                        .map(|item| anchor_label(item))
                        .collect();
                    let mut note = if items.len() > 4 {
                        format!("{}（共 {} 个锚点）", shown.join("，"), items.len())
                    } else {
                        shown.join("，")
                    };
                    if !is_rigid && items.len() > excluded.len() {
                        note.push_str(&format!(
                            "（另 {} 个合格锚点同根）",
                            items.len() - excluded.len()
                        ));
                    }
                    if !mixed.is_empty() {
                        note.push_str(&format!("（混合排除：{}）", mixed.join(" / ")));
                    }
                    note
                };
                let delta_note = if items.len() == 1 {
                    describe_delta(&items[0].delta)
                } else {
                    format!(
                        "{} 个锚点各自 Δ；首个 {}",
                        items.len(),
                        describe_delta(&items[0].delta)
                    )
                };
                println!(
                    "{label}: [{category}] root {root_refno} {root_noun} ({placement}) 锚点 {anchors_note} → {} ({elapsed_secs:.1}s)",
                    outcome.summary(category_consumed_by_owner(category))
                );
                // 有判别力 = 真相等（子树里有生成物）或不等且能干净地归到锚点头上；无生成物 / 窗内另改 / 无根 / 生成失败都不算。
                if (outcome.is_equal() && !outcome.is_powerless())
                    || outcome.differs_at_anchor()
                {
                    *taken += 1;
                    *per_noun += 1;
                }
                samples.push(RigidParitySample {
                    label: label.clone(),
                    anchors: anchors_note,
                    category,
                    reason,
                    cachid_stripped: items.iter().any(|item| item.cachid_stripped),
                    delta_note,
                    placement,
                    root: Some((root_refno, root_noun)),
                    outcome,
                    elapsed_secs,
                });
            }
        }
    }

    // 汇总。
    let categories: Vec<&'static str> = {
        let mut out: Vec<&'static str> = by_category.keys().copied().collect();
        out.sort_by_key(|category| (*category != "rigid（合格锚点）", *category));
        out
    };
    // 合格锚点的红：不等且能归到锚点头上（窗内另改过的不算）。
    let rigid_red: Vec<&RigidParitySample> = samples
        .iter()
        .filter(|sample| {
            sample.category == "rigid（合格锚点）" && sample.outcome.differs_at_anchor()
        })
        .collect();

    let mut report = String::new();
    report.push_str("# 刚体前移两态对拍（S4 / ADR-066 验收 1）· 合格锚点与被排除锚点\n\n");
    report.push_str(&format!(
        "> 生成：`window_root_plan::tests::probe_rigid_exclusion_windows`，{}；{}；每库步数 {}；每类样本 {per_category}；\
         忽略 CACHID {}；耗时 {:.0}s{}。按政策不入库（`docs/evidence/`）。\n\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M"),
        match &pinned {
            Some((file, base, target)) => format!("钉住一窗 `{}` {base}→{target}", file.display()),
            None => format!(
                "目录 {}",
                existing.iter().map(|dir| format!("`{}`", dir.display())).collect::<Vec<_>>().join("、")
            ),
        },
        if per_db == 0 { "整条链".to_string() } else { per_db.to_string() },
        if ignore_cachid { "是" } else { "否" },
        started.elapsed().as_secs_f64(),
        if budget_exhausted { "（预算用尽，后面的样本只数不拍）" } else { "" },
    ));
    report.push_str("## 口径\n\n");
    report.push_str(
        "只动了摆放的候选（`ElementDiff::is_placement_only`：`POS` / `ORI` 之外一个字没动）逐个过 `rigid_anchor`，按判决分类；每类抽样做两态对拍：\
         **A** = 在 T 上整根重算（`generate_subtree`），**B** = 在 S 上整根生成、锚点子树里（含锚点自己）的记录左乘 `Δ = W_T·W_S⁻¹`；逐件比 \
         `GeometryId` 集合与体积 / 三角数 / 亏格 / 包围盒 / 世界矩阵（旋转分量绝对 1e-6、其余相对 1e-6）。不一致的记录按位置分三处：**子树内**\
         （Δ 前移会挪、T 却长得不一样）、**属主链**（消费锚点的属主网格变了——负体 / 开孔 / 剖面那类排除的形状）、**别处**（这一窗另有改动，样本不干净）。\
         合格锚点两态必须相等；被排除的锚点两态不等 = 排除有内容，相等 = 排除在这形状上保守。\n\n",
    );
    report.push_str("## 规模\n\n");
    report.push_str(&format!(
        "| 项 | 数 |\n|---|---:|\n| 跑过的窗 | {windows} |\n| 跳过的窗 | {windows_skipped} |\n\
         | 只动了摆放的候选 | {placement_only} |\n| 剔掉 CACHID 后只动了摆放的候选（仅 `AIOS_RIGID_PROBE_IGNORE_CACHID=1`） | {placement_only_after_strip} |\n\
         | 对拍过的样本（根） | {} |\n\n",
        samples.len()
    ));
    report.push_str("## 按判决分类：候选数、抽样与两态结果\n\n");
    report.push_str(
        "「不等·锚点」= 子树内 / 属主链 / 窗内没改过的邻件不一致、且根里没有别的改动；「不等·窗内另改」= 这一窗在根里另有改动（子树里另有非锚点候选、属主挪位、邻件自己改过……生产按 D1 规则 4 整根 regen，样本不作数）；\
         「无判别力」= 相等但锚点子树里一件生成物都没有——**负体 / 开孔 / 剖面 / 几何集这类被属主消费的锚点自己本来就没有记录、恒落在这一格，读作「属主不变量未变」**：\
         只说明属主的体积 / 三角数 / 亏格 / 包围盒看不见这一挪，分不清「属主没消费它」与「看不见」，要坐实排除得挑会改这几个量的挪法（越出体外、通孔变盲孔）；\
         「Δ≈0」= 纯平移且 |t| < 1e-3 mm（重写 POS 的末位噪声），只数不拍。\n\n\
         | 判决 | 候选 | 其中 Δ≈0（噪声，不拍） | 对拍样本（根） | 两态相等 | 无判别力 / 属主不变量未变 | 不等·锚点 | 不等·窗内另改 | 无根 | 生成失败 | 读法 |\n|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|\n",
    );
    for category in &categories {
        let rows: Vec<&RigidParitySample> = samples
            .iter()
            .filter(|sample| sample.category == *category)
            .collect();
        let powerless = rows
            .iter()
            .filter(|sample| sample.outcome.is_powerless())
            .count();
        let equal = rows
            .iter()
            .filter(|sample| sample.outcome.is_equal())
            .count()
            - powerless;
        let at_anchor = rows
            .iter()
            .filter(|sample| sample.outcome.differs_at_anchor())
            .count();
        let dirty_only = rows
            .iter()
            .filter(|sample| sample.outcome.differs_only_dirty())
            .count();
        let no_root = rows
            .iter()
            .filter(|sample| matches!(sample.outcome, ParityOutcome::NoRoot))
            .count();
        let failed = rows
            .iter()
            .filter(|sample| matches!(sample.outcome, ParityOutcome::GenerationError(_)))
            .count();
        let reading = if *category == "rigid（合格锚点）" {
            if at_anchor > 0 {
                "**红**：合格锚点两态不等"
            } else if equal > 0 {
                "✔ 有判别力的样本两态全等"
            } else if rows.is_empty() {
                "没有样本"
            } else {
                "样本无判别力 / 不干净 / 生成失败，未判"
            }
        } else if at_anchor > 0 && equal == 0 {
            "✔ 排除有内容"
        } else if at_anchor > 0 {
            "排除有内容（部分样本上保守）"
        } else if equal > 0 {
            "保守：这形状上 Δ 前移也对"
        } else if powerless > 0 && category_consumed_by_owner(category) {
            "属主不变量未变：分不清「没消费」与「看不见这一挪」，未判——换会改属主体积 / 亏格 / 包围盒的挪法再造窗"
        } else {
            "未判"
        };
        report.push_str(&format!(
            "| {category} | {} | {} | {} | {equal} | {powerless} | {at_anchor} | {dirty_only} | {no_root} | {failed} | {reading} |\n",
            by_category.get(category).copied().unwrap_or(0),
            negligible_by_category.get(category).copied().unwrap_or(0),
            rows.len()
        ));
    }
    report.push_str("\n### 各判决下的 noun（前 8）\n\n| 判决 | noun × 次数 |\n|---|---|\n");
    for category in &categories {
        let mut nouns: Vec<(&String, usize)> = by_category_noun
            .iter()
            .filter(|((c, _), _)| c == category)
            .map(|((_, noun), count)| (noun, *count))
            .collect();
        nouns.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        report.push_str(&format!(
            "| {category} | {} |\n",
            nouns
                .iter()
                .take(8)
                .map(|(noun, count)| format!("`{noun}`×{count}"))
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    report.push_str("\n## 门：合格锚点\n\n");
    if rigid_red.is_empty() {
        report.push_str(&format!(
            "合格锚点对拍了 {} 个根，两态全部相等（或无根 / 预算未及）。\n",
            samples
                .iter()
                .filter(|sample| sample.category == "rigid（合格锚点）")
                .count()
        ));
    } else {
        report.push_str("**红**：下列合格锚点两态不等——刚体前移的假设在这些形状上不成立，或漏了一条排除：\n\n");
        for sample in &rigid_red {
            report.push_str(&format!(
                "- {}: {} root {} → {}\n",
                sample.label,
                sample.anchors,
                sample
                    .root
                    .as_ref()
                    .map(|(refno, noun)| format!("{refno} {noun}"))
                    .unwrap_or_default(),
                sample.summary()
            ));
        }
    }
    report.push_str("\n## 样本明细\n\n");
    report.push_str("| 窗 | 锚点 | 判决 | 排除原因 | Δ | 根 | 锚点位置 | 两态 | 耗时 |\n|---|---|---|---|---|---|---|---|---:|\n");
    for sample in &samples {
        report.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {:.1}s |\n",
            sample.label,
            sample.anchors,
            sample.category,
            if sample.reason.is_empty() {
                "—".to_string()
            } else {
                format!("`{}`", sample.reason)
            },
            sample.delta_note,
            sample
                .root
                .as_ref()
                .map(|(refno, noun)| format!("{refno} `{noun}`"))
                .unwrap_or_else(|| "—".to_string()),
            sample.placement,
            sample.summary().replace('|', "／"),
            sample.elapsed_secs
        ));
    }
    println!("{report}");
    if let Some(parent) = report_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&report_path, &report) {
        Ok(()) => println!("report written to {}", report_path.display()),
        Err(error) => println!("report NOT written to {}: {error}", report_path.display()),
    }
    assert!(windows > 0, "语料里一窗都没跑到——目录或模板目录不对");
    if strict {
        assert!(
            rigid_red.is_empty(),
            "合格锚点两态不等：{}",
            rigid_red
                .iter()
                .map(|sample| format!("{} {}", sample.label, sample.anchors))
                .collect::<Vec<_>>()
                .join("；")
        );
    }
}
