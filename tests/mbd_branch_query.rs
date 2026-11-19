//! MBD 成员结点视图的真库口径门（计划 `2026-09-06-plant-mbd-pipe-dimension` Phase 1）。
//!
//! 直读 AvevaMarineSample 的 E3D `.dat`（ams7999 + 目录库经目录扫描惰性解析），对 rs-mbd 时期
//! 的首选 BRAN `24383/99996` 断言**旋转不变量**：成员按文件原序、站点成员两端都有方向、
//! 端口方向**朝外**（`next.arrive_axis == -prev.leave_axis` 逐对成立，已知断点除外）、
//! 弯头 `adir ≠ ldir`、Head 取真实 HPOS/HDIR；再与 plant-mbd 里那份 Surreal 路径导出的
//! `fixtures/field-24383_99996.json` 逐成员交叉核对（位置 ≤ 1 mm、方向 ≤ 0.1°）。
//!
//! 样本库与模板目录不随仓库走，缺哪个都整体跳过（与 `direct_index_contract.rs` 同款）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aios_database::data_interface::direct_store::TEMPLATE_DIR_ENV;
use aios_database::mbd::{
    BranchQueryError, EmptyVerdict, branch_query, branch_query_for_layout,
    branch_query_with_diameters, empty_view_verdict, layout_object_refno, layout_pipe,
};
use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
use e3d_io::refno::RefNo;
use e3d_model::db_discovery::DirectoryDbResolver;
use glam::DVec3;
use plant_mbd::{BranchMember, MbdPrimitive, MemberKind, SplitMember, member_kind_from_noun};

const AMS000: &str = r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000";
const AMS7999: &str = r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7999_0001";
/// 风管与管道混在一起的那座库，学科门的靶都在里面。
const AMS7997: &str = r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7997_0001";
const TEMPLATE_DIR_DEFAULT: &str = r"E:\reverse\e3d\shadow_e3d31_aps_all";
/// rs-mbd 2026-08-20 勘察选定的首选候选：31 个成序成员（BEND/ELBO/FTUB/ATTA 混排）。
const BRAN: RefNo = RefNo::new(24383, 99996);
/// 源模型里真实的断点（`100018 → 100019`，85° 拐角、缺管件、还差 50 mm），
/// 朝外不变量在这一对上不成立是数据事实，不是适配层的错。
const KNOWN_BREAK: (&str, &str) = ("24383_100018", "24383_100019");
/// ams7997 的风管支管 `/-VES-E-2-L-3807`：E3D 给它画了 300 / 280 两段 1460×1520 的矩形隐式直段，
/// 引擎从 e3d-model `f93fd66` 起也建这两段（`ledger-seg15-frameall.md` §13）。
const HVAC_BRAN: RefNo = RefNo::new(24381, 30278);
/// 同一座库里的管道支管 `/Copy-of-1RCS0204-1R80005`，学科门不该误伤它。
const PIPE_BRAN: RefNo = RefNo::new(24381, 147888);

fn fixtures() -> Option<(PathBuf, PathBuf)> {
    let db = PathBuf::from(AMS7999);
    let templates = std::env::var_os(TEMPLATE_DIR_ENV)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(TEMPLATE_DIR_DEFAULT));
    if !db.is_file() || !Path::new(AMS000).is_dir() || !templates.join("attlib.dat").is_file() {
        eprintln!("SKIP: fixtures not present ({db:?}, {templates:?})");
        return None;
    }
    Some((db, templates))
}

/// 与 e3d-model `gen_ams` 同一姿势：目录扫描 resolver 惰性解析目录库，DESI 主库显式钉入。
fn open_set(db: &Path, templates: &Path) -> Arc<DbSet> {
    let resolver = DirectoryDbResolver::scan(&[PathBuf::from(AMS000)], templates)
        .expect("scan AvevaMarineSample ams000");
    let set =
        DbSet::with_attlib_file_and_resolver(templates.join("attlib.dat"), Box::new(resolver))
            .expect("DbSet opens")
            .with_element_cache();
    set.add_db(DbFilePin {
        file: db.to_path_buf(),
        template: template_file_for(templates, "DESI").expect("DESI template"),
        db_type: Some("DESI".to_string()),
        sesno: None,
    })
    .expect("pin ams7999");
    Arc::new(set)
}

/// 同一姿势，钉的是 ams7997（风管与管道混在一起那座）。
fn open_ams7997(templates: &Path) -> Arc<DbSet> {
    let resolver = DirectoryDbResolver::scan(&[PathBuf::from(AMS000)], templates)
        .expect("scan AvevaMarineSample ams000");
    let set =
        DbSet::with_attlib_file_and_resolver(templates.join("attlib.dat"), Box::new(resolver))
            .expect("DbSet opens")
            .with_element_cache();
    set.add_db(DbFilePin {
        file: PathBuf::from(AMS7997),
        template: template_file_for(templates, "DESI").expect("DESI template"),
        db_type: Some("DESI".to_string()),
        sesno: None,
    })
    .expect("pin ams7997");
    Arc::new(set)
}

fn v(a: [f64; 3]) -> DVec3 {
    DVec3::from_array(a)
}

