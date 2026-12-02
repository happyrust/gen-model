//! CT-S7 类型变化（`TypeChanged`）离线端到端契约测试（不依赖 E3D 或外部工程目录）。
//!
//! 借助仓内自带的离线基线夹具（`tests/fixtures/issues/issue-019-cross-session-parent-child-delete/db8000-sesno24-26.zip`
//! 的 `sesno-024-baseline/ams8000_0001`，含 `ZONE 24384/24775 -> EQUI 24384/24778 -> BOX 24384/24779`）与离线模板
//! （`tests/fixtures/e3d-templates/{attlib.dat, desvir.dat}`），在临时副本上经 `e3d_io::write::write_element_session`
//! 真实追加保留原 `RefNo`、切换 `noun` 的新会话（`sesno 24 -> 25`），验证整条链路：
//! - `e3d_model::increment::collect_window` / `plan_update_with` / `affected_closure_filtering_ledger` / `execute_plan`
//! - `aios_database::data_interface::window_root_plan::{WindowRootSources::collect, plan_window_roots}`
//! - `aios_database::data_interface::model_impact::noun_is_no_geometry_model_entry`
//!
//! 覆盖的核心契约：
//! 1. `TypeChanged` 时即使属性差恒空，仍不被元数据门放行、两端上卷并强制保留在闭包种子中；
//! 2. 模型单元变为另一种出几何模型单元（`BOX -> CYLI`）：生成根进 `RegenRoot`，执行层产出新几何 `upserts`；
//! 3. 模型单元变为不出几何的非模型单元（`BOX -> TEXT`）：靠回溯 base 端上卷入计划，闭包种子不被无几何门剔除，
//!    执行层对新 noun 不成单元的 refno 产出 `removals`（清理旧几何，绝不静默跳过）；
//! 4. 交付单元根变为非根非几何类型（`EQUI -> TEXT`）：旧根不再为根时规划层产生 `DeleteCleanup`（noun 取 S 端）；
//! 5. 交付单元根变为另一种交付单元根（`EQUI -> STRU`）：新 noun 仍为根时规划层产生 `RegenRoot`（noun 取 T 端）。

use std::fs::{self, File};
use std::io::copy;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aios_core::RefnoEnum;
use aios_core::pdms_types::RefU64;
use aios_database::data_interface::generation_root::resolve_delivery_unit_types;
use aios_database::data_interface::model_impact::noun_is_no_geometry_model_entry;
use aios_database::data_interface::model_update_plan::ModelWorkAction;
use aios_database::data_interface::window_root_plan::{
    WindowRootSources, plan_window_roots,
};
use e3d_attlib::db1_hash;
use e3d_io::db_element::{DbFilePin, DbSet};
use e3d_io::record::descriptor::DescriptorValue;
use e3d_io::record::template::TemplateProvider;
use e3d_io::record::text::TextFormat;
use e3d_io::refno::RefNo;
use e3d_io::write::{
    ElementWrite, RecordDraft, SessionRequest, set_attribute, write_element_session,
};
use e3d_model::increment::{
    PlanLimits, collect_window, execute_plan, plan_update, plan_update_with,
};
use e3d_model::{ChangeKind, ChangeLedger, ElementDiff, GeometryId, category, diff_element};
use tempfile::TempDir;
use zip::ZipArchive;

const BASE_SESNO: u32 = 24;
const ZONE_REF: RefNo = RefNo::new(24384, 24775);
const EQUI_REF: RefNo = RefNo::new(24384, 24778);
const BOX_REF: RefNo = RefNo::new(24384, 24779);

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn templates_dir() -> PathBuf {
    repo_root().join("tests/fixtures/e3d-templates")
}

