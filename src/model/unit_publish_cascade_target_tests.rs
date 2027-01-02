//! GitHub #144 —— 级联目标根与单元级发布（ADR-080）的交界。
//! 窗口规划器的三条级联（结构连接 C2、电缆端点 C8、设计引用 P4）把「对端 / 引用者」所在的生成根并进 `regen`，
//! - **真库，假定源**：ams7999 等库里带目录正体的 `PJOI` 与它 `CREF` 的梁，把其中一端当成一窗仅有的候选
//!   喂给 e3d-model 的 `plan_update_with`，看它点名了谁、子计划切出来是什么。2026-11-11 钉的是缺口（两个方向都不
//!   点名对端）；2026-11-12 e3d-model 的关节级联接上主关节之后改钉「两端一起点名」——四本库那条是手动的，

use e3d_model::increment::AffectedClosure;

use super::*;
use crate::model_domain::generation_root::{
    GenerationRoot, GenerationRootKind, enumerate_generation_roots, refno_from_e3d, refno_to_e3d,
    resolve_delivery_unit_types,
};
use crate::runtime_exec::manual_update::{ DeliveryUnitSummary, UnitPublishHint, UnitTask, collect_unit_tasks, };
use crate::model_domain::structural_connection::{ StructuralConnectionCascade, roots_on_owner_chain, };
use crate::model::window_root_plan::{
    PersistedRoot, WindowImpact, WindowRootPlan, WindowRootSources, change_metadata_tier,
    plan_window_roots,
};

fn key_of(refno: RefNo) -> (u32, u32) { (refno.word0, refno.word1) }

/// `DeliveryUnitSummary`；规划没退化就带上单元级发布的基线 S、D10 名单与级联目标根的名单）与 `manual_update.rs`
fn window_unit_tasks(
    dbnum: u32,
    sources: &WindowRootSources,
    roots_s: &[PersistedRoot],
    impact: &WindowImpact,
    plan: &WindowRootPlan,
) -> Vec<UnitTask> {
    window_unit_tasks_as(dbnum, sources, roots_s, impact, plan, true)
}

fn window_unit_tasks_as(
    dbnum: u32,
    sources: &WindowRootSources,
    roots_s: &[PersistedRoot],
    impact: &WindowImpact,
    plan: &WindowRootPlan,
    with_cascade_target_list: bool,
) -> Vec<UnitTask> {
    let settled: BTreeSet<RefnoEnum> = roots_s.iter().map(|root| root.refno).collect();
    let units: Vec<DeliveryUnitSummary> = plan
        .regen
        .iter()
        .map(|root| DeliveryUnitSummary {
            root_refno: root.root.to_pdms_str(),
            noun: root.noun.clone(),
            name: root.name.clone(),
            will_generate: true,
            ..Default::default()
        })
        .collect();
    let unit_publish_base_sesno = plan.degraded.is_none().then_some(sources.base_sesno);
    let no_model_only_roots: Vec<String> = if unit_publish_base_sesno.is_some() {
        sources
            .no_model_only(roots_s, &settled, impact, plan)
            .roots
            .iter()
            .map(|root| root.to_pdms_str())
            .collect()
    } else {
        Vec::new()
    };
    let cascade_target_roots: Vec<String> =
        if with_cascade_target_list && unit_publish_base_sesno.is_some() {
            sources.unit_publish_cascade_targets(plan)
        } else {
            Vec::new()
        };
    collect_unit_tasks(
        &units,
        &[],
        dbnum,
        sources.target_sesno as i32,
        unit_publish_base_sesno,
        &no_model_only_roots,
        &cascade_target_roots,
    )
}

fn task_of_root<'a>(tasks: &'a [UnitTask], root: RefnoEnum) -> Option<&'a UnitTask> {
    let name = root.to_pdms_str();
    tasks.iter().find(|task| task.root_refno == name)
}

const FIXTURE_WORD0: u32 = 24384;
const FIXTURE_DBNUM: u32 = 7999;
const BASE_SESNO: u32 = 41;
const TARGET_SESNO: u32 = 42;

fn rf(n: u32) -> RefNo { RefNo::new(FIXTURE_WORD0, n) }

fn rr(n: u32) -> RefnoEnum { refno_from_e3d(rf(n)) }

fn fixture_keys(ids: &[u32]) -> BTreeSet<(u32, u32)> { ids.iter().map(|id| (FIXTURE_WORD0, *id)).collect() }

fn fixture_root(n: u32) -> GenerationRoot {
    GenerationRoot { root: rr(n), noun: "FRMW".into(), name: format!("/FRMW-{n}"), kind: GenerationRootKind::Normal, }
}

fn fixture_owners() -> BTreeMap<(u32, u32), RefNo> {
    [(1, 1), (10, 1), (20, 1), (11, 10), (12, 10), (21, 20), (22, 20),]
    .into_iter()
    .map(|(element, owner)| ((FIXTURE_WORD0, element), rf(owner)))
    .collect()
}

fn fixture_sources(regenerate: &[u32], closure: &[u32]) -> WindowRootSources {
    WindowRootSources {
        base_sesno: BASE_SESNO,
        target_sesno: TARGET_SESNO,
        roots_s: [10, 20]
            .iter()
            .map(|n| PersistedRoot::from(&fixture_root(*n)))
            .collect(),
        roots_t: vec![fixture_root(10), fixture_root(20)],
        plan: UpdatePlan {
            regenerate: fixture_keys(regenerate),
            remove: BTreeSet::new(),
            regenerate_derived: BTreeSet::new(),
            derived_stale: BTreeSet::new(),
            regenerate_marks: BTreeSet::new(),
            remove_marks: BTreeSet::new(),
            ledger: ChangeLedger::new(),
            full_rebuild: None,
            foreign_targets: Vec::new(),
            touched_cable_anchors: Vec::new(),
            report: Default::default(),
        },
        closure: AffectedClosure { refnos: fixture_keys(closure), unreadable: Vec::new(), },
        target_owners: Default::default(),
        index_keys: 100,
        xgeometry_observed: 0,
        xgeometry_unreadable: 0,
        nested_roots: 0,
        duplicate_coverage_elements: 0,
        structural_connection: Default::default(),
        cable_endpoint: Default::default(),
        design_reference: Default::default(),
        rigid: Default::default(),
        removed_units: Vec::new(),
        changes: Default::default(),
        cache_stamp_refnos: BTreeSet::new(),
        type_changed_base_room_nouns: Vec::new(),
        panel_descendant_room_changes: Vec::new(),
        timings: Default::default(),
    }
}