fn angle_deg(a: [f64; 3], b: [f64; 3]) -> f64 {
    v(a).normalize()
        .dot(v(b).normalize())
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees()
}

#[test]
fn member_node_view_of_a_real_branch_is_ordered_outward_facing_and_bendy() {
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let set = open_set(&db, &templates);

    let query = branch_query(&set, BRAN).expect("BRAN 24383/99996 yields a member node view");
    assert_eq!(query.branch_refno, "24383_99996");

    // 成员表非空且按文件原序连续编号（order 是 `container.members()` 的下标）。
    assert!(
        query.members.len() >= 20,
        "got {} members",
        query.members.len()
    );
    for (index, member) in query.members.iter().enumerate() {
        assert_eq!(
            member.order as usize, index,
            "member {} out of order",
            member.refno
        );
    }

    let mut by_noun: BTreeMap<String, usize> = BTreeMap::new();
    for member in &query.members {
        *by_noun
            .entry(member.noun.clone().unwrap_or_default())
            .or_default() += 1;
    }
    eprintln!("noun composition: {by_noun:?}");
    eprintln!("adapter issues: {}", query.issues.len());
    for issue in &query.issues {
        eprintln!(
            "  [{}] {} {}",
            issue.rule_id.as_deref().unwrap_or("-"),
            issue.object_refno.as_deref().unwrap_or("-"),
            issue.message
        );
    }

    // Head 取真实 HPOS/HDIR，不是兜底；Tail 带 TPOS/TDIR（PML 对 Tail 一律取 tpos）。
    assert!(
        query.head_pos.is_some() && query.head_dir.is_some(),
        "BRAN has HPOS/HDIR"
    );
    assert!(
        query.tail_pos.is_some() && query.tail_dir.is_some(),
        "BRAN has TPOS/TDIR"
    );
    assert!(
        !query
            .issues
            .iter()
            .any(|issue| issue.rule_id.as_deref() == Some("adapter.head_attrs_missing")),
        "Head must come from HPOS/HDIR on this branch"
    );

    // 站点成员（直管 / 弯头）两端都有单位方向；穿过件（ATTA）没有方向但留在序列里。
    let stations: Vec<&BranchMember> = query
        .members
        .iter()
        .filter(|member| member.arrive_axis.is_some() && member.leave_axis.is_some())
        .collect();
    assert!(
        stations.len() >= 10,
        "expected the straight runs and fittings to resolve, got {}",
        stations.len()
    );
    for member in &stations {
        for axis in [member.arrive_axis.unwrap(), member.leave_axis.unwrap()] {
            assert!(
                (v(axis).length() - 1.0).abs() < 1e-6,
                "{} axis not unit: {axis:?}",
                member.refno
            );
        }
    }
    let pass_through = query
        .members
        .iter()
        .filter(|member| member_kind_from_noun(member.noun.as_deref()) == MemberKind::Atta)
        .count();
    assert!(
        pass_through >= 5,
        "ATTA pass-through members must stay in the sequence, got {pass_through}"
    );

    // 端口方向朝外：相邻两个站点成员在接口处 next.arrive == -prev.leave。
    let mut violations = Vec::new();
    for pair in stations.windows(2) {
        let (prev, next) = (pair[0], pair[1]);
        let dot = v(prev.leave_axis.unwrap()).dot(v(next.arrive_axis.unwrap()));
        if dot > -0.999_9 {
            violations.push((prev.refno.clone(), next.refno.clone(), dot));
        }
    }
    eprintln!("outward-invariant violations: {violations:?}");
    for (prev, next, _) in &violations {
        assert_eq!(
            (prev.as_str(), next.as_str()),
            KNOWN_BREAK,
            "unexpected outward-convention violation between {prev} and {next}"
        );
    }

    // 弯头：到达 / 离开轴不共线（朝外口径下直通是 180°，弯头 = 180° − 偏折）。
    let bends: Vec<&BranchMember> = stations
        .iter()
        .copied()
        .filter(|member| {
            matches!(
                member_kind_from_noun(member.noun.as_deref()),
                MemberKind::Bend | MemberKind::Elbo
            )
        })
        .collect();
    assert!(!bends.is_empty(), "the sample branch has bends and elbows");
    for bend in &bends {
        let turn = 180.0 - angle_deg(bend.arrive_axis.unwrap(), bend.leave_axis.unwrap());
        eprintln!(
            "  {} {} turns {turn:.3}°",
            bend.noun.as_deref().unwrap_or("?"),
            bend.refno
        );
        assert!(turn > 0.5, "{} should turn, got {turn:.3}°", bend.refno);
    }

    // 直管：声明的离开方向与 apos→lpos 实际向量一致。
    for tube in stations
        .iter()
        .filter(|member| member_kind_from_noun(member.noun.as_deref()) == MemberKind::Tubi)
    {
        let span = v(tube.end) - v(tube.start);
        if span.length() > 1.0 {
            let deviation = angle_deg(span.to_array(), tube.leave_axis.unwrap());
            assert!(
                deviation < 0.1,
                "{} leave axis deviates {deviation:.3}° from its span",
                tube.refno
            );
        }
    }
}