/// 从仓内离线 zip 提取 `sesno-024-baseline/ams8000_0001` 到临时目录，返回 `(TempDir, db_path)`。
fn extract_baseline_db8000() -> (TempDir, PathBuf) {
    let archive_path = repo_root().join(
        "tests/fixtures/issues/issue-019-cross-session-parent-child-delete/db8000-sesno24-26.zip",
    );
    let file = File::open(&archive_path)
        .unwrap_or_else(|e| panic!("open {}: {e}", archive_path.display()));
    let mut zip = ZipArchive::new(file).expect("open db8000 baseline zip");
    let mut entry = zip
        .by_name("sesno-024-baseline/ams8000_0001")
        .expect("baseline snapshot in zip");
    let temp = TempDir::new().expect("create tempdir");
    let db_path = temp.path().join("ams8000_0001");
    let mut out = File::create(&db_path).expect("create temp db file");
    copy(&mut entry, &mut out).expect("extract baseline db");
    drop(out);
    assert!(fs::metadata(&db_path).expect("metadata").len() > 0);
    (temp, db_path)
}

fn open_dbset_at(db_path: &Path, sesno: u32) -> Arc<DbSet> {
    let tpl = templates_dir();
    let set = Arc::new(
        DbSet::with_attlib_file(&tpl.join("attlib.dat")).expect("load offline attlib.dat"),
    );
    set.add_db(DbFilePin {
        file: db_path.to_path_buf(),
        template: tpl.join("desvir.dat"),
        db_type: Some("DESI".into()),
        sesno: Some(sesno),
    })
    .expect("pin db at sesno");
    set
}

fn open_templates() -> TemplateProvider {
    TemplateProvider::open(templates_dir().join("desvir.dat"), None).expect("open desvir.dat")
}

fn append_type_changed_session(
    db_path: &Path,
    elements: &[ElementWrite],
    comment: &str,
) -> u32 {
    let request = SessionRequest {
        user: "CTS7TEST",
        comment,
        clock: None,
    };
    let report = write_element_session(db_path, &request, elements, &[])
        .expect("append synthetic type-changed session");
    report.written.sesno
}

fn refno_enum(refno: RefNo) -> RefnoEnum {
    RefU64::from_two_nums(refno.word0, refno.word1).into()
}