#[test]
fn a_cascade_target_root_that_also_changed_itself_is_regenerated_whole_not_by_unit() {
    let owners = fixture_owners();
    let cases: [(&str, &str, u32, u32, u32); 4] = [
        ("C2 跨根：关节 11（根 10）变了，它切的梁 21 在根 20；根 20 自己另有板 22 变了", "C2", 20, 21, 10),
        ("C8 跨根：端点 11 变了，引用它的电缆段 21 在根 20；根 20 自己另有 22 变了", "C8", 20, 21, 10),
        ("P4 跨根：11 变了，POSREF 指着它的 21 在根 20；根 20 自己另有 22 变了", "P4", 20, 21, 10),
        ("C2 同根：关节 11 变了，它切的梁 12 与它同在根 10", "C2", 10, 12, 20),
    ];
    for (label, cascade, target_root, implicated, control_root) in cases {
        let mut sources = fixture_sources(&[11, 22], &[1, 10, 11, 20, 22]);
        sources.structural_connection.enabled = true;
        sources.cable_endpoint.enabled = true;
        sources.design_reference.enabled = true;
        match cascade {
            "C2" => {
                sources.structural_connection.far_end_roots.insert(rr(target_root));
            }
            "C8" => {
                sources.cable_endpoint.referrer_roots.insert(rr(target_root));
            }
            "P4" => {
                sources.design_reference.referrer_roots.insert(rr(target_root));
            }
            other => unreachable!("{other}"),
        }
        let roots_s = sources.roots_s.clone();
        let impact = sources.impact(&roots_s);
        let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
        assert_eq!(plan.degraded, None, "{label}");
        assert_eq!(
            plan.regen.iter().map(|root| root.root).collect::<Vec<_>>(),
            vec![rr(10), rr(20)],
            "{label}：两根都被闭包直接命中，都在 regen 里"
        );
        assert!(sources.cascaded_roots().contains(&rr(target_root)), "{label}：根 {target_root} 是级联目标");
        let sets = window_plan_sets(
            FIXTURE_DBNUM,
            Path::new("issue-144-fixture"),
            BASE_SESNO,
            TARGET_SESNO,
            &sources.plan,
            None,
        );
        let subplan = restrict_plan_to_root(&sets, rf(target_root), &owners, &owners).expect("subplan");
        assert!(!subplan.is_empty(), "{label}：前提 1——根 {target_root} 自己这一窗也有改动，子计划不空（空的话执行体本来就回退整根重算）");
        assert!(
            !subplan.regenerate.contains(&(FIXTURE_WORD0, implicated)),
            "{label}：前提 2——plan_update 不认识这条跨元素依赖，被牵连的 {implicated} 不在子计划里"
        );
        let tasks = window_unit_tasks(FIXTURE_DBNUM, &sources, &roots_s, &impact, &plan);
        let control = task_of_root(&tasks, rr(control_root)).expect("control root task");
        assert_eq!(
            control.unit_publish,
            Some(UnitPublishHint { source_start_sesno: BASE_SESNO, no_model_only: false, }),
            "{label}：对照——根 {control_root} 只被直接命中、不是级联目标，照旧带单元级提示"
        );
        let task = task_of_root(&tasks, rr(target_root)).expect("cascade target root task");
        assert!(task.transform.is_none(), "{label}：级联目标根不走刚体前移");
        assert!(
            task.unit_publish.is_none(),
            "{label}：根 {target_root} 既被闭包直接命中、又是级联目标。它的子计划 = {subplan:?}（不空），被牵连的 \
             {implicated} 不在其中；任务却带着单元级提示 {:?}——执行体只会重建子计划里那几件，{implicated} 留在旧几何上。\
             这种根必须整根重算（GitHub #144）",
            task.unit_publish
        );
    }
}

/// PJOI 与同根的梁」「不成单元却给梁出刀的关节与被它切的梁」原先也是这个样子；2026-11-12 起由 e3d-model 的关节
#[test]
fn roots_outside_every_cascade_target_set_keep_their_unit_publish_hint() {
    let cases: [(&str, bool, bool, Option<u32>); 4] = [
        ("三条级联都关着", false, false, None),
        ("缺省配置：C2 关、C8 / P4 开，没有目标", false, true, None),
        ("三条都开着，没有目标", true, true, None),
        ("三条都开着，目标是另一根（20）", true, true, Some(20)),
    ];
    for (label, c2, others, target) in cases {
        let mut sources = fixture_sources(&[11, 22], &[1, 10, 11, 20, 22]);
        sources.structural_connection.enabled = c2;
        sources.cable_endpoint.enabled = others;
        sources.design_reference.enabled = others;
        if let Some(target) = target {
            sources.structural_connection.far_end_roots.insert(rr(target));
        }
        let roots_s = sources.roots_s.clone();
        let impact = sources.impact(&roots_s);
        let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
        assert!(!sources.cascaded_roots().contains(&rr(10)), "{label}：根 10 不是级联目标");
        let tasks = window_unit_tasks(FIXTURE_DBNUM, &sources, &roots_s, &impact, &plan);
        assert_eq!(
            task_of_root(&tasks, rr(10)).expect("root 10 task").unit_publish,
            Some(UnitPublishHint { source_start_sesno: BASE_SESNO, no_model_only: false, }),
            "{label}：根 10 照旧带单元级提示"
        );
    }
}

const AMS_PROJECT_DIR: &str = r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000";
const APS_PROJECT_DIR: &str = r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000";
const CATALOGUE_PROJECT_DIR: &str = r"D:\AVEVA\Projects\E3D3.1\AvevaCatalogue\acp000";