/// 同一条 BRAN 的两条数据路径：rs-mbd 时期从 SurrealDB（8009 实例）导出的成员视图 vs 本仓
/// 直读 `.dat`。位置 ≤ 1 mm、方向 ≤ 0.1°（plant-mbd CONTEXT「布局容差」）。
#[test]
fn direct_read_agrees_with_the_surreal_era_field_fixture() {
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let fixture_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("vendor/shared/plant-mbd/fixtures/field-24383_99996.json");
    let Ok(text) = std::fs::read_to_string(&fixture_path) else {
        eprintln!("SKIP: plant-mbd field fixture not present at {fixture_path:?}");
        return;
    };
    #[derive(serde::Deserialize)]
    struct FixtureFile {
        cases: Vec<FixtureCase>,
    }
    #[derive(serde::Deserialize)]
    struct FixtureCase {
        members: Vec<SplitMember>,
    }
    let file: FixtureFile = serde_json::from_str(&text).expect("parse field fixture");
    let surreal: BTreeMap<&str, &SplitMember> = file.cases[0]
        .members
        .iter()
        .filter(|member| !matches!(member.kind, MemberKind::Head | MemberKind::Tail))
        .map(|member| (member.refno.as_str(), member))
        .collect();

    let set = open_set(&db, &templates);
    let query = branch_query(&set, BRAN).expect("member node view");
    let direct: BTreeMap<&str, &BranchMember> = query
        .members
        .iter()
        .map(|member| (member.refno.as_str(), member))
        .collect();

    // Surreal 路径在导出时抑制掉了几个成员（fixture 标题「24 members after suppression」）；
    // 直读路径不丢成员，所以 fixture 里的每一个都必须在这里出现，反向不要求。
    let mut compared = 0usize;
    let mut worst_pos = 0.0f64;
    let mut worst_dir = 0.0f64;
    for (refno, expected) in &surreal {
        let actual = direct.get(refno).unwrap_or_else(|| {
            panic!("member {refno} from the Surreal fixture is missing in the direct read")
        });
        assert_eq!(
            member_kind_from_noun(actual.noun.as_deref()),
            expected.kind,
            "{refno} kind differs (direct noun {:?})",
            actual.noun
        );
        if let (Some(exp), Some(act)) = (expected.pos, actual.pos) {
            let delta = (v(exp) - v(act)).length();
            worst_pos = worst_pos.max(delta);
            assert!(
                delta <= 1.0,
                "{refno} pos differs by {delta:.3} mm: fixture {exp:?} vs direct {act:?}"
            );
        }
        for (side, exp, act) in [
            ("arrive", expected.arrive_dir, actual.arrive_axis),
            ("leave", expected.leave_dir, actual.leave_axis),
        ] {
            if let (Some(exp), Some(act)) = (exp, act) {
                let delta = angle_deg(exp, act);
                worst_dir = worst_dir.max(delta);
                assert!(
                    delta <= 0.1,
                    "{refno} {side} axis differs by {delta:.4}°: fixture {exp:?} vs direct {act:?}"
                );
            }
        }
        compared += 1;
    }
    eprintln!(
        "cross-check: {compared} members compared, worst pos {worst_pos:.4} mm, worst dir {worst_dir:.5}°"
    );
    assert!(compared >= 20);

    // Head 也要对上。fixture 的 Head 是 Surreal 时期导出的 `HPOS` **原值**（BRAN 的属主系）：这条 BRAN 在 ZONE
    // `/1RX02-LCT`（POS 0 0 80）下，原值比世界系低 80——fixture 里 Head 的 Z 是 −3060，紧接着的首根 FTUB 的到达点是
    // −2980。宿主交给求解器的 Head 是世界系（PML `hpos of bran wrt/*`），与成员同系：原值加 ZONE 的 POS，也就是首根
    // FTUB 的到达点。ZONE 没有转角，HDIR 两系相同。
    let head = file.cases[0]
        .members
        .iter()
        .find(|m| m.kind == MemberKind::Head)
        .expect("fixture Head");
    let zone_offset = zone_pos(&set, BRAN);
    assert_eq!(
        zone_offset,
        [0.0, 0.0, 80.0],
        "ZONE /1RX02-LCT sits 80 mm up"
    );
    let hpos = query.head_pos.expect("direct HPOS");
    assert!(
        (v(head.arrive_pos.unwrap()) + v(zone_offset) - v(hpos)).length() <= 1.0,
        "HPOS differs: fixture (owner frame) {:?} + ZONE POS {zone_offset:?} vs direct {hpos:?}",
        head.arrive_pos
    );
    let first_tube = surreal
        .get("24383_99997")
        .expect("the fixture starts with FTUB 24383_99997");
    assert!(
        (v(first_tube.arrive_pos.unwrap()) - v(hpos)).length() <= 1.0,
        "Head sits on the first tube's arrive point: {:?} vs {hpos:?}",
        first_tube.arrive_pos
    );
    assert!(
        angle_deg(head.leave_dir.unwrap(), query.head_dir.unwrap()) <= 0.1,
        "HDIR differs"
    );
}