/// 场景 1：模型单元变类型为另一种出几何模型单元（`BOX -> CYLI`，保留同一 `RefNo`）。
///
/// 验证：
/// - `diff_element` 检出 `type_changed = Some(("BOX", "CYLI"))` 且 `attributes` 恒空；
/// - `WindowRootSources::collect` 的账本含 `TypeChanged`、元数据门绝不放行、闭包种子强保留；
/// - `plan_window_roots` 将属主 `EQUI` 归入 `regen` 并产出 `ModelWorkAction::RegenRoot`，未变根走 `advance`；
/// - `execute_plan` 对新 noun `CYLI` 产出 `upserts`（无 `removals`、零 `regen_failed`）。
#[test]
fn ct_s7_unit_to_unit_type_change_seeds_closure_regens_root_and_upserts_new_geometry() {
    let (_tmp, db_path) = extract_baseline_db8000();
    let mut templates = open_templates();
    let cyli_tpl = templates
        .template_for(db1_hash("CYLI"))
        .expect("load CYLI template")
        .expect("CYLI template exists")
        .clone();

    let mut cyli_draft =
        RecordDraft::from_template(BOX_REF, EQUI_REF, &cyli_tpl).expect("build CYLI draft");
    let text_fmt = TextFormat::from_header(None);
    set_attribute(
        &mut cyli_draft,
        &cyli_tpl,
        db1_hash("HEIG"),
        &DescriptorValue::Real(250.0),
        text_fmt,
    )
    .expect("set CYLI HEIG");
    set_attribute(
        &mut cyli_draft,
        &cyli_tpl,
        db1_hash("DIAM"),
        &DescriptorValue::Real(120.0),
        text_fmt,
    )
    .expect("set CYLI DIAM");

    let target_sesno = append_type_changed_session(
        &db_path,
        &[ElementWrite::Update(cyli_draft)],
        "ct-s7 box to cyli",
    );
    assert_eq!(target_sesno, BASE_SESNO + 1);

    let base = open_dbset_at(&db_path, BASE_SESNO);
    let target = open_dbset_at(&db_path, target_sesno);

    // 1. L2 逐元素差分：类型变化时属性差恒空，但 type_changed 非空且不判 unchanged。
    let diff = diff_element(&base, &target, BOX_REF).expect("diff BOX->CYLI");
    assert_eq!(
        diff.type_changed,
        Some(("BOX".to_string(), "CYLI".to_string()))
    );
    assert!(
        diff.attributes.is_empty(),
        "不同模板间属性表不可比，type_changed 时 attributes 恒空"
    );
    assert!(!diff.is_unchanged());

    // 2. 窗口规划（含生产元数据门、闭包过滤与根分桶）。
    let unit_types = resolve_delivery_unit_types(&[]);
    let sources = WindowRootSources::collect(
        &db_path,
        BASE_SESNO,
        target_sesno,
        &base,
        &target,
        &unit_types,
        &[],
    )
    .expect("collect WindowRootSources for BOX->CYLI");

    sources.plan.accounts_for().expect("plan accounts_for");
    assert_eq!(sources.plan.report.changes.type_changed, 1);
    assert!(
        sources
            .plan
            .ledger
            .entries()
            .iter()
            .any(|e| e.refno == BOX_REF && e.kind == ChangeKind::TypeChanged),
        "账本必须记下 24384/24779 的 TypeChanged"
    );
    assert!(
        sources
            .plan
            .regenerate
            .contains(&(BOX_REF.word0, BOX_REF.word1)),
        "新旧 noun 均为模型单元，refno 必须进入 regenerate"
    );
    assert!(sources.closure.is_complete());
    assert!(sources.closure.contains(BOX_REF));
    assert!(sources.closure.contains(EQUI_REF));
    assert!(sources.closure.contains(ZONE_REF));

    // 即使只放行 Deleted / TypeChanged（模拟属性差为空且无几何过滤全开），闭包种子仍必须保留该 refno。
    let filtered_closure = sources.plan.affected_closure_filtering_ledger(
        &base,
        &target,
        |entry| matches!(entry.kind, ChangeKind::Deleted | ChangeKind::TypeChanged),
    );
    assert!(filtered_closure.contains(BOX_REF));
    assert!(filtered_closure.contains(EQUI_REF));

    let impact = sources.impact(&sources.roots_s);
    let root_plan = plan_window_roots(&sources.roots_t, &sources.roots_s, &impact);
    assert!(
        root_plan.regen.iter().any(|r| r.root == refno_enum(EQUI_REF)),
        "属主根 EQUI 24384/24778 必须进入 regen"
    );
    assert!(
        !root_plan.advance.contains(&refno_enum(EQUI_REF)),
        "受 TypeChanged 波及的根不得走 advance"
    );
    assert!(
        !root_plan.advance.is_empty(),
        "未受波及的其他根应正常走 advance"
    );
    assert!(root_plan.delete.is_empty());

    let items = root_plan.work_items(8000, "DESI", target_sesno as i32);
    assert!(
        items.iter().any(|item| {
            item.action == ModelWorkAction::RegenRoot
                && item.target_refno == "24384/24778"
                && item.noun == "EQUI"
        }),
        "工作项必须包含 EQUI 24384/24778 的 RegenRoot：{items:?}"
    );

    // 3. e3d-model 执行层：新 noun CYLI 正常重建，产出 upsert 而非 remove。
    let outcome = execute_plan(&target, sources.plan);
    assert!(
        outcome.report.regen_failed.is_empty(),
        "CYLI 执行不应失败：{:?}",
        outcome.report.regen_failed
    );
    let expected_id = GeometryId::Element {
        refno: BOX_REF.to_string(),
    };
    assert!(
        outcome
            .upserts
            .iter()
            .any(|g| g.geometry_id == expected_id),
        "新 noun CYLI 必须产出 upsert 几何"
    );
    assert!(
        !outcome.removals.contains(&expected_id),
        "出几何的新 noun 不应被放进 removals"
    );
}