fn env_dir(name: &str, default: &str) -> PathBuf {
    PathBuf::from(std::env::var(name).unwrap_or_else(|_| default.into()))
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

struct SharedResolver(Arc<e3d_model::DirectoryDbResolver>);

impl DbFileResolver for SharedResolver {
    fn resolve(&self, dbno: u32) -> Option<DbFilePin> { DbFileResolver::resolve(&*self.0, dbno) }
}

/// 一个项目的开库现场：设计库钉会话，目录库按库号从项目目录与 AVEVA 目录项目里找（与 e3d-model
struct Project {
    attlib: PathBuf,
    desi_template: PathBuf,
    resolver: Arc<e3d_model::DirectoryDbResolver>,
}

impl Project {
    fn open(schema: &DirectSchema, project_dir: &Path) -> Self {
        let mut dirs = vec![project_dir.to_path_buf()];
        let catalogue = env_dir("AIOS_ACP_PROJECT_DIR", CATALOGUE_PROJECT_DIR);
        if catalogue.is_dir() && catalogue.as_path() != project_dir {
            dirs.push(catalogue);
        }
        let resolver = e3d_model::DirectoryDbResolver::scan(&dirs, schema.template_dir())
            .expect("scan the project directories into a dbno → file table");
        Self {
            attlib: schema.template_dir().join("attlib.dat"),
            desi_template: template_file_for(schema.template_dir(), "DESI").expect("DESI template"),
            resolver: Arc::new(resolver),
        }
    }

    fn set_at(&self, file: &Path, sesno: u32) -> Option<Arc<DbSet>> {
        let set = Arc::new(
            DbSet::with_attlib_file_and_resolver(&self.attlib, Box::new(SharedResolver(self.resolver.clone()))).ok()?,
        );
        set.add_db(DbFilePin {
            file: file.to_path_buf(),
            template: self.desi_template.clone(),
            db_type: Some("DESI".into()),
            sesno: Some(sesno),
        })
        .ok()?;
        Some(set)
    }
}

fn chain_steps(file: &Path, last: usize) -> Result<Vec<(u32, u32)>, String> {
    let sessions: Vec<u32> = ReadOnlyEngine::open(file)
        .map_err(|error| format!("打不开：{error}"))?
        .sessions()
        .map_err(|error| format!("会话链读不出：{error}"))?
        .iter()
        .map(|session| session.session_id)
        .collect();
    if sessions.len() < 2 {
        return Err(format!("只有 {} 个会话", sessions.len()));
    }
    let mut steps: Vec<(u32, u32)> = sessions
        .windows(2)
        .take(if last == 0 { usize::MAX } else { last })
        .map(|pair| (pair[1], pair[0]))
        .collect();
    steps.reverse();
    Ok(steps)
}

fn root_keys_of(roots: &[GenerationRoot]) -> BTreeSet<(u32, u32)> {
    roots
        .iter()
        .map(|root| key_of(refno_to_e3d(root.root)))
        .collect()
}

const JOINT_NOUNS: [&str; 6] = ["PJOI", "SJOI", "SUBJ", "SCOJ", "PCOJ", "FIXING"];
const BEAM_NOUNS: [&str; 4] = ["SCTN", "GENSEC", "STWALL", "WALL"];

/// 结构连接的同库对端，回指成立才算：关节（`CREF`）→ 梁，梁的 `JOIS` / `JOIE` 得指回来；梁（`JOIS` / `JOIE`）→
fn connection_partners(set: &Arc<DbSet>, refno: RefNo, noun: &str) -> Vec<RefNo> {
    let element = set.element(refno);
    let mut out = Vec::new();
    if JOINT_NOUNS.contains(&noun) {
        if let Ok(Some(beam)) = element.get_ref("CREF")
            && beam.dbno() == refno.dbno()
        {
            let far = set.element(beam);
            let points_back = [far.get_ref("JOIS"), far.get_ref("JOIE")]
                .into_iter()
                .any(|joint| matches!(joint, Ok(Some(joint)) if joint == refno));
            if points_back {
                out.push(beam);
            }
        }
    } else if BEAM_NOUNS.contains(&noun) {
        for attribute in ["JOIS", "JOIE"] {
            if let Ok(Some(joint)) = element.get_ref(attribute)
                && joint.dbno() == refno.dbno()
                && matches!(set.element(joint).get_ref("CREF"), Ok(Some(beam)) if beam == refno)
                && !out.contains(&joint)
            {
                out.push(joint);
            }
        }
    }
    out
}

fn is_model_unit(set: &Arc<DbSet>, refno: RefNo) -> bool {
    matches!(e3d_model::category::is_model_unit_of(&set.element(refno)), Ok(true))
}

/// 梁建模时，`joint` 这只关节的目录刀在梁的账上留下的痕迹。e3d-model `elmodl::collect_joint_negatives` 对 `SCTN`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JointCutTrace {
    Applied,
    NoCutters,
    Skipped,
    Unclear,
    BeamNotModeled,
}

impl JointCutTrace {
    fn label(self) -> &'static str {
        match self {
            Self::Applied => "刀扣在梁上",
            Self::NoCutters => "有几何源、没有负体，不出刀",
            Self::Skipped => "没有几何源或读挂，不出刀",
            Self::Unclear => "账上分不出",
            Self::BeamNotModeled => "梁建不出实体",
        }
    }
}

fn joint_cut_trace(set: &Arc<DbSet>, beam: RefNo, joint: RefNo) -> JointCutTrace {
    let Some((noun, generated)) = modeled_solid(set, beam) else {
        return JointCutTrace::BeamNotModeled;
    };
    cut_trace_in(&noun, &generated, joint, &[format!("关节 {joint}：")])
}

/// `refno` 这一端建出来的实体与它的 noun；建不出实体（读挂、建模失败、不出体）给 `None`。
fn modeled_solid(set: &Arc<DbSet>, refno: RefNo) -> Option<(String, GeneratedElement)> {
    let element = set.element(refno);
    let noun = element.element_type().ok()?;
    let category = e3d_model::category::element_category(&element, e3d_model::category::classify(&noun)).ok()?;
    match e3d_model::elmodl::model_element(&element, category).ok()? {
        e3d_model::elmodl::Modeled::Solid(generated) => Some((noun, *generated)),
        _ => None,
    }
}

fn cut_trace_in(host_noun: &str, generated: &GeneratedElement, source: RefNo, tags: &[String]) -> JointCutTrace {
    if generated
        .negatives_skipped
        .iter()
        .chain(generated.joint_cuts_explained.iter())
        .any(|skipped| skipped.refno == source)
    {
        return JointCutTrace::Skipped;
    }
    if let Some(note) = generated
        .notes
        .iter()
        .find(|note| tags.iter().any(|tag| note.contains(tag)))
    {
        return if note.contains("没有负体") {
            JointCutTrace::NoCutters
        } else {
            JointCutTrace::Unclear
        };
    }
    if host_noun == "SCTN" && generated.negatives_applied > 0 {
        JointCutTrace::Applied
    } else {
        JointCutTrace::Unclear
    }
}

/// 型钢只建一次。e3d-model `elmodl::collect_member_joint_negatives` 对每只来源恰好留一种（与
/// 型钢建不出实体给 `None`。
fn member_chain_cut_traces(set: &Arc<DbSet>, section: RefNo, sources: &[RefNo]) -> Option<Vec<JointCutTrace>> {
    let (noun, generated) = modeled_solid(set, section)?;
    Some(
        sources
            .iter()
            .map(|&source| {
                cut_trace_in(&noun, &generated, source, &[format!("成员配件 {source}："), format!("成员链下嵌套关节 {source}："),])
            })
            .collect(),
    )
}

fn negatives_applied_on(set: &Arc<DbSet>, beam: RefNo) -> usize {
    let element = set.element(beam);
    let Ok(noun) = element.element_type() else {
        return 0;
    };
    let modeled =
        e3d_model::category::element_category(&element, e3d_model::category::classify(&noun))
            .ok()
            .and_then(|category| e3d_model::elmodl::model_element(&element, category).ok());
    match modeled {
        Some(e3d_model::elmodl::Modeled::Solid(generated)) => {
            usize::try_from(generated.negatives_applied).unwrap_or(0)
        }
        _ => 0,
    }
}

fn elements_of_noun(file: &Path, sesno: u32, noun: &str) -> Vec<RefNo> {
    let hash = e3d_attlib::db1_hash(noun);
    let mut engine = ReadOnlyEngine::open_at(file, sesno).expect("open the DESI file");
    engine
        .scan_elements(ScanTier::Header)
        .expect("scan element headers")
        .filter_map(|scanned| scanned.ok())
        .filter(|scanned| scanned.noun_hash == hash)
        .map(|scanned| scanned.refno)
        .collect()
}

/// 墙名下的开孔件 / 套管，照 e3d-model 建模的下钻（`elmodl::collect_host_cutters`）：见什么都往里走，碰到
fn wall_parts(
    set: &Arc<DbSet>,
    at: RefNo,
    part_noun: &str,
    cutting: &mut Vec<RefNo>,
    bare: &mut Vec<RefNo>,
    budget: &mut usize,
) {
    let Ok(members) = set.element(at).members() else {
        return;
    };
    for member in members {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let Ok(noun) = member.element_type() else {
            continue;
        };
        if noun == part_noun {
            if matches!(member.get_double_array("DESP"), Ok(Some(desp)) if desp.len() >= 10) {
                cutting.push(member.refno());
            } else {
                bare.push(member.refno());
            }
        } else {
            wall_parts(set, member.refno(), part_noun, cutting, bare, budget);
        }
    }
}