/// 端到端：真实 BRAN 经 `layout_pipe` 出多段线性尺寸（不再是 Head/Tail 退化条）。
#[test]
fn real_branch_lays_out_into_multiple_isolines() {
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let set = open_set(&db, &templates);
    let data = layout_pipe(&set, BRAN, "24383_99996").expect("layout");
    assert_eq!(data.branch_refno, "24383_99996");
    assert_eq!(data.input_refno, "24383_99996");

    let version = data
        .meta
        .source_version
        .as_ref()
        .expect("host stamps meta.source_version");
    assert_eq!(version.dbnum, BRAN.dbno());
    let mut dbnums: Vec<u32> = version
        .databases
        .iter()
        .map(|database| database.dbnum)
        .collect();
    let total = dbnums.len();
    dbnums.dedup();
    assert_eq!(
        dbnums.len(),
        total,
        "databases are unique per dbnum: {dbnums:?}"
    );

    let dims: Vec<(&str, &str)> = data
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            MbdPrimitive::LinearDim { text, sub_kind, .. } => {
                Some((text.as_str(), sub_kind.as_deref().unwrap_or("")))
            }
            _ => None,
        })
        .collect();
    eprintln!("notes: {:?}", data.meta.notes);
    eprintln!("dimensions: {dims:?}");
    eprintln!("issues: {}", data.issues.len());
    for issue in &data.issues {
        eprintln!(
            "  [{:?}/{}] {}",
            issue.category,
            issue.rule_id.as_deref().unwrap_or("-"),
            issue.message
        );
    }
    assert!(
        dims.len() >= 2,
        "expected several member dimensions, got {dims:?}"
    );
    let isolines: usize = data.meta.notes[0]
        .split_whitespace()
        .find_map(|token| token.strip_prefix("isolines=").and_then(|n| n.parse().ok()))
        .expect("isoline count in notes");
    assert!(
        isolines >= 2,
        "a bendy branch must split into several isolines, got {isolines}"
    );
    assert!(
        data.meta.source_to_design.is_some()
            && data.meta.layout_mode.as_deref() == Some(plant_mbd::LAYOUT_MODE_ISODIM_MAIN),
        "meta carries the mm→m matrix and the honest layout mode"
    );
    // isoDim 模型：行位与字高从真外径派生，宿主必须给外径（不能落到求解器的默认 100 mm）。
    assert!(
        data.issues
            .iter()
            .all(|issue| issue.rule_id.as_deref() != Some("isodim.outside_diameter_unknown")),
        "every isoline must know its outside diameter from the catalogue"
    );
    assert!(
        data.meta.cheight_mm.is_some_and(|c| c > 0.0),
        "{:?}",
        data.meta
    );
}

/// Phase 4 宿主补的数据：站点成员带 P1 / P2 / P3 与到达 / 离开口编号；外径来自目录（不再是通径）。
#[test]
fn real_branch_members_carry_ppoints_and_catalogue_od() {
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let set = open_set(&db, &templates);
    let enriched = branch_query_with_diameters(&set, BRAN).expect("branch query");
    let query = &enriched.result;
    assert_eq!(enriched.source_version.dbnum, BRAN.dbno());
    assert_eq!(
        Some(enriched.source_version.sesno),
        set.pinned_sesno(BRAN.dbno())
    );
    assert!(
        enriched
            .source_version
            .databases
            .iter()
            .any(|database| database.dbnum == BRAN.dbno()
                && database.sesno == enriched.source_version.sesno
                && database.db_type == "DESI")
    );
    for database in &enriched.source_version.databases {
        assert_eq!(Some(database.sesno), set.pinned_sesno(database.dbnum));
    }
    assert_eq!(enriched.diameters.len(), query.members.len());
    let mut catalogue_count = 0;
    let mut estimate_count = 0;
    for member in &query.members {
        let evidence = &enriched.diameters[&member.refno];
        match evidence.source {
            "catalogue" => {
                catalogue_count += 1;
                assert_eq!(member.outside_diameter, evidence.catalogue_od_mm);
            }
            "bore-estimate" => {
                estimate_count += 1;
                let bore = evidence
                    .arrive_bore_mm
                    .expect("estimate must retain its input");
                assert_eq!(member.outside_diameter, Some((bore * 1.1).min(bore + 10.0)));
                assert!(evidence.catalogue_od_mm.is_none());
            }
            "missing" => assert!(member.outside_diameter.is_none()),
            other => panic!("unsupported source {other}"),
        }
    }
    assert!(catalogue_count > 0);
    eprintln!(
        "real member diameter sources: {catalogue_count} catalogue, {estimate_count} bore estimates"
    );
    let stations: Vec<&BranchMember> = query
        .members
        .iter()
        .filter(|m| m.arrive_axis.is_some() && !m.refno.contains('~'))
        .collect();
    assert!(!stations.is_empty());
    for member in &stations {
        assert!(
            member.ppoints.iter().any(|p| p.number == 1)
                && member.ppoints.iter().any(|p| p.number == 2),
            "{} ({:?}) must resolve P1 and P2, got {:?}",
            member.refno,
            member.noun,
            member.ppoints
        );
        assert_eq!(
            member.arrive_ppoint.is_some(),
            true,
            "{} arrive ppoint",
            member.refno
        );
        assert_eq!(
            member.leave_ppoint.is_some(),
            true,
            "{} leave ppoint",
            member.refno
        );
        let od = member.outside_diameter.expect("outside diameter");
        assert!(od > 0.0 && od.is_finite(), "{} od {od}", member.refno);
    }
    // 弯头没有手柄：P3 不该被当成手柄（P2 不在 P1 轴线上）。手柄判定在求解器里，这里只看数据齐。
    let elbows = stations
        .iter()
        .filter(|m| matches!(m.noun.as_deref(), Some("ELBO" | "BEND")))
        .count();
    assert!(
        elbows >= 5,
        "sample branch has 7 bends/elbows, got {elbows}"
    );
    // 外径来自目录 PARA[2]，而不是通径回落：FTUB 通径 ≠ 外径。
    let tubes: Vec<f64> = query
        .members
        .iter()
        .filter(|m| m.noun.as_deref() == Some("FTUB"))
        .filter_map(|m| m.outside_diameter)
        .collect();
    assert!(!tubes.is_empty());
    eprintln!("FTUB outside diameters: {tubes:?}");
}