/// 场景 2：模型单元变为不出几何的非模型单元（`BOX -> TEXT`，保留同一 `RefNo`）。
///
/// 验证：
/// - `TEXT` 属于无几何非模型单元（`!is_model_unit("TEXT")` 且 `noun_is_no_geometry_model_entry("TEXT")`）；
/// - target 端不再是模型单元，必须靠**两端上卷（回溯 base 端）**把 `24384/24779` 收入 `plan.regenerate`；
/// - 即使开启无几何名词过滤（`noun_is_no_geometry_model_entry`），`TypeChanged` 仍强制保留在闭包种子中；
/// - `execute_plan` 在 target 端发现不再是模型单元时，**正确清理旧几何**（产出 `removals`，绝不静默跳过）；
/// - gen-model 窗口根规划层将属主 `EQUI` 归入 `RegenRoot`，整根刷新清除旧几何。
#[test]
fn ct_s7_unit_to_non_unit_type_change_rolls_up_base_seeds_closure_and_emits_remove() {
    assert!(!category::is_model_unit("TEXT"));
    assert!(
        noun_is_no_geometry_model_entry("TEXT"),
        "TEXT 是无几何非模型单元，用于检验 TypeChanged 不被无几何过滤吞掉"
    );

    let (_tmp, db_path) = extract_baseline_db8000();
    let mut templates = open_templates();
    let text_tpl = templates
        .template_for(db1_hash("TEXT"))
        .expect("load TEXT template")
        .expect("TEXT template exists")
        .clone();

    let text_draft =
        RecordDraft::from_template(BOX_REF, EQUI_REF, &text_tpl).expect("build TEXT draft");
    let target_sesno = append_type_changed_session(
        &db_path,
        &[ElementWrite::Update(text_draft)],
        "ct-s7 box to text",
    );

    let base = open_dbset_at(&db_path, BASE_SESNO);
    let target = open_dbset_at(&db_path, target_sesno);

    let diff = diff_element(&base, &target, BOX_REF).expect("diff BOX->TEXT");
    assert_eq!(
        diff.type_changed,
        Some(("BOX".to_string(), "TEXT".to_string()))
    );
    assert!(diff.attributes.is_empty());

    // 直接验证 e3d-model 规划器 + 元数据门：即便谓词放行空属性以外的任何元数据，TypeChanged 也绝不被放行。
    let window = collect_window(&db_path, BASE_SESNO, target_sesno).expect("collect window");
    let direct_plan = plan_update_with(&base, &target, &window, PlanLimits::default(), |d| {
        if d.type_changed.is_some() {
            // 与 gen-model `change_metadata_tier_with_uda` 同口径：type_changed 一律返回 None。
            None
        } else {
            Some(e3d_model::increment::NoModelTier::MetadataOnly)
        }
    });
    direct_plan.accounts_for().expect("direct plan accounts_for");
    assert!(
        direct_plan
            .regenerate
            .contains(&(BOX_REF.word0, BOX_REF.word1)),
        "target 端 TEXT 不是模型单元，必须靠回溯 base 端上卷把 BOX_REF 送进 regenerate"
    );
    assert!(
        direct_plan.report.no_model.is_empty(),
        "BOX->TEXT 不得落进 no_model：{:?}",
        direct_plan.report.no_model
    );

    // 验证闭包过滤：即使显式剔除 `noun_is_no_geometry_model_entry`，`TypeChanged` 仍必须保留在闭包种子中。
    let closure = direct_plan.affected_closure_filtering_ledger(&base, &target, |entry| {
        matches!(entry.kind, ChangeKind::Deleted | ChangeKind::TypeChanged)
            || !noun_is_no_geometry_model_entry(&entry.noun)
    });
    assert!(closure.is_complete());
    assert!(closure.contains(BOX_REF));
    assert!(closure.contains(EQUI_REF));
    assert!(closure.contains(ZONE_REF));

    // 执行层：target 端新 noun `TEXT` 不出几何 -> 必须进入 `removals` 清理旧几何，而非静默跳过。
    let outcome = execute_plan(&target, direct_plan);
    let expected_id = GeometryId::Element {
        refno: BOX_REF.to_string(),
    };
    assert!(
        outcome.removals.contains(&expected_id),
        "新 noun TEXT 不再是模型单元时，execute_plan 必须产生 Remove 清理旧几何：{:?}",
        outcome.removals
    );
    assert!(
        outcome.upserts.is_empty(),
        "新 noun TEXT 不应产出任何 upsert 几何"
    );
    assert_eq!(outcome.report.regen_skipped.len(), 1);
    assert!(outcome.report.regen_failed.is_empty());

    // gen-model 窗口根规划层：属主 EQUI 24384/24778 必须进入 RegenRoot。
    let unit_types = resolve_delivery_unit_types(&[]);
    let sources = WindowRootSources::collect(
        &db_path,
        BASE_SESNO,
        target_sesno,
        &base,
        &target,
        &unit_types,
        &[],
    )
    .expect("collect WindowRootSources for BOX->TEXT");
    let impact = sources.impact(&sources.roots_s);
    let root_plan = plan_window_roots(&sources.roots_t, &sources.roots_s, &impact);
    assert!(root_plan.regen.iter().any(|r| r.root == refno_enum(EQUI_REF)));
    assert!(!root_plan.advance.contains(&refno_enum(EQUI_REF)));
}