/// 型钢成员链上自成单元的刀源，照 e3d-model 建模的名单（`elmodl::member_chain_sources`）里语料有的三种：直属
fn member_chain_units(set: &Arc<DbSet>, section: RefNo) -> Vec<(RefNo, &'static str)> {
    let mut units = Vec::new();
    let Ok(members) = set.element(section).members() else {
        return units;
    };
    for member in members {
        let Ok(noun) = member.element_type() else {
            continue;
        };
        let nested = match noun.as_str() {
            "FITT" => {
                units.push((member.refno(), "FITT"));
                continue;
            }
            "CMFI" => "SBFI",
            "SNOD" => "SJOI",
            _ => continue,
        };
        let Ok(subs) = member.members() else {
            continue;
        };
        for sub in subs {
            if matches!(sub.element_type().as_deref(), Ok(sub_noun) if sub_noun == nested) {
                units.push((sub.refno(), nested));
            }
        }
    }
    units.retain(|(unit, _)| is_model_unit(set, *unit));
    units
}

/// 这只件肯定没有给别人出刀的几何源：没有 `SPRE`（目录件），名下也没有 `TMPL`（模板）。e3d-model 的门
fn has_no_cut_source(set: &Arc<DbSet>, part: RefNo) -> bool {
    let element = set.element(part);
    if !matches!(element.get_ref("SPRE"), Ok(None)) {
        return false;
    }
    match element.members() {
        Ok(mut members) => {
            !members.any(|member| matches!(member.element_type().as_deref(), Ok("TMPL")))
        }
        Err(_) => false,
    }
}

fn hypothetical_window(sesno: u32, candidates: &[RefNo]) -> e3d_model::increment::WindowDiff {
    let nowhere = e3d_io::index::RecordPosition { page: e3d_io::page::PageId::new(1, 0), offset_words: 0, };
    e3d_model::increment::WindowDiff {
        base_sesno: sesno,
        target_sesno: sesno,
        base_root: nowhere.page,
        target_root: nowhere.page,
        diff: e3d_io::index::CompletedIndexDiff {
            changes: candidates
                .iter()
                .map(|&refno| e3d_io::index::IndexCandidate::Inserted {
                    refno,
                    target: nowhere,
                })
                .collect(),
            tally: Default::default(),
            diagnostics: Default::default(),
            io: Default::default(),
        },
    }
}

struct Site {
    file: PathBuf,
    dbnum: u32,
    sesno: u32,
    set: Arc<DbSet>,
    owners: Arc<BTreeMap<(u32, u32), RefNo>>,
    roots: Vec<GenerationRoot>,
    root_keys: BTreeSet<(u32, u32)>,
}

#[derive(Debug, Clone, Copy, Default)]
struct RootFacts {
    degraded: bool,
    in_regen: bool,
    cascaded: bool,
    subplan_names_something: bool,
    subplan_names_implicated: bool,
    hinted: bool,
}

impl RootFacts {
}

impl Site {
    fn open(project: &Project, file: &Path, sesno: u32) -> Self {
        let set = project.set_at(file, sesno).expect("pin the DESI file");
        let index = scan_index(file, Some(sesno)).expect("scan index");
        let roots =
            enumerate_generation_roots(&set, &index.roots, &resolve_delivery_unit_types(&[]))
                .expect("enumerate generation roots");
        let root_keys = root_keys_of(&roots);
        Self { file: file.to_path_buf(), dbnum: index.dbnum, sesno, set, owners: index.owners.clone(), roots, root_keys, }
    }

    fn root_chain(&self, element: RefNo) -> Vec<RefNo> {
        roots_on_owner_chain(&self.owners, &self.root_keys, element)
    }

    /// 假定 `candidates` 是这一窗仅有的候选：e3d-model 真的 `plan_update_with` 给计划，真的 `affected_closure` 给
    fn hypothetical(
        &self,
        candidates: &[RefNo],
        c2_on: bool,
        root: RefNo,
        implicated: RefNo,
    ) -> (RootFacts, BTreeSet<(u32, u32)>) {
        let window = hypothetical_window(self.sesno, candidates);
        let plan = plan_update_with(&self.set, &self.set, &window, PlanLimits::default(), change_metadata_tier);
        let named = plan.regenerate.clone();
        let closure = plan.affected_closure(&self.set, &self.set);
        let structural_connection = if c2_on {
            StructuralConnectionCascade::collect(&plan, &self.set, &self.set, &self.owners, &self.roots)
        } else {
            StructuralConnectionCascade::off()
        };
        let mut sources = WindowRootSources {
            base_sesno: self.sesno,
            target_sesno: self.sesno,
            roots_s: self.roots.iter().map(PersistedRoot::from).collect(),
            roots_t: self.roots.clone(),
            plan,
            closure,
            target_owners: Default::default(),
            index_keys: self.owners.len(),
            xgeometry_observed: 0,
            xgeometry_unreadable: 0,
            nested_roots: 0,
            duplicate_coverage_elements: 0,
            structural_connection,
            cable_endpoint: Default::default(),
            design_reference: Default::default(),
            rigid: Default::default(),
            removed_units: Vec::new(),
            changes: Default::default(),
            cache_stamp_refnos: BTreeSet::new(),
            type_changed_base_room_nouns: Vec::new(),
            panel_descendant_room_changes: Vec::new(),
            timings: Default::default(),
        };
        sources.cable_endpoint.enabled = true;
        sources.design_reference.enabled = true;
        let impact = sources.impact(&sources.roots_s);
        let root_plan = plan_window_roots(&sources.roots_t, &sources.roots_s, &impact);
        let root_enum = refno_from_e3d(root);
        let sets = window_plan_sets(self.dbnum, &self.file, self.sesno, self.sesno, &sources.plan, None);
        let subplan = restrict_plan_to_root(&sets, root, &self.owners, &self.owners)
            .expect("restrict the hypothetical plan to the root");
        let tasks = window_unit_tasks(self.dbnum, &sources, &sources.roots_s, &impact, &root_plan);
        let facts = RootFacts {
            degraded: root_plan.degraded.is_some(),
            in_regen: root_plan
                .regen
                .iter()
                .any(|candidate| candidate.root == root_enum),
            cascaded: sources.cascaded_roots().contains(&root_enum),
            subplan_names_something: !subplan.is_empty(),
            subplan_names_implicated: subplan.regenerate.contains(&key_of(implicated)),
            hinted: task_of_root(&tasks, root_enum).is_some_and(|task| task.unit_publish.is_some()),
        };
        (facts, named)
    }
}