/// Phase 5 ④ 宿主补的数据：BRAN 名、ATTA 的 STEXT、构件 NAME 原文；端到端出位号标签（plant-mbd ADR-0009）。
#[test]
fn real_branch_carries_tag_texts_and_lays_out_labels() {
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let set = open_set(&db, &templates);
    let query = branch_query(&set, BRAN).expect("branch query");
    assert_eq!(
        query.name.as_deref(),
        Some("/LV-GR-1RX215-B"),
        "BRAN NAME 原文（带 /）"
    );
    assert!(query.label_bore_text.is_none(), "样本库没有 :ZD_GDWJ");
    // 支撑 ATTA 成对出现：`…/DATUM` 带 STEXT（支架位号），`…/SREF` 没有。
    let stexts: Vec<(&str, &str)> = query
        .members
        .iter()
        .filter_map(|m| Some((m.name.as_deref()?, m.stext.as_deref()?)))
        .collect();
    assert!(
        stexts
            .iter()
            .any(|(name, stext)| name.ends_with("/DATUM") && stext.starts_with("1RX02-LSUP-")),
        "DATUM ATTAs carry the support tag, got {stexts:?}"
    );
    assert!(
        query
            .members
            .iter()
            .filter(|m| m.refno.contains('~'))
            .all(|m| m.name.is_none()),
        "implied tubes never carry a stored name"
    );

    let data = layout_pipe(&set, BRAN, "24383_99996").expect("layout");
    let labels: Vec<&str> = data
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            MbdPrimitive::Label { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    let leaders = data
        .primitives
        .iter()
        .filter(|primitive| matches!(primitive, MbdPrimitive::LeaderLine { .. }))
        .count();
    eprintln!("labels: {labels:?}");
    assert_eq!(labels.len(), leaders, "每条标签一条引线");
    assert!(
        labels.contains(&"LV"),
        "管道名称取 NAME 第一段（无 :ZD_GDWJ 不拼口径）"
    );
    assert!(
        labels
            .iter()
            .any(|text| text.starts_with("1RX02-LSUP-E099")),
        "支撑位号进图"
    );
    assert!(
        labels
            .iter()
            .any(|text| text.starts_with("90°\n弯曲半径:350\nPE ")),
        "90° BEND 带弯曲半径与标高: {labels:?}"
    );
    assert!(
        labels
            .iter()
            .filter(|text| text.starts_with("X ") && text.contains("\nPE "))
            .count()
            == 2,
        "Head 与 Tail 各一条坐标标签"
    );
}

/// 成员视图为空的两种情形不是一回事：库里就没有成员的是空支管（没有东西可标，出图入口照常给空视图）；库里有成员、
/// 一个都没进视图的是根错误（视图不可信）。没有成员但头尾之间画得出一根隐式管身的，视图不空。
#[test]
fn an_empty_view_is_an_empty_branch_only_when_the_database_has_no_members() {
    assert_eq!(empty_view_verdict(0, 0), EmptyVerdict::EmptyBranch);
    assert_eq!(empty_view_verdict(3, 0), EmptyVerdict::AllSkipped);
    assert_eq!(empty_view_verdict(0, 1), EmptyVerdict::NotEmpty);
    assert_eq!(empty_view_verdict(3, 5), EmptyVerdict::NotEmpty);
}

/// AMS 里测试留下的空支管 `/test-inc`（库里没有成员，HPOS = TPOS = 0 0 0）。2026-11-11 之前它在端点上是 422
/// 「every branch member was skipped for missing geometry」——没有成员被跳过，是根本没有成员。
const EMPTY_BRAN: RefNo = RefNo::new(24383, 101220);

/// 钉着 ams7999 的库；[`EMPTY_BRAN`] 不在了、或有了成员，就跳过（`None`）。
fn empty_branch_set() -> Option<Arc<DbSet>> {
    let (db, templates) = fixtures()?;
    let set = open_set(&db, &templates);
    let element = set.element(EMPTY_BRAN);
    let members = match element.exists() {
        Ok(true) => element.members().map(|members| members.count()).ok(),
        _ => None,
    };
    if members != Some(0) {
        eprintln!(
            "SKIP: {EMPTY_BRAN} is no longer an empty BRAN in this database ({members:?} members)"
        );
        return None;
    }
    Some(set)
}

/// 空支管的数据包：零图元，求解器的 `data.empty_branch`，宿主照填读取版本。
fn assert_empty_branch_package(data: &plant_mbd::MbdV2PipeData) {
    assert_eq!(data.branch_refno, "24383_101220");
    assert!(data.primitives.is_empty());
    assert!(
        data.issues
            .iter()
            .any(|issue| issue.id == "data.empty_branch"),
        "{:?}",
        data.issues
    );
    assert!(
        data.meta.source_version.is_some(),
        "host stamps the source version"
    );
}

/// 只要成员序的入口（中心线）：空支管仍是根错误，话说的是「没有成员」，不是「成员都被跳过」。
#[test]
fn an_empty_branch_is_a_root_error_that_says_it_has_no_members() {
    let Some(set) = empty_branch_set() else {
        return;
    };
    let error = branch_query(&set, EMPTY_BRAN).expect_err("member-order callers get a root error");
    let BranchQueryError::RootError { issues, .. } = &error else {
        panic!("got {error:?}");
    };
    let rules: Vec<&str> = issues
        .iter()
        .filter_map(|issue| issue.rule_id.as_deref())
        .collect();
    assert!(
        rules.contains(&"adapter.branch_has_no_members"),
        "{rules:?}"
    );
    assert!(
        !rules.contains(&"adapter.no_members_with_geometry"),
        "{rules:?}"
    );
}

/// 出图入口：空支管照常给一份没有成员的视图。
#[test]
fn an_empty_branch_gives_the_layout_entry_an_empty_view() {
    let Some(set) = empty_branch_set() else {
        return;
    };
    let view = branch_query_for_layout(&set, EMPTY_BRAN)
        .expect("the layout entry gets an empty view")
        .result;
    assert_eq!(view.branch_refno, "24383_101220");
    assert!(view.members.is_empty());
}

/// `/pipe` 别名：空支管是一份空包（端点 200），不是 422。
#[test]
fn the_pipe_alias_answers_an_empty_package_for_an_empty_branch() {
    let Some(set) = empty_branch_set() else {
        return;
    };
    let data =
        layout_pipe(&set, EMPTY_BRAN, "24383_101220").expect("an empty package, not an error");
    assert_empty_branch_package(&data);
}

/// 统一端点：同上。
#[test]
fn the_object_entry_answers_an_empty_package_for_an_empty_branch() {
    let Some(set) = empty_branch_set() else {
        return;
    };
    let data = layout_object_refno(&set, EMPTY_BRAN, "24383_101220")
        .expect("an empty package, not an error");
    assert_empty_branch_package(&data);
    assert_eq!(
        data.annotation_type,
        Some(plant_mbd::AnnotationType::Em4Pipe)
    );
}

/// 学科门：风管支管不进 MBD。
///
/// 2026-09-02 到 2026-09-18 之间是派生门自己把风管关在外面的，这里只问 `derives_implied_tubes`
/// 就够。e3d-model `f93fd66` 让属主 HVAC 的 BRAN 也派生隐式直段之后那道门开了，而 MBD 量的是
/// 管道等轴测：风管断面是矩形 / 圆两制，外径会回落成 `PBOR = 宽 + 高`，答出来的标注没有意义。
#[test]
fn a_duct_branch_is_refused_although_it_now_derives_implied_straights() {
    let Some((_db, templates)) = fixtures() else {
        return;
    };
    if !Path::new(AMS7997).is_file() {
        eprintln!("SKIP: {AMS7997} not present");
        return;
    }
    let set = open_ams7997(&templates);

    let error = branch_query(&set, HVAC_BRAN).expect_err("HVAC-owned BRAN must be refused");
    assert!(
        matches!(&error, BranchQueryError::NotPipeRoute { noun, .. } if noun.trim() == "BRAN"),
        "got {error:?}"
    );

    // 挡的是学科，不是派生门——同一座库里的管道支管照答。
    let query = branch_query(&set, PIPE_BRAN).expect("pipe branch in the same db still answers");
    assert!(
        !query.members.is_empty(),
        "pipe branch {PIPE_BRAN} came back empty"
    );
}

/// WELD 的 `dtxr` 沿目录链读（`SPRE → SPCO.DETA → SDTE.RTEX`，PML `dtxr of $!mem`），不按属性名读。
///
/// `DTXR` 是 E3D 查询时现算的伪属性，WELD 的模板里没有：按属性读是 `UnknownAttribute`，「可选属性」的读法把它读成
/// 没有、不报错。2026-11-11 之前就是这么读的——AMS 全部 2425 条管道 BRAN 的 1234 条 WELD 的 `dtxr` 全空，413 条车间焊
/// 成了现场焊（仪表管上的焊口号写成 `M#`，该是 `A#`），全库唯一的调整焊认不出来。
///
/// `/Copy-of-1RCV0215-33.4-NMC-R80-R422]R522-OLD`（24383/76302，EM4）：打头的 WELD 24383/76303 的 SPCO
/// `/NMC/CPW00201:TW,25` 的 DETA 是 `/00WC000-D`（`FIELD AND ADJUST WELD`，全库唯一的调整焊）；其余六条 WELD 的 SPCO
/// `/NMC/CPW00105:SW,25` 指到 `/00WD000-D`（`SHOP WELD`）。
#[test]
fn weld_detail_text_comes_from_the_catalogue_detail_not_from_a_design_attribute() {
    const ADJUST_BRAN: RefNo = RefNo::new(24383, 76302);
    const ADJUST_WELD: &str = "24383_76303";
    const SHOP_WELD: &str = "24383_76307";
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let set = open_set(&db, &templates);

    // 前提：这条属性在 WELD 的模板里就是没有。哪天 e3d-io 的模板里有了它，这个测试该重看。
    let direct = set.element(RefNo::new(24383, 76303)).get_string("DTXR");
    assert!(
        matches!(
            direct,
            Err(e3d_io::db_element::DbElementError::UnknownAttribute { .. })
        ),
        "DTXR is expected to be a pseudo attribute absent from the WELD template, got {direct:?}"
    );

    let query =
        branch_query(&set, ADJUST_BRAN).expect("BRAN 24383/76302 yields a member node view");
    let welds: Vec<(&str, Option<&str>)> = query
        .members
        .iter()
        .filter(|member| member.noun.as_deref() == Some("WELD"))
        .map(|member| (member.refno.as_str(), member.dtxr.as_deref()))
        .collect();
    eprintln!("welds: {welds:?}");
    assert_eq!(
        welds.len(),
        7,
        "the branch has seven WELD members: {welds:?}"
    );
    assert_eq!(
        welds
            .iter()
            .find(|(refno, _)| *refno == ADJUST_WELD)
            .and_then(|(_, dtxr)| *dtxr),
        Some("FIELD AND ADJUST WELD")
    );
    for (refno, dtxr) in welds.iter().filter(|(refno, _)| *refno != ADJUST_WELD) {
        assert_eq!(*dtxr, Some("SHOP WELD"), "{refno}");
    }
    // 只有 WELD 给：PML 的车间焊 / 调整焊 / 管段切分都只对 WELD 读 `dtxr`。
    assert!(
        query
            .members
            .iter()
            .filter(|member| member.noun.as_deref() != Some("WELD"))
            .all(|member| member.dtxr.is_none()),
        "only WELD members carry dtxr"
    );
    assert!(
        !query
            .issues
            .iter()
            .any(|issue| issue.rule_id.as_deref() == Some("adapter.member_field_unreadable")),
        "no field of this branch is unreadable: {:?}",
        query.issues
    );

    // 端到端：焊点标记按 `dtxr` 分车间焊 / 现场焊，调整焊出符号（类别「调整焊」）与主尺寸上的「+N」（「调整焊附加长度」）。
    let data = layout_pipe(&set, ADJUST_BRAN, "24383_76302").expect("layout");
    let weld_type = |refno: &str| {
        data.primitives
            .iter()
            .find_map(|primitive| match primitive {
                MbdPrimitive::WeldMark {
                    object_refno,
                    weld_type,
                    ..
                } if object_refno.as_deref() == Some(refno) => weld_type.clone(),
                _ => None,
            })
    };
    assert_eq!(weld_type(SHOP_WELD).as_deref(), Some("shop"));
    assert_eq!(weld_type(ADJUST_WELD).as_deref(), Some("field"));
    let symbol_lines = data
        .primitives
        .iter()
        .filter(|primitive| {
            matches!(
                primitive,
                MbdPrimitive::AidLine { function, object_refno, .. }
                    if function.as_deref() == Some("调整焊")
                        && object_refno.as_deref() == Some(ADJUST_WELD)
            )
        })
        .count();
    assert_eq!(symbol_lines, 4, "the adjust weld symbol is four aid lines");
    let plus_texts: Vec<&str> = data
        .primitives
        .iter()
        .filter_map(|primitive| match primitive {
            MbdPrimitive::AidText { function, text, .. }
                if function.as_deref() == Some("调整焊附加长度") =>
            {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect();
    // AMS 的字典里没有 `:PIPE-ADLONGTH`：附加长度是 PML 的缺省 50（`isoadjustweld.pmlobj:190`）。
    assert_eq!(
        plus_texts,
        [" +50"],
        "one adjust-length text on the main dimension"
    );
}

/// BRAN 所在 ZONE 的 `POS`（BRAN → PIPE → ZONE，属主系原值）。
fn zone_pos(set: &Arc<DbSet>, bran: RefNo) -> [f64; 3] {
    let pipe = set
        .element(bran)
        .owner()
        .expect("read the BRAN owner")
        .expect("a BRAN has an owner");
    let zone = pipe
        .owner()
        .expect("read the PIPE owner")
        .expect("a PIPE has an owner");
    assert_eq!(zone.element_type().expect("ZONE noun").trim(), "ZONE");
    zone.get_position("POS")
        .expect("read ZONE POS")
        .expect("a ZONE has POS")
}

/// 交给求解器的 Head / Tail 是世界系（PML `hpos / hdir / tpos / tdir of bran wrt/*`），与成员同一个系。
///
/// `HPOS / HDIR / TPOS / TDIR` 存在 BRAN 的属主系里。属主链是单位阵时两个系相同；AMS 有 4 个 ZONE 带 `POS` / `ORI`
/// （名下 340 条管道 BRAN），2026-11-12 之前宿主把原值交了出去，这些 BRAN 的 Head / Tail 就落在别处：
///
/// - 24383/76302 在 ZONE `/1RCV-漳州改进方案-OLD-备用`（POS −300 −300 0）下：世界系的 Head 正落在打头的 WELD
///   24383/76303 上（全库唯一的调整焊就焊在管口），原值偏出 424 mm；
/// - ams7997 的 24381/147888 在 ZONE `/Copy-of-2#主泵辅助管线`（绕 Z 转 120°）下：原值离真正的管口二十多米。
#[test]
fn head_and_tail_are_given_in_world_coordinates_not_in_the_owner_frame() {
    const SHIFTED_BRAN: RefNo = RefNo::new(24383, 76302);
    let Some((db, templates)) = fixtures() else {
        return;
    };
    let set = open_set(&db, &templates);
    let offset = zone_pos(&set, SHIFTED_BRAN);
    assert_eq!(
        offset,
        [-300.0, -300.0, 0.0],
        "the premise: this BRAN's ZONE is displaced"
    );
    let bran = set.element(SHIFTED_BRAN);
    let raw = |attribute: &str| {
        v(bran
            .get_position(attribute)
            .expect("read the raw attribute")
            .expect("the BRAN stores it"))
    };
    let query = branch_query(&set, SHIFTED_BRAN).expect("member node view");
    let head = v(query.head_pos.expect("head_pos"));
    let tail = v(query.tail_pos.expect("tail_pos"));
    assert!(
        (head - (raw("HPOS") + v(offset))).length() < 1e-6,
        "head_pos {head:?} is HPOS {:?} folded into world",
        raw("HPOS")
    );
    assert!(
        (tail - (raw("TPOS") + v(offset))).length() < 1e-6,
        "tail_pos {tail:?} is TPOS {:?} folded into world",
        raw("TPOS")
    );
    // 与成员同系：打头的 WELD 就在管口上。
    let first = &query.members[0];
    assert_eq!(first.refno, "24383_76303");
    assert!(
        (v(first.pos.expect("the WELD has an origin")) - head).length() < 0.01,
        "the first WELD sits on the head: {:?} vs {head:?}",
        first.pos
    );

    // 带转角的 ZONE：方向也要转。Head 起的那根隐式管身是宿主按世界系合成的，起点就是世界系的 Head，走向与 HDIR 同向。
    if !Path::new(AMS7997).is_file() {
        eprintln!("SKIP the rotated ZONE: {AMS7997} not present");
        return;
    }
    let set = open_ams7997(&templates);
    let query = branch_query(&set, PIPE_BRAN).expect("member node view");
    let head = v(query.head_pos.expect("head_pos"));
    let head_dir = v(query.head_dir.expect("head_dir"));
    let raw_head = v(set
        .element(PIPE_BRAN)
        .get_position("HPOS")
        .expect("read HPOS")
        .expect("the BRAN stores HPOS"));
    assert!(
        (raw_head - head).length() > 1_000.0,
        "the premise: under the rotated ZONE the raw HPOS {raw_head:?} is far from the world head {head:?}"
    );
    let head_tube = query
        .members
        .iter()
        .find(|member| member.refno.starts_with("Head~"))
        .expect("this branch starts with an implied tube from Head");
    assert!(
        (v(head_tube.start) - head).length() < 1e-6,
        "head_pos {head:?} is where the Head tube starts {:?}",
        head_tube.start
    );
    let along = (v(head_tube.end) - v(head_tube.start)).normalize();
    assert!(
        head_dir.dot(along) > 0.999_9,
        "head_dir {head_dir:?} runs along the Head tube {along:?}"
    );
}

/// 焊口号 UDA `:ZD_WLDN` 给三种成员读：WELD、ATTA（护板 / 支腿 / 挡块的焊点，一串号）、KD 管件 PCOM（`;` 分开的几个号）
/// ——PML `isobran.getwelds` L4597-4717，求解器三种都从 `weld_number` 领号。AMS 的字典里没有这个 UDA（全库 WELD 1234、
/// ATTA 6701、PCOM 5，读出来都是「模板里没有」），真库守不住「读没读」，这里只守住读哪几种。
#[test]
fn weld_numbers_are_read_for_welds_attas_and_kd_components() {
    use aios_database::mbd::branch_query::carries_weld_number;
    for noun in ["WELD", "ATTA", "PCOM"] {
        assert!(carries_weld_number(noun), "{noun} carries a weld number");
    }
    for noun in [
        "TUBI", "FTUB", "ELBO", "BEND", "TEE", "OLET", "VALV", "BRAN",
    ] {
        assert!(!carries_weld_number(noun), "{noun} has no weld number");
    }
}