/// 场景 3：交付单元根自身变类型为非根非几何类型（`EQUI 24384/24778 -> TEXT`，且原成员 `BOX` 随删）。
///
/// 验证：
/// - `roots_s` 包含旧根 `EQUI 24384/24778`，`roots_t` 不再包含 `24384/24778`；
/// - 账本对 `24384/24778` 记录 `TypeChanged`（`EQUI -> TEXT`），闭包仍包含 `24384/24778` 及 `ZONE`；
/// - `plan_window_roots` 必须将 `24384/24778` 归入 `delete`，产出 `ModelWorkAction::DeleteCleanup`（noun 取 S 端 `"EQUI"`），
///   绝不出现在 `regen` 或 `advance` 中。
#[test]
fn ct_s7_delivery_root_to_non_root_type_change_emits_delete_cleanup() {
    let (_tmp, db_path) = extract_baseline_db8000();
    let mut templates = open_templates();
    let text_tpl = templates
        .template_for(db1_hash("TEXT"))
        .expect("load TEXT template")
        .expect("TEXT template exists")
        .clone();

    let equi_as_text =
        RecordDraft::from_template(EQUI_REF, ZONE_REF, &text_tpl).expect("build EQUI->TEXT draft");
    let target_sesno = append_type_changed_session(
        &db_path,
        &[
            ElementWrite::Update(equi_as_text),
            ElementWrite::Delete(BOX_REF),
        ],
        "ct-s7 equi root to text non-root",
    );

    let base = open_dbset_at(&db_path, BASE_SESNO);
    let target = open_dbset_at(&db_path, target_sesno);
    let unit_types = resolve_delivery_unit_types(&[]);

    let sources = WindowRootSources::collect(
        &db_path,
        BASE_SESNO,
        target_sesno,
        &base,
        &target,
        &unit_types,
        &[],
    )
    .expect("collect WindowRootSources for EQUI->TEXT");

    sources.plan.accounts_for().expect("plan accounts_for");
    assert!(
        sources
            .plan
            .ledger
            .entries()
            .iter()
            .any(|e| e.refno == EQUI_REF && e.kind == ChangeKind::TypeChanged),
        "账本必须记下 EQUI 24384/24778 的 TypeChanged"
    );
    assert!(sources.closure.contains(EQUI_REF));
    assert!(sources.closure.contains(ZONE_REF));
    assert!(
        sources
            .roots_s
            .iter()
            .any(|r| r.refno == refno_enum(EQUI_REF) && r.noun == "EQUI"),
        "S 端根集必须包含旧根 EQUI 24384/24778"
    );
    assert!(
        !sources.roots_t.iter().any(|r| r.root == refno_enum(EQUI_REF)),
        "T 端根集中 24384/24778 变为 TEXT 后不再是生成根"
    );

    let impact = sources.impact(&sources.roots_s);
    let root_plan = plan_window_roots(&sources.roots_t, &sources.roots_s, &impact);
    assert!(
        root_plan
            .delete
            .iter()
            .any(|r| r.refno == refno_enum(EQUI_REF) && r.noun == "EQUI"),
        "旧根不再为根时必须进入 delete 桶：{:?}",
        root_plan.delete
    );
    assert!(!root_plan.regen.iter().any(|r| r.root == refno_enum(EQUI_REF)));
    assert!(!root_plan.advance.contains(&refno_enum(EQUI_REF)));

    let items = root_plan.work_items(8000, "DESI", target_sesno as i32);
    assert!(
        items.iter().any(|item| {
            item.action == ModelWorkAction::DeleteCleanup
                && item.target_refno == "24384/24778"
                && item.noun == "EQUI"
        }),
        "工作项必须产出 DeleteCleanup(24384/24778, EQUI)：{items:?}"
    );
}