/// 10～25 mm（E3D 导出的柱同样短这么多，2026-11-11 取证）。e3d-model 的关节级联 2026-11-12 接上主关节
#[test]
fn live_aps7166_a_primary_joint_and_the_column_it_cuts_are_planned_together() {
    let aps = env_dir("AIOS_APS_PROJECT_DIR", APS_PROJECT_DIR);
    let file = aps.join("aps7166_0001");
    if !file.is_file() {
        eprintln!("skip: 语料不在本机（{}）", file.display());
        return;
    }
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let sesno = chain_steps(&file, 1).expect("aps7166 的会话链")[0].1;
    let project = Project::open(&schema, &aps);
    let site = Site::open(&project, &file, sesno);
    let noun_of = |refno: RefNo| {
        site.set
            .element(refno)
            .element_type()
            .unwrap_or_else(|_| "?".into())
    };
    let named_joints = |named: &BTreeSet<(u32, u32)>| -> Vec<RefNo> {
        named
            .iter()
            .map(|&(word0, word1)| RefNo::new(word0, word1))
            .filter(|refno| noun_of(*refno) == "PJOI")
            .collect()
    };
    let (pjoi_hash, sctn_hash) = (e3d_attlib::db1_hash("PJOI"), e3d_attlib::db1_hash("SCTN"));
    let mut engine = ReadOnlyEngine::open_at(&file, sesno).expect("open the DESI file");
    let (mut joints, mut sections): (Vec<RefNo>, Vec<RefNo>) = (Vec::new(), Vec::new());
    for scanned in engine
        .scan_elements(ScanTier::Header)
        .expect("scan element headers")
        .filter_map(|scanned| scanned.ok())
    {
        if scanned.noun_hash == pjoi_hash {
            joints.push(scanned.refno);
        } else if scanned.noun_hash == sctn_hash {
            sections.push(scanned.refno);
        }
    }
    drop(engine);
    let mut pairs: Vec<(RefNo, RefNo)> = Vec::new();
    let mut unclaimed: Vec<RefNo> = Vec::new();
    for &joint in &joints {
        if !is_model_unit(&site.set, joint) {
            continue;
        }
        let beams: Vec<RefNo> = connection_partners(&site.set, joint, "PJOI")
            .into_iter()
            .filter(|beam| noun_of(*beam) == "SCTN" && is_model_unit(&site.set, *beam))
            .collect();
        match beams.first() {
            Some(&beam) => pairs.push((joint, beam)),
            None => unclaimed.push(joint),
        }
    }
    println!(
        "[PJOI] aps7166@{sesno}: PJOI {} 只，自成单元且有 SCTN 认领 {} 对，自成单元而没有梁认领 {} 只；SCTN {} 根",
        joints.len(),
        pairs.len(),
        unclaimed.len(),
        sections.len()
    );
    assert!(!pairs.is_empty(), "aps7166 里该有带目录正体、被 SCTN 认领的主关节（端板 `/Endplates-Column-JOINT` 那 7 只）");
    let claimed_beams: BTreeSet<(u32, u32)> = pairs.iter().map(|(_, beam)| key_of(*beam)).collect();
    let mut cut = 0usize;
    let (mut by_unit_when_c2_off, mut whole_root_when_c2_on) = (0usize, 0usize);
    let mut traces: BTreeMap<&'static str, usize> = BTreeMap::new();
    for &(joint, beam) in &pairs {
        let (Some(&beam_root), Some(&joint_root)) = (
            site.root_chain(beam).first(),
            site.root_chain(joint).first(),
        ) else {
            panic!("{joint} / {beam}：两端都该在某个生成根下");
        };
        let (facts, named) = site.hypothetical(&[joint], false, beam_root, beam);
        assert!(
            named.contains(&key_of(joint)) && named.contains(&key_of(beam)),
            "只改主关节 {joint}：它自己与被它削的柱 {beam} 都该被点名：{named:?}"
        );
        assert!(
            !facts.degraded && facts.in_regen && facts.subplan_names_implicated,
            "只改主关节 {joint}：柱 {beam} 的根 {beam_root} 在 regen 里、子计划里有这根柱：{facts:?}"
        );
        assert!(!facts.cascaded, "C2 关着：这不是 gen-model 哪条级联的事");
        let (on, _) = site.hypothetical(&[joint], true, beam_root, beam);
        by_unit_when_c2_off += usize::from(facts.hinted);
        whole_root_when_c2_on += usize::from(on.cascaded && !on.hinted);
        assert!(!(on.cascaded && on.hinted), "C2 开着、柱的根是级联目标时不许带单元级提示（GitHub #144）：{on:?}");
        let (facts, named) = site.hypothetical(&[beam], false, joint_root, joint);
        assert!(
            named.contains(&key_of(beam)) && named.contains(&key_of(joint)),
            "只改柱 {beam}：它自己与它认领的主关节 {joint} 都该被点名：{named:?}"
        );
        assert!(
            !facts.degraded && facts.in_regen && facts.subplan_names_implicated,
            "只改柱 {beam}：主关节 {joint} 的根 {joint_root} 在 regen 里、子计划里有这只主关节：{facts:?}"
        );
        let node = site.set.element(joint).owner().expect("read the owner").expect("PJOI 的属主").refno();
        assert_eq!(noun_of(node), "PNOD");
        let (_, named) = site.hypothetical(&[node], false, joint_root, joint);
        assert!(
            named.contains(&key_of(joint)) && named.contains(&key_of(beam)),
            "只改 PNOD {node}：它名下的主关节 {joint} 与被主关节削的柱 {beam} 都该被点名：{named:?}"
        );
        let trace = joint_cut_trace(&site.set, beam, joint);
        let applied = negatives_applied_on(&site.set, beam);
        *traces.entry(trace.label()).or_default() += 1;
        cut += usize::from(
            applied > 0 && matches!(trace, JointCutTrace::Applied | JointCutTrace::Unclear),
        );
    }
    println!("[PJOI] aps7166: {} 对里，柱建模时扣过负体、且这只主关节交出过刀的 {cut} 根；这只主关节在柱的账上：{traces:?}", pairs.len());
    assert!(cut > 0, "aps7166 的端板把被接的柱削短——{} 对里该有扣过主关节的刀的柱：{traces:?}", pairs.len());
    println!(
        "[PJOI] aps7166: 只改主关节的 {} 个假定窗里，C2 关着时柱的根走单元级发布（只重建点名的几件）{by_unit_when_c2_off} 个；\
         C2 开着时柱的根成了级联目标、整根重算 {whole_root_when_c2_on} 个",
        pairs.len()
    );
    let free_section = sections.iter().copied().find(|section| {
        !claimed_beams.contains(&key_of(*section))
            && is_model_unit(&site.set, *section)
            && ["JOIS", "JOIE"].iter().all(|end| {
                site.set
                    .element(*section)
                    .get_ref(end)
                    .ok()
                    .flatten()
                    .is_none_or(|joint| noun_of(joint) != "PJOI")
            })
    });
    let free_section = free_section.expect("aps7166 里该有两端都不接主关节的型钢");
    let free_root = *site.root_chain(free_section).first().expect("型钢在某个生成根下");
    let (_, named) = site.hypothetical(&[free_section], false, free_root, free_section);
    assert!(named.contains(&key_of(free_section)), "{free_section} 自己该被点名");
    assert_eq!(named_joints(&named), Vec::<RefNo>::new(), "改一根没有主关节认领的型钢 {free_section}，不该点名任何主关节：{named:?}");
    match unclaimed.first() {
        Some(&lonely) => {
            let root = *site.root_chain(lonely).first().expect("主关节在某个生成根下");
            let (_, named) = site.hypothetical(&[lonely], false, root, lonely);
            assert_eq!(named, BTreeSet::from([key_of(lonely)]), "改一只没有梁认领的主关节 {lonely}，只该点名它自己");
        }
        None => println!("[PJOI] aps7166: 没有「自成单元而没有梁认领」的主关节，4b 没走"),
    }
}