/// 场景 4：交付单元根变类型为另一种交付单元根（`EQUI -> STRU`，仍挂 `BOX` 成员），
/// 并同时核验「属性差为空的纯 `TypeChanged` 差分」在账本与闭包中绝不被静默丢弃。
#[test]
fn ct_s7_delivery_root_to_another_root_emits_regen_root_with_new_noun() {
    let (_tmp, db_path) = extract_baseline_db8000();
    let mut templates = open_templates();
    let stru_tpl = templates
        .template_for(db1_hash("STRU"))
        .expect("load STRU template")
        .expect("STRU template exists")
        .clone();

    let mut equi_as_stru =
        RecordDraft::from_template(EQUI_REF, ZONE_REF, &stru_tpl).expect("build EQUI->STRU draft");
    equi_as_stru.push_member(BOX_REF);

    let target_sesno = append_type_changed_session(
        &db_path,
        &[ElementWrite::Update(equi_as_stru)],
        "ct-s7 equi root to stru root",
    );

    let base = open_dbset_at(&db_path, BASE_SESNO);
    let target = open_dbset_at(&db_path, target_sesno);
    let unit_types = resolve_delivery_unit_types(&[]);

    // 先验证底层 plan_update：纯类型变化时账本记 TypeChanged，且闭包必含该根。
    let window = collect_window(&db_path, BASE_SESNO, target_sesno).expect("collect window");
    let raw_plan = plan_update(&base, &target, &window);
    assert_eq!(raw_plan.report.changes.type_changed, 1);

    // 验证纯内存账本构造：即使 attributes 为空、owner/members 均为 None，record 仍产生 TypeChanged。
    let mut ledger = ChangeLedger::default();
    let empty_attr_diff = ElementDiff {
        refno: EQUI_REF.to_string(),
        noun: "STRU".to_string(),
        type_changed: Some(("EQUI".to_string(), "STRU".to_string())),
        owner_changed: None,
        members: None,
        attributes: Vec::new(),
        opaque: false,
    };
    assert!(!empty_attr_diff.is_unchanged());
    ledger.record(EQUI_REF, &empty_attr_diff);
    assert_eq!(ledger.of_kind(ChangeKind::TypeChanged).count(), 1);

    let sources = WindowRootSources::collect(
        &db_path,
        BASE_SESNO,
        target_sesno,
        &base,
        &target,
        &unit_types,
        &[],
    )
    .expect("collect WindowRootSources for EQUI->STRU");

    assert!(sources.closure.contains(EQUI_REF));
    assert!(
        sources
            .roots_t
            .iter()
            .any(|r| r.root == refno_enum(EQUI_REF) && r.noun == "STRU"),
        "T 端根集应以新 noun STRU 保留 24384/24778"
    );

    let impact = sources.impact(&sources.roots_s);
    let root_plan = plan_window_roots(&sources.roots_t, &sources.roots_s, &impact);
    assert!(
        root_plan
            .regen
            .iter()
            .any(|r| r.root == refno_enum(EQUI_REF) && r.noun == "STRU"),
        "新 noun 仍是交付单元根时必须进 regen 且 noun 取 T 端 STRU"
    );
    assert!(
        !root_plan.delete.iter().any(|r| r.refno == refno_enum(EQUI_REF)),
        "新 noun 仍为根时不应产出 DeleteCleanup"
    );
    assert!(!root_plan.advance.contains(&refno_enum(EQUI_REF)));

    let items = root_plan.work_items(8000, "DESI", target_sesno as i32);
    assert!(
        items.iter().any(|item| {
            item.action == ModelWorkAction::RegenRoot
                && item.target_refno == "24384/24778"
                && item.noun == "STRU"
        }),
        "工作项必须产出 RegenRoot(24384/24778, STRU)：{items:?}"
    );
}