/// aps7324 的 MDS 支架里有一族这样的关节——`/MDS/FT54A~D` 那 16 根竖放角钢 `JOIE` 端的主关节 `/MDS_Joint-for-FT54`：
/// 目录件没有正体集、负体集里一把 NSCT。关节不画（不是模型单元），杆照样被它切（E3D 导出的杆逐根对过，e3d-model
/// `tests/primary_joint_frame_real.rs`）。e3d-model 的关节级联原先只从「要重建或已删除的单元」出发，这种关节进不了
#[test]
fn live_aps7324_a_joint_without_a_body_and_the_section_it_cuts_are_planned_together() {
    let aps = env_dir("AIOS_APS_PROJECT_DIR", APS_PROJECT_DIR);
    let file = aps.join("aps7324_0001");
    if !file.is_file() {
        eprintln!("skip: 语料不在本机（{}）", file.display());
        return;
    }
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let sesno = chain_steps(&file, 1).expect("aps7324 的会话链")[0].1;
    let project = Project::open(&schema, &aps);
    let site = Site::open(&project, &file, sesno);
    let noun_of = |refno: RefNo| {
        site.set
            .element(refno)
            .element_type()
            .unwrap_or_else(|_| "?".into())
    };
    let owner_of = |refno: RefNo| -> Option<RefNo> {
        site.set
            .element(refno)
            .owner()
            .ok()
            .flatten()
            .map(|owner| owner.refno())
    };
    let sctn_hash = e3d_attlib::db1_hash("SCTN");
    let mut engine = ReadOnlyEngine::open_at(&file, sesno).expect("open the DESI file");
    let sections: Vec<RefNo> = engine
        .scan_elements(ScanTier::Header)
        .expect("scan element headers")
        .filter_map(|scanned| scanned.ok())
        .filter(|scanned| scanned.noun_hash == sctn_hash)
        .map(|scanned| scanned.refno)
        .collect();
    drop(engine);
    let mut loose: Vec<(RefNo, RefNo)> = Vec::new();
    for &beam in &sections {
        if !is_model_unit(&site.set, beam) {
            continue;
        }
        for joint in connection_partners(&site.set, beam, "SCTN") {
            if matches!(noun_of(joint).as_str(), "SJOI" | "PJOI")
                && !is_model_unit(&site.set, joint)
            {
                loose.push((joint, beam));
            }
        }
    }
    let has_spre = |joint: RefNo| matches!(site.set.element(joint).get_ref("SPRE"), Ok(Some(_)));
    let cap = env_usize("AIOS_144_PAIRS_PER_CLASS", 24);
    let mut cutting: Vec<(RefNo, RefNo)> = Vec::new();
    let mut sourceless: Vec<(RefNo, RefNo)> = Vec::new();
    let mut traces: BTreeMap<&'static str, usize> = BTreeMap::new();
    for &(joint, beam) in &loose {
        if has_spre(joint) {
            if cutting.len() >= cap {
                continue;
            }
            let trace = joint_cut_trace(&site.set, beam, joint);
            *traces.entry(trace.label()).or_default() += 1;
            if trace == JointCutTrace::Applied {
                cutting.push((joint, beam));
            }
        } else if sourceless.len() < 8
            && owner_of(joint).and_then(owner_of) != Some(beam)
            && joint_cut_trace(&site.set, beam, joint) == JointCutTrace::Skipped
        {
            sourceless.push((joint, beam));
        }
    }
    println!(
        "[关节·不成单元] aps7324@{sesno}: SCTN {} 根；型钢两端不成单元、CREF 回指的关节 {} 只；带 SPRE 的在型钢账上：\
         {traces:?}；走假定窗的：给型钢出刀 {} 对，没有几何源 {} 对",
        sections.len(),
        loose.len(),
        cutting.len(),
        sourceless.len()
    );
    assert!(cutting.len() >= 16, "aps7324 里该有不成单元却给型钢出刀的关节（`/MDS/FT54A~D` 的端关节那一族，至少 16 对）：{traces:?}");
    let (mut by_unit_when_c2_off, mut whole_root_when_c2_on) = (0usize, 0usize);
    let (mut same_root, mut with_neighbour) = (0usize, 0usize);
    let mut by_noun: BTreeMap<String, usize> = BTreeMap::new();
    for &(joint, beam) in &cutting {
        *by_noun.entry(noun_of(joint)).or_default() += 1;
        let beam_root = *site
            .root_chain(beam)
            .first()
            .unwrap_or_else(|| panic!("{beam}：型钢该在某个生成根下"));
        same_root += usize::from(site.root_chain(joint).first() == Some(&beam_root));
        let (facts, named) = site.hypothetical(&[joint], false, beam_root, beam);
        assert!(named.contains(&key_of(beam)), "只改不成单元的关节 {joint}：被它切的型钢 {beam} 该被点名：{named:?}");
        if let Some(&neighbour) = sections.iter().find(|&&other| {
            other != beam
                && is_model_unit(&site.set, other)
                && site.root_chain(other).first() == Some(&beam_root)
        }) {
            with_neighbour += 1;
            let (facts, named) = site.hypothetical(&[joint, neighbour], false, beam_root, beam);
            assert!(
                named.contains(&key_of(beam)) && named.contains(&key_of(neighbour)),
                "改不成单元的关节 {joint} 与同根的另一根型钢 {neighbour}：被切的型钢 {beam} 与那一根都该被点名：{named:?}"
            );
            assert!(
                !facts.degraded && facts.in_regen && facts.subplan_names_implicated,
                "同根另有改动时，型钢 {beam} 的根 {beam_root} 的子计划里也要有这根型钢：{facts:?}"
            );
        }
        assert!(!named.contains(&key_of(joint)), "不成单元的关节 {joint} 自己没有东西可重建，不该被点名：{named:?}");
        assert!(
            !facts.degraded && facts.in_regen && facts.subplan_names_implicated,
            "只改不成单元的关节 {joint}：型钢 {beam} 的根 {beam_root} 在 regen 里、子计划里有这根型钢：{facts:?}"
        );
        assert!(!facts.cascaded, "C2 关着：这不是 gen-model 哪条级联的事");
        let (on, _) = site.hypothetical(&[joint], true, beam_root, beam);
        by_unit_when_c2_off += usize::from(facts.hinted);
        whole_root_when_c2_on += usize::from(on.cascaded && !on.hinted);
        assert!(!(on.cascaded && on.hinted), "C2 开着、型钢的根是级联目标时不许带单元级提示（GitHub #144）：{on:?}");
        let node = owner_of(joint).unwrap_or_else(|| panic!("{joint}：关节该有属主"));
        assert!(
            matches!(noun_of(node).as_str(), "PNOD" | "SNOD"),
            "{joint} 的属主 {node} 该是 PNOD / SNOD"
        );
        let (_, named) = site.hypothetical(&[node], false, beam_root, beam);
        assert!(named.contains(&key_of(beam)), "只挪节点 {node}：它名下不成单元的关节 {joint} 切的型钢 {beam} 该被点名：{named:?}");
        let (_, named) = site.hypothetical(&[beam], false, beam_root, beam);
        assert!(
            named.contains(&key_of(beam)) && !named.contains(&key_of(joint)),
            "只改型钢 {beam}：点名它自己，不点名不成单元的关节 {joint}：{named:?}"
        );
    }
    println!(
        "[关节·不成单元] aps7324: 给型钢出刀的 {} 对（{by_noun:?}；关节与型钢同根 {same_root} 对，同根另有型钢可一起改 \
         {with_neighbour} 对）假定窗都点名了型钢；只改关节的假定窗里，C2 关着时型钢的根走单元级发布 {by_unit_when_c2_off} 个；\
         C2 开着时型钢的根成了级联目标、整根重算 {whole_root_when_c2_on} 个",
        cutting.len()
    );
    for &(joint, beam) in &sourceless {
        let beam_root = *site
            .root_chain(beam)
            .first()
            .unwrap_or_else(|| panic!("{beam}：型钢该在某个生成根下"));
        let (_, named) = site.hypothetical(&[joint], false, beam_root, beam);
        assert!(!named.contains(&key_of(beam)), "没有几何源的关节 {joint} 动了，不该带出认领它的型钢 {beam}：{named:?}");
    }
    if sourceless.is_empty() {
        println!("[关节·不成单元] aps7324: 没有「没有几何源、被型钢认领」的关节，第 4 步没走");
    }
}

/// 墙上的套管 / 开孔件与照它开洞的墙（gen-model #150），ams1112 真库、假定窗。随整套跑；语料不在本机就跳过。
/// 墙建模时照名下套管的 `DESP` 开洞：`GWALL` 收 `SBFI`（e3d-model `elmodl::collect_host_cutters`）；弧墙 `WALL`
/// datum 树里的 `FIXING` 自 e3d-model #64 起按目录负体开洞（`collect_wall_fixing_negatives`——ams1112 这 190 只套管的
/// 起 e3d-model 补了一条从「要重建或已删除的单元」出发的腿（`increment::host_cutter_walls_of`，管 `GWALL`）；弧墙并入
#[test]
fn live_ams1112_a_wall_sleeve_and_the_wall_it_holes_are_planned_together() {
    let ams = env_dir("AIOS_AMS_PROJECT_DIR", AMS_PROJECT_DIR);
    let file = ams.join("ams1112_0001");
    if !file.is_file() {
        eprintln!("skip: 语料不在本机（{}）", file.display());
        return;
    }
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let sesno = chain_steps(&file, 1).expect("ams1112 的会话链")[0].1;
    let project = Project::open(&schema, &ams);
    let site = Site::open(&project, &file, sesno);
    let cap = env_usize("AIOS_150_PAIRS_PER_CLASS", 16);
    let root_of = |wall: RefNo| {
        *site
            .root_chain(wall)
            .first()
            .unwrap_or_else(|| panic!("{wall}：墙该在某个生成根下"))
    };
    for (wall_noun, part_noun) in [("WALL", "FIXING"), ("GWALL", "SBFI")] {
        let walls = elements_of_noun(&file, sesno, wall_noun);
        let (mut cutting, mut bare): (Vec<(RefNo, RefNo)>, Vec<(RefNo, RefNo)>) = (Vec::new(), Vec::new());
        for &wall in &walls {
            if !is_model_unit(&site.set, wall) {
                continue;
            }
            let (mut with_hole, mut without, mut budget) = (Vec::new(), Vec::new(), 20_000usize);
            wall_parts(&site.set, wall, part_noun, &mut with_hole, &mut without, &mut budget);
            for (parts, into) in [(with_hole, &mut cutting), (without, &mut bare)] {
                into.extend(
                    parts
                        .into_iter()
                        .filter(|part| is_model_unit(&site.set, *part))
                        .map(|part| (part, wall)),
                );
            }
        }
        assert!(!cutting.is_empty(), "ams1112 里该有照名下的 {part_noun} 开洞的 {wall_noun}");
        let (mut walked, mut with_neighbour, mut walls_cut) = (0usize, 0usize, 0usize);
        let mut checked_walls: BTreeSet<(u32, u32)> = BTreeSet::new();
        let step = (cutting.len() / cap.max(1)).max(1);
        for &(part, wall) in cutting.iter().step_by(step).take(cap) {
            let wall_root = root_of(wall);
            let (facts, named) = site.hypothetical(&[part], false, wall_root, wall);
            assert!(
                named.contains(&key_of(part)) && named.contains(&key_of(wall)),
                "只改 {wall_noun} {wall} 上的 {part_noun} {part}：件与墙都该被点名：{named:?}"
            );
            assert!(
                !facts.degraded && facts.in_regen && facts.subplan_names_implicated,
                "只改 {part_noun} {part}：墙 {wall} 的根 {wall_root} 在 regen 里、子计划里有这面墙：{facts:?}"
            );
            if let Some(&(other, _)) = cutting
                .iter()
                .find(|(other, host)| *host == wall && *other != part)
            {
                with_neighbour += 1;
                let (facts, named) = site.hypothetical(&[part, other], false, wall_root, wall);
                assert!(
                    [part, other, wall]
                        .iter()
                        .all(|refno| named.contains(&key_of(*refno))),
                    "改 {wall_noun} {wall} 上的两只 {part_noun}（{part}、{other}）：两只件与墙都该被点名：{named:?}"
                );
                assert!(
                    !facts.degraded && facts.in_regen && facts.subplan_names_implicated,
                    "改同一面墙上的两只件：墙 {wall} 的根 {wall_root} 的子计划里要有这面墙：{facts:?}"
                );
            }
            if checked_walls.len() < 3 && checked_walls.insert(key_of(wall)) {
                let cuts = negatives_applied_on(&site.set, wall);
                assert!(cuts > 0, "{wall_noun} {wall} 建模时该扣过负体（名下有带 DESP 的 {part_noun}）");
                walls_cut += 1;
            }
            walked += 1;
        }
        let mut walked_bare = 0usize;
        let step = (bare.len() / cap.max(1)).max(1);
        for &(part, wall) in bare.iter().step_by(step).take(cap) {
            let (_, named) = site.hypothetical(&[part], false, root_of(wall), wall);
            assert!(!named.contains(&key_of(wall)), "带不起 DESP 的 {part_noun} {part} 动了，不该带出 {wall_noun} {wall}：{named:?}");
            walked_bare += 1;
        }
        println!(
            "[墙上的洞] ams1112@{sesno} {wall_noun} ← {part_noun}: {wall_noun} {} 面；自成单元的 {part_noun}：墙照它开洞的 \
             {} 只、带不起 DESP 的 {} 只；假定窗走了 {walked} 对（都点名了墙；同一面墙上另有一只可一起改 {with_neighbour} \
             对；建模确认扣过负体的墙 {walls_cut} 面），带不起 DESP 的走了 {walked_bare} 只（都不拉墙）",
            walls.len(),
            cutting.len(),
            bare.len()
        );
    }
}

/// 型钢成员链上的配件 / 关节与向它取刀的型钢（gen-model #150 的同型邻居；`SNOD` 下的 `SJOI` 这一支就是 gen-model #156），
/// 自己身上（e3d-model `elmodl::member_chain_sources`）。这些件自成单元的只改一只，原先上卷到它自己为止，型钢不被
/// 2026-11-12 起 e3d-model 补了 `increment::member_chain_host_of`：
///    `APAR` 读梁的型材，标架原点落在梁线上），关节又是宿主成员链上的刀源，宿主上按它扣的孔跟着梁走——与 GENSEC
/// 「给型钢出刀」的依据取自生成这一侧（[`member_chain_cut_traces`]）：`Applied` 是这只件的刀全数扣在型钢上；`Unclear`
/// 是 NAPP 门挡下了若干把（aps7324 的 SJOI 每只交出 2 把、挡下 1 把）——有几何源，e3d-model 的门
#[test]
fn live_aps_a_section_fitting_and_the_section_it_cuts_are_planned_together() {
    let aps = env_dir("AIOS_APS_PROJECT_DIR", APS_PROJECT_DIR);
    let names = ["aps7324_0001", "aps7200_0001"];
    if let Some(missing) = names.iter().find(|name| !aps.join(name).is_file()) {
        eprintln!("skip: 语料不在本机（{}）", aps.join(missing).display());
        return;
    }
    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let project = Project::open(&schema, &aps);
    let cap = env_usize("AIOS_150_PAIRS_PER_CLASS", 16);
    let mut brought: BTreeMap<&'static str, usize> = BTreeMap::new();
    for name in names {
        let file = aps.join(name);
        let sesno = chain_steps(&file, 1).expect("会话链")[0].1;
        let site = Site::open(&project, &file, sesno);
        let sections = elements_of_noun(&file, sesno, "SCTN");
        let chains: Vec<(RefNo, Vec<(RefNo, &'static str)>)> = sections
            .iter()
            .filter(|section| is_model_unit(&site.set, **section))
            .map(|&section| (section, member_chain_units(&site.set, section)))
            .filter(|(_, units)| !units.is_empty())
            .collect();
        let root_of = |section: RefNo| {
            *site
                .root_chain(section)
                .first()
                .unwrap_or_else(|| panic!("{section}：型钢该在某个生成根下"))
        };
        let mut traces_seen: BTreeMap<(&'static str, &'static str), usize> = BTreeMap::new();
        let (mut with_neighbour, mut widened, mut bare_walked) = (0usize, 0usize, 0usize);
        let mut via_beam = 0usize;
        for kind in ["FITT", "SBFI", "SJOI"] {
            let of_kind: Vec<&(RefNo, Vec<(RefNo, &'static str)>)> = chains
                .iter()
                .filter(|(_, units)| units.iter().any(|(_, unit_kind)| *unit_kind == kind))
                .collect();
            let step = (of_kind.len() / cap.max(1)).max(1);
            for &&(section, ref units) in of_kind.iter().step_by(step).take(cap) {
                let refnos: Vec<RefNo> = units.iter().map(|(unit, _)| *unit).collect();
                let Some(traces) = member_chain_cut_traces(&site.set, section, &refnos) else {
                    continue;
                };
                let section_root = root_of(section);
                let picked = units
                    .iter()
                    .zip(&traces)
                    .filter(|((_, unit_kind), _)| *unit_kind == kind)
                    .take(2);
                for (&(unit, _), &trace) in picked {
                    *traces_seen.entry((kind, trace.label())).or_default() += 1;
                    let (facts, named) = site.hypothetical(&[unit], false, section_root, section);
                    match trace {
                        JointCutTrace::Applied | JointCutTrace::Unclear => {}
                        JointCutTrace::NoCutters => {
                            widened += usize::from(named.contains(&key_of(section)));
                            continue;
                        }
                        JointCutTrace::Skipped | JointCutTrace::BeamNotModeled => continue,
                    }
                    assert!(
                        named.contains(&key_of(unit)) && named.contains(&key_of(section)),
                        "{name}：只改型钢 {section} 成员链上的 {kind} {unit}（{}）：件与型钢都该被点名：{named:?}",
                        trace.label()
                    );
                    assert!(
                        !facts.degraded && facts.in_regen && facts.subplan_names_implicated,
                        "{name}：只改 {kind} {unit}：型钢 {section} 的根 {section_root} 在 regen 里、子计划里有这根\
                         型钢：{facts:?}"
                    );
                    *brought.entry(kind).or_default() += 1;
                    if let Some(&neighbour) = sections.iter().find(|&&other| {
                        other != section
                            && is_model_unit(&site.set, other)
                            && site.root_chain(other).first() == Some(&section_root)
                    }) {
                        with_neighbour += 1;
                        let (facts, named) = site.hypothetical(&[unit, neighbour], false, section_root, section);
                        assert!(
                            named.contains(&key_of(section)) && named.contains(&key_of(neighbour)),
                            "{name}：改 {kind} {unit} 与同根的另一根型钢 {neighbour}：向它取刀的型钢 {section} 与那一根\
                             都该被点名：{named:?}"
                        );
                        assert!(
                            !facts.degraded && facts.in_regen && facts.subplan_names_implicated,
                            "{name}：同根另有改动时，型钢 {section} 的根 {section_root} 的子计划里也要有这根型钢：\
                             {facts:?}"
                        );
                    }
                    if kind == "SJOI"
                        && let Some(&beam) = connection_partners(&site.set, unit, "SJOI").first()
                        && beam != section
                        && is_model_unit(&site.set, beam)
                        && matches!(site.set.element(beam).element_type().as_deref(), Ok("SCTN"))
                    {
                        let (facts, named) = site.hypothetical(&[beam], false, section_root, section);
                        assert!(
                            [beam, unit, section]
                                .iter()
                                .all(|refno| named.contains(&key_of(*refno))),
                            "{name}：只改被 SJOI {unit} 接着的梁 {beam}：梁、关节、挂着关节的型钢 {section} 三件都该被\
                             点名：{named:?}"
                        );
                        assert!(
                            !facts.degraded && facts.in_regen && facts.subplan_names_implicated,
                            "{name}：只改梁 {beam}：型钢 {section} 的根 {section_root} 在 regen 里、子计划里有这根\
                             型钢：{facts:?}"
                        );
                        via_beam += 1;
                    }
                }
            }
        }
        for (section, units) in chains
            .iter()
            .filter(|(_, units)| {
                units
                    .iter()
                    .all(|(unit, _)| has_no_cut_source(&site.set, *unit))
            })
            .take(cap)
        {
            let (unit, kind) = units[0];
            let (_, named) = site.hypothetical(&[unit], false, root_of(*section), *section);
            assert!(
                !named.contains(&key_of(*section)),
                "{name}：没有几何源的 {kind} {unit} 动了、型钢 {section} 名下也没有别的带源的件，不该带出它：{named:?}"
            );
            bare_walked += 1;
        }
        println!(
            "[型钢成员链] {name}@{sesno}: SCTN {} 根，成员链上有自成单元刀源的 {} 根；取样的件在型钢账上：{traces_seen:?}；\
             出刀的假定窗都点名了型钢（同根另有型钢可一起改 {with_neighbour} 对；只改被关节接着的梁、型钢也被点名 \
             {via_beam} 对）；有源却没有负体的件里带出型钢的 {widened} 只（门比建模宽）；名下一只带源的件都没有的型钢\
             走了 {bare_walked} 根（都不被点名）",
            sections.len(),
            chains.len()
        );
    }
    println!("[型钢成员链] 合计：假定窗把型钢点了名的对数 {brought:?}");
    for (kind, floor) in [("FITT", 8), ("SJOI", 8), ("SBFI", 1)] {
        assert!(
            brought.get(kind).copied().unwrap_or(0) >= floor,
            "aps7324 / aps7200 里该有给型钢出刀的 {kind}（至少 {floor} 对走过假定窗）：{brought:?}"
        );
    }
}
