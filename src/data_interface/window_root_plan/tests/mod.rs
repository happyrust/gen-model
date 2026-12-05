use super::*;

pub(super) use crate::data_interface::generation_root::GenerationRootKind;

pub(super) use aios_core::RefU64;


fn r(id: u32) -> RefnoEnum {
    RefnoEnum::from(RefU64::from_two_nums(24384, id))
}


fn root(id: u32, noun: &str, kind: GenerationRootKind) -> GenerationRoot {
    GenerationRoot {
        root: r(id),
        noun: noun.into(),
        name: format!("/N{id}"),
        kind,
    }
}


fn persisted(id: u32, noun: &str) -> PersistedRoot {
    PersistedRoot {
        refno: r(id),
        noun: noun.into(),
    }
}


fn impact(touched: &[u32]) -> WindowImpact {
    WindowImpact {
        touched: touched.iter().map(|id| r(*id)).collect(),
        closure_complete: true,
        cascade_degraded: None,
        unresolved: 0,
        candidates: 3,
        cache_stamp: 0,
        index_keys: 1000,
    }
}


fn ids(roots: &[GenerationRoot]) -> Vec<RefnoEnum> {
    roots.iter().map(|root| root.root).collect()
}


fn removed(id: u32, noun: &str, ancestors: &[u32]) -> RemovedUnit {
    RemovedUnit {
        refno: r(id),
        noun: noun.into(),
        ancestors_s: ancestors.iter().map(|id| r(*id)).collect(),
    }
}


/// 合成一条 T 端谱系 `(refno, noun)`（自下而上、不含自身）。
fn lineage(pairs: &[(u32, &str)]) -> Vec<(RefnoEnum, String)> {
    pairs
        .iter()
        .map(|(id, noun)| (r(*id), (*noun).to_string()))
        .collect()
}


/// 两态门一窗的结论（[`assert_metadata_gate_two_state`]）。
struct GateWindowOutcome {
    candidates: usize,
    metadata_only: usize,
    unread_attribute: usize,
    /// 只有戳跳了的候选（Q6 第三档，2026-09-17）。
    cache_stamp: usize,
    regen_off: usize,
    regen_on: usize,
    saved_units: usize,
    /// 开着比关着少收进祖先闭包的 refno 数——只许是少重建的单元及其祖先（契约 2）。
    closure_dropped: usize,
    changes_line: String,
}


impl GateWindowOutcome {
    fn admitted(&self) -> usize {
        self.metadata_only + self.unread_attribute + self.cache_stamp
    }
}


/// 元数据门两态门的三条契约（2026-09-08；S6 起两档合计）对**一窗**断言一遍——ams8000 单库门
/// 与 DESI 全语料门共用这一份：
///
/// 1. `regenerate_on ⊆ regenerate_off`、`regenerate_derived_on ⊆ regenerate_derived_off`，`remove` 逐字相同
///    （门只少上卷，不多不删；管身不读名字，成员只改名时 BRAN 不必重算管身）；
/// 2. 祖先闭包**只许少、不许多**，且**账本种子两态逐字相同**（候选照记 → 每个候选与它的祖先链两态都在
///    闭包里 → 候选所在的根凭证前移一个都不少收）。开着能少掉的只有「关着时被放行候选拖进计划的单元
///    及其祖先」：那是按 noun 不按属性判的**粗级联**扇出——桥架分支「子树里改了任何东西就整条重建」
///    （`cascade_cable_tray_branch`）那类——放行的候选不再触发它，那片单元就不进闭包、它们的根按两票前移
///    （core 不为这属性重画、生成器也不读它，网格不可能变）。少掉的 refno 若不是少重建单元或其祖先就红。
///    2026-09-15 全语料门在 aps250514 3→4 撞出这形状：两个 CWBRAN 只改 `HCREF`/`TCREF`（DCHC=0、不读），
///    关着时整条分支 20 个 CTRAY 重建、闭包多 42 个 refno（CTMTRL / CTSTRA / CTTEE / CTRAY），开着时一个都不重建；
///    此前写的「闭包逐字相同」在 ams8000 链上成立只是因为那条链没有这种窗。
/// 3. 两态 `regenerate` 有差 ⇒ 门放行了候选（`metadata_only + unread_attribute > 0`，省下的每一根都
///    归因到一个只改了不影响模型属性的候选）；账本守恒两态都成立；门判掉的候选在关着那一态里要么
///    上卷了、要么本来就 `no_model`（容器改名）、要么上卷失败进了 `unresolved`，所以 `no_model` 只会多、
///    多出来的不超过放行数；`unchanged` 两态逐字相同。
fn assert_metadata_gate_two_state(
    label: &str,
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    window: &e3d_model::increment::WindowDiff,
) -> GateWindowOutcome {
    let off = plan_update(base, target, window);
    let on = plan_update_with(
        base,
        target,
        window,
        PlanLimits::default(),
        change_metadata_tier,
    );
    // 1. 只少上卷，不多、不删。
    assert!(
        on.regenerate.is_subset(&off.regenerate),
        "{label}: 门开着不许多算：{:?}",
        on.regenerate
            .difference(&off.regenerate)
            .collect::<Vec<_>>()
    );
    assert_eq!(on.remove, off.remove, "{label}: remove 不受门影响");
    // 派生容器（BRAN 名下的隐式管身）同样只许少不许多：一个成员只改了 NAME，关着时
    // 上卷路过 BRAN 把它记进派生集、整链重算管身；开着时那个候选根本不上卷，BRAN 也就
    // 不进派生集——管身不读名字，少算的这一链是对的（ams8000 304→305 实测就是这形状）。
    assert!(
        on.regenerate_derived.is_subset(&off.regenerate_derived),
        "{label}: 门开着不许多算派生容器：{:?}",
        on.regenerate_derived
            .difference(&off.regenerate_derived)
            .collect::<Vec<_>>()
    );
    // 2. 闭包只许少不许多；账本种子逐字相同；少掉的只能是少重建的单元及其祖先（粗级联的扇出）。
    let closure_on = on.affected_closure(base, target);
    let closure_off = off.affected_closure(base, target);
    assert!(
        closure_on.refnos.is_subset(&closure_off.refnos),
        "{label}: 门开着不许多收祖先闭包：{:?}",
        closure_on
            .refnos
            .difference(&closure_off.refnos)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        closure_on.unreadable.len(),
        closure_off.unreadable.len(),
        "{label}"
    );
    let ledger_seeds = |plan: &UpdatePlan| -> BTreeSet<(u32, u32)> {
        plan.ledger
            .entries()
            .iter()
            .map(|entry| (entry.refno.word0, entry.refno.word1))
            .collect()
    };
    assert_eq!(
        ledger_seeds(&on),
        ledger_seeds(&off),
        "{label}: 账本照记——两态的闭包种子必须逐字相同"
    );
    let closure_dropped: BTreeSet<(u32, u32)> = closure_off
        .refnos
        .difference(&closure_on.refnos)
        .copied()
        .collect();
    if !closure_dropped.is_empty() {
        let dropped_units: BTreeSet<(u32, u32)> = off
            .regenerate
            .difference(&on.regenerate)
            .chain(off.regenerate_derived.difference(&on.regenerate_derived))
            .copied()
            .collect();
        assert!(
            !dropped_units.is_empty(),
            "{label}: 闭包少了 {} 个 refno 却没有少重建任何单元：{closure_dropped:?}",
            closure_dropped.len()
        );
        let mut allowed: BTreeSet<(u32, u32)> = dropped_units.clone();
        for unit in &dropped_units {
            let refno = RefNo::new(unit.0, unit.1);
            for set in [target, base] {
                let chain = owner_chain_in_set(set, refno)
                    .unwrap_or_else(|error| panic!("{label}: 少重建单元的属主链读挂：{error}"));
                allowed.extend(chain.iter().map(|ancestor| {
                    let ancestor = refno_to_e3d(*ancestor);
                    (ancestor.word0, ancestor.word1)
                }));
            }
        }
        let stray: Vec<_> = closure_dropped.difference(&allowed).collect();
        assert!(
            stray.is_empty(),
            "{label}: 闭包少掉的 refno 必须全是少重建的单元或其祖先（放行候选本来会级联到的那片），\
             这些不是：{stray:?}"
        );
    }
    // 3. 账本守恒；no_model 只多不少；有差 ⇒ 有放行。
    on.accounts_for()
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    off.accounts_for()
        .unwrap_or_else(|error| panic!("{label}: {error}"));
    assert_eq!(
        off.report.metadata_only + off.report.unread_attribute + off.report.cache_stamp,
        0,
        "{label}: 关着的那一态没有门"
    );
    let admitted = on.report.metadata_only + on.report.unread_attribute + on.report.cache_stamp;
    let saved = off.regenerate.len() - on.regenerate.len()
        + (off.regenerate_derived.len() - on.regenerate_derived.len());
    let (no_model_on, no_model_off) = (
        on.report.no_model.values().sum::<usize>(),
        off.report.no_model.values().sum::<usize>(),
    );
    assert_eq!(on.report.unchanged, off.report.unchanged, "{label}");
    assert!(
        no_model_on >= no_model_off && no_model_on - no_model_off <= admitted,
        "{label}: no_model on={no_model_on} off={no_model_off} metadata_only={} unread_attribute={} cache_stamp={}",
        on.report.metadata_only,
        on.report.unread_attribute,
        on.report.cache_stamp
    );
    if saved > 0 {
        assert!(
            admitted > 0,
            "{label}: regen 少了 {saved} 个单元却没有任何候选被门放行"
        );
    }
    if !closure_dropped.is_empty() {
        assert!(
            admitted > 0 && saved > 0,
            "{label}: 闭包少收了 {} 个 refno 却没有放行任何候选 / 没有少重建任何单元",
            closure_dropped.len()
        );
    }
    GateWindowOutcome {
        candidates: on.report.candidates,
        metadata_only: on.report.metadata_only,
        unread_attribute: on.report.unread_attribute,
        cache_stamp: on.report.cache_stamp,
        regen_off: off.regenerate.len(),
        regen_on: on.regenerate.len(),
        saved_units: saved,
        closure_dropped: closure_dropped.len(),
        changes_line: on.report.changes_line(),
    }
}


/// 语料里一个 DCHC=0 属性名的变化频次（S6 验收要的那张表的一行）。
#[derive(Default)]
struct DchcZeroTally {
    /// 这个名字在多少个 Modified 候选上变了（L2 差分说值不同）。
    changes: usize,
    /// 其中候选整体被门放行的次数（只改了不影响模型的属性、无结构变化）。
    admitted: usize,
    /// 生成器读它（读取集合那一票把它挡住）。
    read_by_generator: bool,
    /// 老名单（NAME / DESC / PURP / FUNC / LCHKDA）。
    curated: bool,
}


/// 逐个 Modified 候选做 L2 差分，把每个变了的 DCHC=0 属性名记进 `tally`；返回
/// `(做了差分的候选数, 门放行的候选数)`。
fn tally_dchc_zero_attribute_changes(
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    window: &e3d_model::increment::WindowDiff,
    tally: &mut BTreeMap<String, DchcZeroTally>,
) -> (usize, usize) {
    use e3d_io::index::IndexCandidate;

    use crate::data_interface::model_impact::{
        attribute_is_curated_metadata, generation_reads_attribute, raw_dchc_code,
    };

    let (mut diffed, mut admitted) = (0usize, 0usize);
    for candidate in &window.diff.changes {
        let IndexCandidate::Modified { refno, .. } = candidate else {
            continue;
        };
        let Ok(diff) = e3d_model::diff_element(base, target, *refno) else {
            continue;
        };
        if diff.is_unchanged() {
            continue;
        }
        diffed += 1;
        let tier = change_metadata_tier(&diff);
        if tier.is_some() {
            admitted += 1;
        }
        for name in &diff.attributes {
            if raw_dchc_code(name) != Some(0) {
                continue;
            }
            let row = tally.entry(name.clone()).or_default();
            row.changes += 1;
            if tier.is_some() {
                row.admitted += 1;
            }
            row.read_by_generator = generation_reads_attribute(name);
            row.curated = attribute_is_curated_metadata(name);
        }
    }
    (diffed, admitted)
}


/// 频次表渲染成 Markdown：按变化次数降序，读取集合里的与老名单的各标一列。
fn dchc_zero_frequency_table(tally: &BTreeMap<String, DchcZeroTally>) -> String {
    let mut rows: Vec<(&String, &DchcZeroTally)> = tally.iter().collect();
    rows.sort_by(|a, b| b.1.changes.cmp(&a.1.changes).then_with(|| a.0.cmp(b.0)));
    let mut out = String::from(
        "| 属性 | 变化次数（Modified 候选） | 候选被门放行 | 生成器读它 | 老名单 |\n|---|---:|---:|:-:|:-:|\n",
    );
    for (name, row) in rows {
        out.push_str(&format!(
            "| `{name}` | {} | {} | {} | {} |\n",
            row.changes,
            row.admitted,
            if row.read_by_generator { "是" } else { "" },
            if row.curated { "是" } else { "" },
        ));
    }
    out
}


/// 真库门共用的那一段：在 `file` 的 S / T 两端各钉一个 `DbSet`，跑一遍 `collect` + 分桶，回
/// `(sources, 计划)`。`roots_S` 取 base 端枚举（S 时刻每个根都已发布）。
fn live_window_plan(
    file: &std::path::Path,
    base_sesno: u32,
    target_sesno: u32,
) -> (WindowRootSources, WindowRootPlan) {
    use e3d_io::db_element::{DbFilePin, template_file_for};

    use crate::data_interface::direct_store::DirectSchema;
    use crate::data_interface::generation_root::resolve_delivery_unit_types;

    let schema = DirectSchema::open_from_env().expect("E3D template directory");
    let open = |sesno: u32| -> Arc<DbSet> {
        let set = Arc::new(
            DbSet::with_attlib_file(schema.template_dir().join("attlib.dat")).expect("attlib"),
        );
        set.add_db(DbFilePin {
            file: file.to_path_buf(),
            template: template_file_for(schema.template_dir(), "DESI").expect("DESI template"),
            db_type: Some("DESI".into()),
            sesno: Some(sesno),
        })
        .expect("pin DESI");
        set
    };
    let unit_types = resolve_delivery_unit_types(&[]);
    let (base, target) = (open(base_sesno), open(target_sesno));
    let sources = WindowRootSources::collect(
        file,
        base_sesno,
        target_sesno,
        &base,
        &target,
        &unit_types,
        &[],
    )
    .unwrap_or_else(|error| panic!("collect {base_sesno}→{target_sesno}: {error:#}"));
    let roots_s = sources.roots_s.clone();
    let impact = sources.impact(&roots_s);
    let plan = plan_window_roots(&sources.roots_t, &roots_s, &impact);
    (sources, plan)
}


// ───────────────────── S8：`CACHID` 一致性普查（探针，只作结论、不接线） ─────────────────────

/// 一个候选上 `CACHID` 的状态（S8 探针的第一维）。四态而不是「变 / 不变」两态：core 3.1 的图形缓存路
/// 只认 `CACHID`（取证文档 §4.4），但运行库 1878 个 noun 里只有 204 个带它，带了也未必有人写过——
/// 「不变」得先分清是「没这个属性」「从没写过（还是 0）」还是「有值但这一窗没动」，oracle 的分母才是对的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CachidState {
    /// 两端值不同（`CACHID` 在 L2 差分的 `attributes` 里）。
    Changed,
    /// noun 带 `CACHID`、至少一端非 0 / unset、两端相同。
    UnchangedSet,
    /// noun 带 `CACHID`、两端都是 0 / unset——从没被写过。
    UnchangedUnset,
    /// noun 的模板里根本没有 `CACHID`（`DbElementError::UnknownAttribute`）。
    Absent,
}


impl CachidState {
    const ALL: [CachidState; 4] = [
        CachidState::Changed,
        CachidState::UnchangedSet,
        CachidState::UnchangedUnset,
        CachidState::Absent,
    ];

    fn label(self) -> &'static str {
        match self {
            CachidState::Changed => "CACHID 变",
            CachidState::UnchangedSet => "有值未变",
            CachidState::UnchangedUnset => "0 / unset 未变",
            CachidState::Absent => "noun 无 CACHID",
        }
    }

    fn index(self) -> usize {
        CachidState::ALL
            .iter()
            .position(|state| *state == self)
            .expect("state in ALL")
    }

    /// noun 带 `CACHID`。
    fn carries(self) -> bool {
        self != CachidState::Absent
    }

    /// `CACHID` 被写过（任一端非 0 / unset）——「有人在维护它」的分母。
    fn maintained(self) -> bool {
        matches!(self, CachidState::Changed | CachidState::UnchangedSet)
    }
}


/// 候选除 `CACHID` 之外改了什么（第二维）：按 core 字典类别取「最重」的一档，先结构后属性——
/// 一个候选同时改了 `NAME`（0）与 `POS`（3）记 `Dchc3`，同时改了 `POS` 与 `HEIG`（4）记 `Dchc4`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ProbeChangeClass {
    /// 换类型 / 改挂（core `dealWithChangeType` / `elementIncluded`：删了重建）。
    TypeOrOwner,
    /// 至少一个变更属性 DCHC = 4（core `REPELE` / `SEGREP` 重建）。
    Dchc4,
    /// 没有 4，至少一个 DCHC = 1 / 2（core 升成类别 4 后 `EVALCD` 自身；只有 `INTUBE` 落到前一元件）。
    Dchc12,
    /// 没有 4 / 1 / 2，至少一个 DCHC = 3（`POS` / `ORI` / `BFORI`：core 只改段矩阵）。
    Dchc3,
    /// 没有 DCHC ≠ 0 的，至少一个字典没收的名字（UDA / 伪属性：core `IDCHNG` 读不到 → 类别 0）。
    NonDictionary,
    /// 变的属性全是 DCHC = 0（core 交互路不动）。
    DchcZeroOnly,
    /// 只有成员表变了（属主身上的 `ATT_MEMB`），属性一个没变。
    MembersOnly,
    /// 除 `CACHID` 之外一个字没变——写 `CACHID` 的那一方单独动了它。
    CachidOnly,
    /// 记录字节变了但指不出哪一项。
    Opaque,
}


impl ProbeChangeClass {
    const ALL: [ProbeChangeClass; 9] = [
        ProbeChangeClass::TypeOrOwner,
        ProbeChangeClass::Dchc4,
        ProbeChangeClass::Dchc12,
        ProbeChangeClass::Dchc3,
        ProbeChangeClass::NonDictionary,
        ProbeChangeClass::DchcZeroOnly,
        ProbeChangeClass::MembersOnly,
        ProbeChangeClass::CachidOnly,
        ProbeChangeClass::Opaque,
    ];

    fn label(self) -> &'static str {
        match self {
            ProbeChangeClass::TypeOrOwner => "换类型 / 改挂",
            ProbeChangeClass::Dchc4 => "含 DCHC=4",
            ProbeChangeClass::Dchc12 => "含 DCHC=1/2（无 4）",
            ProbeChangeClass::Dchc3 => "含 DCHC=3（无 4/1/2）",
            ProbeChangeClass::NonDictionary => "含字典外名字（无 DCHC≠0）",
            ProbeChangeClass::DchcZeroOnly => "只 DCHC=0",
            ProbeChangeClass::MembersOnly => "只成员表",
            ProbeChangeClass::CachidOnly => "只 CACHID",
            ProbeChangeClass::Opaque => "opaque",
        }
    }

    /// core 交互路会为这一类重画 / 改矩阵（字典类别 ≠ 0 或结构变化）——「有 DCHC≠0 属性变」那一侧。
    fn core_redraws(self) -> bool {
        matches!(
            self,
            ProbeChangeClass::TypeOrOwner
                | ProbeChangeClass::Dchc4
                | ProbeChangeClass::Dchc12
                | ProbeChangeClass::Dchc3
        )
    }

    /// 除 `CACHID` 之外确有改动、但 core 交互路不重画（类别 0 / 字典外 / 只动成员表）。
    fn core_silent(self) -> bool {
        matches!(
            self,
            ProbeChangeClass::DchcZeroOnly
                | ProbeChangeClass::NonDictionary
                | ProbeChangeClass::MembersOnly
        )
    }
}


/// 我方三档（第三维）：[`change_metadata_tier`] 放行 = skip；`is_placement_only` 且 [`rigid_anchor`] 判刚 =
/// transform；其余 regen。按候选判，不问开关（`model_transform_cheap_path` 关着时 transform 候选在生产里
/// 也走 regen——这里量的是分类器，不是执行物）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ProbeVerdict {
    Skip,
    Transform,
    Regen,
}


impl ProbeVerdict {
    const ALL: [ProbeVerdict; 3] = [
        ProbeVerdict::Skip,
        ProbeVerdict::Transform,
        ProbeVerdict::Regen,
    ];

    fn label(self) -> &'static str {
        match self {
            ProbeVerdict::Skip => "skip",
            ProbeVerdict::Transform => "transform",
            ProbeVerdict::Regen => "regen",
        }
    }
}


/// 「只 CACHID」的候选，它的 `CACHID` 跳动能不能用同一窗里**子树内**别的变化解释。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CachidOnlyCause {
    /// 同窗有真变了 / 新建 / 删除的元素以它为严格祖先——写方把子树的图形版本记在了它身上。
    SubtreeChanged,
    /// 子树里一个都没变——变化来自子树之外（被引用的目录 / 相连的元素 / 应用自己重估）。
    NothingBelow,
    /// 这一窗变的元素太多，没算祖先链。
    Unjudged,
}


/// 语料里一个 noun 上 `CACHID` 的账（取证文档 §4.4 的开放问题：哪些 noun 上真有值、值的形状）。
#[derive(Default)]
struct CachidNounTally {
    /// 真变了的 Modified 候选里 noun 带 `CACHID` 的个数。
    carrying: usize,
    /// 其中 `CACHID` 被写过（任一端非 0 / unset）的。
    maintained: usize,
    /// 其中 `CACHID` 变了的。
    changed: usize,
    /// 其中只有 `CACHID` 变了的。
    cachid_only: usize,
    /// 只 `CACHID` 且子树内同窗有变的。
    cachid_only_explained: usize,
    /// `CACHID` 变了且 core 会重画（类别 ≠ 0 / 结构变化）的。
    changed_core_redraws: usize,
    /// `CACHID` 变了但除它之外 core 不重画（只 DCHC=0 / 字典外 / 成员表）的。
    changed_core_silent: usize,
    /// `CACHID` 有值却**没**变、而 core 会重画的（oracle 的反例）。
    unchanged_core_redraws: usize,
    /// 值变化（`前 → 后`）的频次。
    transitions: BTreeMap<String, usize>,
}


/// 一个真变了的 Modified 候选在三维上的落点（一窗先收齐，再定「只 CACHID」的成因）。
struct ProbeRow {
    refno: RefNo,
    noun: String,
    state: CachidState,
    class: ProbeChangeClass,
    verdict: ProbeVerdict,
    /// 忽略 `CACHID` 再判一次的结果（只在 `CACHID` 变了且不是「只 CACHID」时有）。
    verdict_sans_cachid: Option<ProbeVerdict>,
    /// `CACHID` 变了：`前 → 后`。
    transition: Option<String>,
    /// 除 `CACHID` 之外变了的属性名。
    other_names: Vec<String>,
    members_changed: bool,
}


/// `CACHID` 的值渲染成一段短文本。它在运行库里是 `WORD` 型、没有反哈希文本——原始字就是那个计数，按整数印。
fn render_cachid(value: &Option<e3d_io::record::descriptor::DescriptorValue>) -> String {
    use e3d_io::record::descriptor::DescriptorValue;
    match value {
        None | Some(DescriptorValue::Unset) => "unset".to_string(),
        Some(DescriptorValue::Text(text)) => format!("{text:?}"),
        Some(DescriptorValue::Word {
            text: Some(text), ..
        }) => format!("{text:?}"),
        Some(DescriptorValue::Word { raw, text: None }) => raw.to_string(),
        Some(DescriptorValue::Int(int)) => int.to_string(),
        Some(other) => format!("{other:?}"),
    }
}


/// `CACHID` 的值当数看（"1" 是计数还是旗标，要看相邻两值差多少）。
fn cachid_number(value: &Option<e3d_io::record::descriptor::DescriptorValue>) -> Option<i64> {
    use e3d_io::record::descriptor::DescriptorValue;
    match value {
        Some(DescriptorValue::Int(int)) => Some(i64::from(*int)),
        Some(DescriptorValue::Word { raw, text: None }) => Some(i64::from(*raw)),
        Some(DescriptorValue::Text(text))
        | Some(DescriptorValue::Word {
            text: Some(text), ..
        }) => text.trim().parse().ok(),
        _ => None,
    }
}


/// 「没写过」：unset、`WORD` 0、空串、整数 0——`CACHID` 是 `WORD` 型计数，0 就是初值。
fn cachid_is_blank(value: &Option<e3d_io::record::descriptor::DescriptorValue>) -> bool {
    use e3d_io::record::descriptor::DescriptorValue;
    match value {
        None | Some(DescriptorValue::Unset) => true,
        Some(DescriptorValue::Word { raw: 0, text: None }) => true,
        Some(DescriptorValue::Text(text)) => text.trim().is_empty(),
        Some(DescriptorValue::Int(0)) => true,
        _ => false,
    }
}


/// 一次 `CACHID` 值变化的形状。
fn cachid_transition_shape(
    before: &Option<e3d_io::record::descriptor::DescriptorValue>,
    after: &Option<e3d_io::record::descriptor::DescriptorValue>,
) -> &'static str {
    match (cachid_number(before), cachid_number(after)) {
        (_, Some(_)) if cachid_is_blank(before) => "0 / unset → 数字",
        (Some(a), Some(b)) if b == a + 1 => "数字 → 数字+1",
        (Some(a), Some(b)) if b > a => "数字 → 更大（非 +1）",
        (Some(a), Some(b)) if b < a => "数字 → 更小",
        (Some(_), Some(_)) => "数字 → 同值（存储形态变）",
        (Some(_), _) if cachid_is_blank(after) => "数字 → 0 / unset",
        _ => "其它（非数字）",
    }
}


/// 候选除 `CACHID` 之外改了什么——见 [`ProbeChangeClass`] 的判序。
fn probe_change_class(diff: &ElementDiff, cachid_changed: bool) -> ProbeChangeClass {
    use crate::data_interface::model_impact::raw_dchc_code;

    if diff.type_changed.is_some() || diff.owner_changed.is_some() {
        return ProbeChangeClass::TypeOrOwner;
    }
    let codes: Vec<Option<i32>> = diff
        .attributes
        .iter()
        .filter(|name| name.as_str() != "CACHID")
        .map(|name| raw_dchc_code(name))
        .collect();
    if !codes.is_empty() {
        if codes.contains(&Some(4)) {
            return ProbeChangeClass::Dchc4;
        }
        if codes.contains(&Some(1)) || codes.contains(&Some(2)) {
            return ProbeChangeClass::Dchc12;
        }
        if codes.contains(&Some(3)) {
            return ProbeChangeClass::Dchc3;
        }
        if codes.contains(&None) {
            return ProbeChangeClass::NonDictionary;
        }
        return ProbeChangeClass::DchcZeroOnly;
    }
    if diff.members.is_some() {
        return ProbeChangeClass::MembersOnly;
    }
    if cachid_changed {
        return ProbeChangeClass::CachidOnly;
    }
    ProbeChangeClass::Opaque
}


/// 我方对一个候选的判定；`Some(reason)` = 位姿候选被锚点排除（或算不出）而落 regen 的原因。
fn probe_verdict(
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    refno: RefNo,
    diff: &ElementDiff,
) -> (ProbeVerdict, Option<String>) {
    if change_metadata_tier(diff).is_some() {
        return (ProbeVerdict::Skip, None);
    }
    if !diff.is_placement_only() {
        return (ProbeVerdict::Regen, None);
    }
    let chain = match owner_chain_in_set(target, refno) {
        Ok(chain) => chain,
        Err(error) => return (ProbeVerdict::Regen, Some(format!("owner chain: {error}"))),
    };
    match rigid_anchor(base, target, refno, &chain) {
        Ok(CandidateKind::Anchor { rigid: Ok(()), .. }) => (ProbeVerdict::Transform, None),
        Ok(CandidateKind::Anchor {
            rigid: Err(reason), ..
        }) => (ProbeVerdict::Regen, Some(reason)),
        Ok(CandidateKind::Other(reason) | CandidateKind::NoModel(reason)) => {
            (ProbeVerdict::Regen, Some(reason))
        }
        Err(error) => (ProbeVerdict::Regen, Some(error.to_string())),
    }
}


/// 三维交叉表的一格：`(类别, 判定)` 行上 `CACHID` 四态各多少。
type ProbeCell = [usize; 4];


fn cell_total(cell: &ProbeCell) -> usize {
    cell.iter().sum()
}


fn cell_carrying(cell: &ProbeCell) -> usize {
    cell_total(cell) - cell[CachidState::Absent.index()]
}


fn cell_maintained(cell: &ProbeCell) -> usize {
    cell[CachidState::Changed.index()] + cell[CachidState::UnchangedSet.index()]
}


fn cell_changed(cell: &ProbeCell) -> usize {
    cell[CachidState::Changed.index()]
}


/// `n / d` 渲染成百分比；分母 0 给 `—`。
fn percent(n: usize, d: usize) -> String {
    if d == 0 {
        "—".to_string()
    } else {
        format!("{:.1}%", n as f64 * 100.0 / d as f64)
    }
}


/// 三维交叉表渲染成 Markdown：每行 `(类别, 判定)`，列是 `CACHID` 四态 + 合计 + 「带 CACHID 者里变的占比」+
/// 「有值者里变的占比」；每个类别之后一行小计。
fn cachid_cross_table(cells: &BTreeMap<(ProbeChangeClass, ProbeVerdict), ProbeCell>) -> String {
    let mut out = String::from("| 变更类别（除 CACHID） | 我方判定 |");
    for state in CachidState::ALL {
        out.push_str(&format!(" {} |", state.label()));
    }
    out.push_str(" 合计 | 带 CACHID 者里变的占比 | 有值者里变的占比 |\n|---|---|");
    for _ in CachidState::ALL {
        out.push_str("---:|");
    }
    out.push_str("---:|---:|---:|\n");
    let row = |label_class: &str, label_verdict: &str, cell: &ProbeCell| -> String {
        let mut line = format!("| {label_class} | {label_verdict} |");
        for value in cell {
            line.push_str(&format!(" {value} |"));
        }
        line.push_str(&format!(
            " {} | {} | {} |\n",
            cell_total(cell),
            percent(cell_changed(cell), cell_carrying(cell)),
            percent(cell_changed(cell), cell_maintained(cell))
        ));
        line
    };
    for class in ProbeChangeClass::ALL {
        let mut subtotal: ProbeCell = [0; 4];
        let mut any = false;
        for verdict in ProbeVerdict::ALL {
            let Some(cell) = cells.get(&(class, verdict)) else {
                continue;
            };
            any = true;
            for (slot, value) in subtotal.iter_mut().zip(cell) {
                *slot += value;
            }
            out.push_str(&row(class.label(), verdict.label(), cell));
        }
        if any {
            out.push_str(&row(
                &format!("**{}**", class.label()),
                "**小计**",
                &subtotal,
            ));
        }
    }
    out
}


/// 「属性名 × `CACHID` 四态」表（只统计某一类候选，免得被同候选上更重的属性混淆）。
fn attribute_state_table(rows: &BTreeMap<String, ProbeCell>, limit: usize) -> String {
    let mut out = String::from(
        "| 属性 | 候选数 | CACHID 变 | 有值未变 | 0 / unset 未变 | noun 无 CACHID | 有值者里变的占比 |\n|---|---:|---:|---:|---:|---:|---:|\n",
    );
    let mut sorted: Vec<(&String, &ProbeCell)> = rows.iter().collect();
    sorted.sort_by(|a, b| {
        cell_total(b.1)
            .cmp(&cell_total(a.1))
            .then_with(|| a.0.cmp(b.0))
    });
    for (name, cell) in sorted.iter().take(limit) {
        out.push_str(&format!(
            "| `{name}` | {} | {} | {} | {} | {} | {} |\n",
            cell_total(cell),
            cell[CachidState::Changed.index()],
            cell[CachidState::UnchangedSet.index()],
            cell[CachidState::UnchangedUnset.index()],
            cell[CachidState::Absent.index()],
            percent(cell_changed(cell), cell_maintained(cell))
        ));
    }
    if sorted.len() > limit {
        out.push_str(&format!(
            "| …（另 {} 个名字略） | | | | | | |\n",
            sorted.len() - limit
        ));
    }
    out
}


// ───────────────────── S4：刚体前移两态对拍（探针：合格锚点必须相等，被排除的锚点看排除有没有内容） ─────────────────────

/// 一件生成物身上拿来对拍的量（与 e3d-model `tests/increment_real.rs` 的 `Invariants` 同一口径）：
/// 不比网格顶点，比体积 / 三角数 / 亏格 / 包围盒 / 世界矩阵——既钉得住几何，又不被无害的重排绊倒。
#[derive(Debug, Clone)]
struct ParityInvariants {
    noun: String,
    volume: f64,
    aabb_min: [f64; 3],
    aabb_max: [f64; 3],
    triangles: usize,
    genus: i32,
    world: [[f64; 3]; 4],
}


/// 容差：旋转分量按绝对 1e-6，平移 / 包围盒 / 体积按相对 1e-6（`Δ = W_T·W_S⁻¹` 再左乘 `W_S` 只剩浮点末位）。
fn parity_close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * a.abs().max(b.abs()).max(1.0)
}


fn parity_triple_close(a: &[f64; 3], b: &[f64; 3]) -> bool {
    a.iter().zip(b).all(|(x, y)| parity_close(*x, *y))
}


impl ParityInvariants {
    /// `delta = Some(Δ)`：这件在锚点子树里，先左乘 `Δ`（Δ 前移那一态）再取量；`None` 原样取量。
    fn of(generated: &e3d_model::GeneratedElement, delta: Option<glam::DMat4>) -> Self {
        let (mesh, world) = match delta {
            Some(delta) => (
                e3d_model::TriMesh::from_manifold(
                    &generated
                        .solid
                        .transform(&e3d_model::transform::dmat4_to_affine4x3(delta)),
                ),
                delta * generated.world,
            ),
            None => (
                e3d_model::TriMesh::from_manifold(&generated.solid),
                generated.world,
            ),
        };
        let (aabb_min, aabb_max) = mesh.aabb().unwrap_or(([0.0; 3], [0.0; 3]));
        Self {
            noun: generated.noun.clone(),
            // 体积 / 亏格是刚体不变量，直接取原件的。
            volume: generated.solid.volume(),
            aabb_min,
            aabb_max,
            triangles: mesh.triangle_count(),
            genus: generated.solid.genus(),
            world: [
                world.x_axis.truncate().to_array(),
                world.y_axis.truncate().to_array(),
                world.z_axis.truncate().to_array(),
                world.w_axis.truncate().to_array(),
            ],
        }
    }

    /// 哪几个量不一致（空 = 一致）。
    fn differences(&self, other: &Self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.noun != other.noun {
            out.push("noun");
        }
        if self.triangles != other.triangles {
            out.push("triangles");
        }
        if self.genus != other.genus {
            out.push("genus");
        }
        if !parity_close(self.volume, other.volume) {
            out.push("volume");
        }
        if !parity_triple_close(&self.aabb_min, &other.aabb_min)
            || !parity_triple_close(&self.aabb_max, &other.aabb_max)
        {
            out.push("aabb");
        }
        if !self
            .world
            .iter()
            .zip(&other.world)
            .all(|(a, b)| parity_triple_close(a, b))
        {
            out.push("world");
        }
        out
    }
}


/// 把 [`rigid_anchor`] 的判决折成一个类别名（排除的原因文本是 `anchor_*_exclusion` 写死的）。
fn rigid_exclusion_category(rigid: &Result<(), String>) -> &'static str {
    let Err(reason) = rigid else {
        return "rigid（合格锚点）";
    };
    if reason.contains("cable tray piece") {
        "桥架件（位姿是伪属性）"
    } else if reason.contains("placement-derived") {
        "P23 摆放派生 noun"
    } else if reason.contains("negative geometry") {
        "负体（属主 CSG 消费）"
    } else if reason.contains("profile/path data") {
        "剖面 / 路径数据"
    } else if reason.contains("geometry-set member") {
        "几何集成员"
    } else if reason.contains("consumes its members") {
        "非单元挂在消费成员的属主下"
    } else if reason.contains("inside CWBRAN") {
        "CWBRAN 子树"
    } else if reason.contains("point/loop container") {
        "点 / 环容器之下"
    } else if reason.contains("structural member") {
        "规则 M 结构件之下"
    } else if reason.contains("route container") {
        "路由容器之内"
    } else if reason.contains("host cutter owner") {
        "宿主墙上的刀（09-30）"
    } else if reason.contains("implicit datum frame") {
        "WALL datum 现算标架（09-30）"
    } else if reason.contains("structural connection") {
        "跨锚点边界的结构连接（09-30）"
    } else if reason.contains("not vetted") {
        "子树过大未审（09-30）"
    } else {
        "其它（世界矩阵 / 属主链算不出）"
    }
}


/// 这一类的锚点**自己没有挂在自己 refno 上的记录**——负体、开孔与其它挂在消费成员的属主下的非单元、剖面 / 路径数据、
/// 几何集成员（[`anchor_noun_exclusion`] / [`anchor_owner_exclusion`] 那几条「被属主消费的几何」）：它的挪位只能从**属主**
/// 的记录上看出来，锚点子树里由 Δ 前移的记录数（`moved`）恒为 0。两态相等时不该读成「无判别力」（那句像是样本没挑好），
/// 而是「属主不变量未变」：体积 / 三角数 / 亏格 / 包围盒 / 世界矩阵 / noun 六个量看不见这一挪——db8000 609→610 NBOX 在 BOX
/// 体内平移 200 mm 报相等，可两端 BOX 体积都是 1e9 − 300²×1000、亏格 1，生成器早就扣了；再挪到孔越出 +E 面（614→615）
/// 才在属主链 BOX 上判出 triangles / genus / volume 不等。它分不清「属主没消费它」与「不变量看不见这一挪」，所以照旧
/// **不算**有判别力的样本；要坐实排除，挑会改属主体积 / 亏格 / 包围盒的挪法（越出体外、通孔变盲孔）。
fn category_consumed_by_owner(category: &str) -> bool {
    matches!(
        category,
        "负体（属主 CSG 消费）"
            | "非单元挂在消费成员的属主下"
            | "剖面 / 路径数据"
            | "几何集成员"
    )
}


/// 一个样本两态对拍的结果。
#[derive(Debug)]
enum ParityOutcome {
    /// 两态逐件一致。`moved == 0` 时锚点子树里没有任何生成物——对合格锚点这一样本没有判别力。`tubes` = 根里隐式管身的记录数
    /// （路由容器那条排除的内容全在管身上，没有管身的分支上它天然保守）。
    Equal {
        elements: usize,
        moved: usize,
        tubes: usize,
    },
    /// 两态不一致，按不一致的记录在哪儿分四处：`inside` = Δ 前移会挪、T 端却长得不一样；`owner_chain` = 锚点祖先
    /// （消费它的属主）的记录变了；`induced` = 根里别处、但这一窗**没有**直接改过的元素变了（是锚点挪位引起的，如相邻管段 /
    /// 邻件）；`dirty` = 根里别处、且这一窗自己也改过的元素变了（样本不干净）。只在一态出现的记录按同一规则归进 `induced` / `dirty`。
    Differs {
        elements: usize,
        moved: usize,
        tubes: usize,
        inside: Vec<String>,
        owner_chain: Vec<String>,
        induced: Vec<String>,
        dirty: usize,
    },
    /// 锚点上下都找不到生成根。
    NoRoot,
    /// 任一端生成失败。
    GenerationError(String),
}


impl ParityOutcome {
    fn is_equal(&self) -> bool {
        matches!(self, ParityOutcome::Equal { .. })
    }

    /// 相等但锚点子树里一件生成物都没有——没有判别力。被属主消费的类（[`category_consumed_by_owner`]）`moved` 恒 0 是形状
    /// 所致，读作「属主不变量未变」，但同样分不清「没消费」与「看不见」，照旧不算有判别力。
    fn is_powerless(&self) -> bool {
        matches!(self, ParityOutcome::Equal { moved: 0, .. })
    }

    /// 不一致、能归到锚点头上（子树内 / 属主链 / 这一窗没改过的邻件）、**且**这一窗在根里没有别的改动
    /// = 排除有内容 / 合格锚点的红。根里另有改动的窗生产本来就不前移（D1 规则 4），归因也说不清，不作数。
    fn differs_at_anchor(&self) -> bool {
        matches!(
            self,
            ParityOutcome::Differs { inside, owner_chain, induced, dirty: 0, .. }
                if !inside.is_empty() || !owner_chain.is_empty() || !induced.is_empty()
        )
    }

    /// 不一致但这一窗在根里另有改动（样本不干净，不作数）。
    fn differs_only_dirty(&self) -> bool {
        matches!(self, ParityOutcome::Differs { .. }) && !self.differs_at_anchor()
    }

    /// 一句话。`consumed_by_owner` = 样本的类别是被属主消费的几何（[`category_consumed_by_owner`]）：相等且 `moved == 0`
    /// 时报「属主不变量未变」而非「无判别力」——它自己本来就没有记录，相等只说明属主的不变量看不见这一挪。
    fn summary(&self, consumed_by_owner: bool) -> String {
        let head =
            |notes: &Vec<String>| notes.iter().take(4).cloned().collect::<Vec<_>>().join("，");
        match self {
            ParityOutcome::Equal {
                elements,
                moved: 0,
                tubes,
            } if consumed_by_owner => {
                format!(
                    "两态相等，属主不变量未变（{elements} 件，管身 {tubes}；锚点由属主消费、自己无记录）——分不清「属主没消费它」与「体积 / 三角数 / 亏格 / 包围盒看不见这一挪」，要坐实排除得挑会改属主体积 / 亏格 / 包围盒的挪法"
                )
            }
            ParityOutcome::Equal {
                elements,
                moved: 0,
                tubes,
            } => {
                format!("两态相等但锚点子树无生成物（{elements} 件，管身 {tubes}），无判别力")
            }
            ParityOutcome::Equal {
                elements,
                moved,
                tubes,
            } => {
                format!("两态相等（{elements} 件，管身 {tubes}，其中 {moved} 件由 Δ 前移）")
            }
            ParityOutcome::Differs {
                elements,
                moved,
                tubes,
                inside,
                owner_chain,
                induced,
                dirty,
            } => format!(
                "两态不等（{elements} 件，管身 {tubes}，Δ 前移 {moved} 件）：子树内 {}，属主链 {}，邻件（窗内未改） {}，窗内另改过的 {dirty}{}{}{}",
                inside.len(),
                owner_chain.len(),
                induced.len(),
                if inside.is_empty() {
                    String::new()
                } else {
                    format!("；子树内：{}", head(inside))
                },
                if owner_chain.is_empty() {
                    String::new()
                } else {
                    format!("；属主链：{}", head(owner_chain))
                },
                if induced.is_empty() {
                    String::new()
                } else {
                    format!("；邻件：{}", head(induced))
                },
            ),
            ParityOutcome::NoRoot => "锚点上下都没有生成根".to_string(),
            ParityOutcome::GenerationError(error) => format!("生成失败：{error}"),
        }
    }
}


/// 一个要按 `Δ` 前移的锚点：refno、T 端严格祖先链、`Δ = W_T·W_S⁻¹`。
struct ParityAnchor {
    refno: RefNo,
    chain_t: Vec<RefnoEnum>,
    delta: glam::DMat4,
}


/// 一个根上的两态对拍：A = 在 T 上整根重算；B = 在 S 上整根生成、每件记录左乘**最近的锚点**的 `Δ`（锚点自己或最内层的锚点祖先，
/// 与 `rigid_motion::nearest_anchor` 同一口径——兄弟锚点各自 `Δ`、祖孙锚点取最内层）。合格锚点按根一起拍（生产里就是一根多锚点一次前移）；
/// 被排除的锚点单个拍（问的是「只把它前移对不对」）。
/// `changed_in_window` = 这一窗里真变了 / 新建 / 删除的全部元素（含锚点）——根里别处的不一致靠它分「邻件被带动」与「窗内另改过」：
/// 记录没变、但它或它的 T 端某个祖先在这一窗里改过（比如属主挪位、兄弟自己也是候选）= 窗内另改过；否则 = 被锚点带动的邻件。
fn rigid_parity_of_root(
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    root: RefNo,
    anchors: &[ParityAnchor],
    changed_in_window: &BTreeSet<(u32, u32)>,
) -> ParityOutcome {
    let a = match e3d_model::generate_subtree(target.element(root)) {
        Ok(outcome) => outcome,
        Err(error) => return ParityOutcome::GenerationError(format!("T 端 {root}：{error}")),
    };
    let b = match e3d_model::generate_subtree(base.element(root)) {
        Ok(outcome) => outcome,
        Err(error) => return ParityOutcome::GenerationError(format!("S 端 {root}：{error}")),
    };
    let key = |refno: RefNo| (refno.word0, refno.word1);
    let anchor_deltas: BTreeMap<(u32, u32), glam::DMat4> = anchors
        .iter()
        .map(|anchor| (key(anchor.refno), anchor.delta))
        .collect();
    // 所有锚点的 T 端严格祖先（消费锚点的属主都在这里面）。
    let ancestors: BTreeSet<(u32, u32)> = anchors
        .iter()
        .flat_map(|anchor| {
            anchor
                .chain_t
                .iter()
                .map(|ancestor| key(refno_to_e3d(*ancestor)))
        })
        .collect();
    // 这一窗另外改过的元素 = 真变了的全部 − 锚点自己。
    let others_changed: BTreeSet<(u32, u32)> = changed_in_window
        .iter()
        .copied()
        .filter(|refno| !anchor_deltas.contains_key(refno))
        .collect();
    // S 端：这件记录挂的元素归哪个锚点前移（自己是锚点，或最近的锚点祖先）。按 refno 记一次。
    let mut nearest_cache: BTreeMap<(u32, u32), Option<glam::DMat4>> = BTreeMap::new();
    let mut nearest_delta = |refno: RefNo| -> Option<glam::DMat4> {
        *nearest_cache.entry(key(refno)).or_insert_with(|| {
            if let Some(delta) = anchor_deltas.get(&key(refno)) {
                return Some(*delta);
            }
            owner_chain_in_set(base, refno).ok().and_then(|chain| {
                chain.iter().find_map(|ancestor| {
                    anchor_deltas.get(&key(refno_to_e3d(*ancestor))).copied()
                })
            })
        })
    };
    // 这一窗另外改过的元素的全部祖先（T 端找不到的——删除的——用 S 端）：一个元素的**后代**改了，它的网格也可能跟着变
    // （POINSP 挪位 → 属主 GENSEC 重算），那不是锚点带动的。变的元素太多就不算，全部按「不干净」处理。
    const DIRTY_ANCESTRY_LIMIT: usize = 5000;
    let others_ancestors: Option<BTreeSet<(u32, u32)>> =
        (others_changed.len() <= DIRTY_ANCESTRY_LIMIT).then(|| {
            let mut out = BTreeSet::new();
            for changed in &others_changed {
                let refno = RefNo::new(changed.0, changed.1);
                let chain = owner_chain_in_set(target, refno)
                    .ok()
                    .filter(|chain| !chain.is_empty())
                    .or_else(|| owner_chain_in_set(base, refno).ok())
                    .unwrap_or_default();
                out.extend(chain.iter().map(|ancestor| key(refno_to_e3d(*ancestor))));
            }
            out
        });
    // T 端：这件记录挂的元素自己、它的某个祖先、或它的某个后代在这一窗里另外改过没有。按 refno 记一次。
    let mut dirty_cache: BTreeMap<(u32, u32), bool> = BTreeMap::new();
    let mut is_dirty = |refno: RefNo| -> bool {
        *dirty_cache.entry(key(refno)).or_insert_with(|| {
            let Some(others_ancestors) = &others_ancestors else {
                return true;
            };
            others_changed.contains(&key(refno))
                || others_ancestors.contains(&key(refno))
                || owner_chain_in_set(target, refno)
                    .map(|chain| {
                        chain.iter().any(|ancestor| {
                            others_changed.contains(&key(refno_to_e3d(*ancestor)))
                        })
                    })
                    .unwrap_or(false)
        })
    };
    let a_map: BTreeMap<e3d_model::GeometryId, ParityInvariants> = a
        .elements
        .iter()
        .map(|generated| {
            (
                generated.geometry_id.clone(),
                ParityInvariants::of(generated, None),
            )
        })
        .collect();
    let mut moved = 0usize;
    let mut b_map: BTreeMap<e3d_model::GeometryId, (ParityInvariants, bool)> = BTreeMap::new();
    for generated in &b.elements {
        let delta = nearest_delta(generated.refno);
        if delta.is_some() {
            moved += 1;
        }
        b_map.insert(
            generated.geometry_id.clone(),
            (ParityInvariants::of(generated, delta), delta.is_some()),
        );
    }
    let id_label = |id: &e3d_model::GeometryId| -> String {
        match id {
            e3d_model::GeometryId::Element { refno } => refno.clone(),
            e3d_model::GeometryId::ImpliedTube {
                container_refno, ..
            } => {
                format!("{container_refno}(tube)")
            }
        }
    };
    // 这件记录挂的元素（管身 = 它的容器）。
    let id_refno = |id: &e3d_model::GeometryId| -> Option<RefNo> {
        let text = match id {
            e3d_model::GeometryId::Element { refno } => refno,
            e3d_model::GeometryId::ImpliedTube {
                container_refno, ..
            } => container_refno,
        };
        crate::fast_model::e3d_model_service::parse_refno(text).ok()
    };
    let (mut inside_bad, mut owner_bad, mut induced, mut dirty) =
        (Vec::new(), Vec::new(), Vec::new(), 0usize);
    // 不一致的记录归位：被 Δ 挪过的——自己 / 祖先 / 后代在窗内另改过（子树里另有非锚点候选，生产按 D1 规则 4 整根 regen）→ 不干净，
    // 否则 → 子树内；没被挪过的——锚点的属主链上 → 属主链；自己 / 祖先 / 后代在窗内另改过 → 不干净；否则 → 被带动的邻件。
    let mut place = |id: &e3d_model::GeometryId, note: String, moved: bool| {
        let refno = id_refno(id);
        if moved {
            if refno.is_some_and(&mut is_dirty) {
                dirty += 1;
            } else {
                inside_bad.push(note);
            }
        } else if refno.is_some_and(|refno| ancestors.contains(&key(refno))) {
            owner_bad.push(note);
        } else if refno.is_some_and(&mut is_dirty) {
            dirty += 1;
        } else {
            induced.push(note);
        }
    };
    for (id, inv_a) in &a_map {
        match b_map.get(id) {
            None => place(
                id,
                format!("{} {} [只在 T]", id_label(id), inv_a.noun),
                false,
            ),
            Some((inv_b, is_moved)) => {
                let diffs = inv_a.differences(inv_b);
                if diffs.is_empty() {
                    continue;
                }
                let note = format!("{} {} [{}]", id_label(id), inv_a.noun, diffs.join(" "));
                if *is_moved {
                    if std::env::var("AIOS_RIGID_PROBE_DUMP").is_ok_and(|value| value == "1") {
                        if let Some(refno) = id_refno(id) {
                            let diff = e3d_model::diff_element(base, target, refno)
                                .map(|diff| {
                                    format!(
                                        "attrs={:?} members={} owner={:?} type={:?} opaque={}",
                                        diff.attributes,
                                        diff.members.is_some(),
                                        diff.owner_changed,
                                        diff.type_changed,
                                        diff.opaque
                                    )
                                })
                                .unwrap_or_else(|error| format!("diff error {error}"));
                            let ws = e3d_model::transform::world_matrix(&base.element(refno))
                                .map(|m| m.w_axis.truncate().to_array());
                            let wt = e3d_model::transform::world_matrix(&target.element(refno))
                                .map(|m| m.w_axis.truncate().to_array());
                            println!(
                                "    DUMP {note}: S 端 {diff}; W_S.t={ws:?} W_T.t={wt:?}; Δ态 t={:?} T态 t={:?}; 体积 Δ态 {:.3} T态 {:.3}; aabb Δ态 {:?}..{:?} T态 {:?}..{:?}",
                                inv_b.world[3],
                                inv_a.world[3],
                                inv_b.volume,
                                inv_a.volume,
                                inv_b.aabb_min,
                                inv_b.aabb_max,
                                inv_a.aabb_min,
                                inv_a.aabb_max
                            );
                        }
                    }
                    place(id, note, true);
                } else {
                    place(id, note, false);
                }
            }
        }
    }
    for (id, (inv_b, is_moved)) in &b_map {
        if a_map.contains_key(id) {
            continue;
        }
        let note = format!("{} {} [只在 Δ 态]", id_label(id), inv_b.noun);
        place(id, note, *is_moved);
    }
    let tubes = a_map
        .keys()
        .filter(|id| matches!(id, e3d_model::GeometryId::ImpliedTube { .. }))
        .count();
    if inside_bad.is_empty() && owner_bad.is_empty() && induced.is_empty() && dirty == 0 {
        ParityOutcome::Equal {
            elements: a_map.len(),
            moved,
            tubes,
        }
    } else {
        ParityOutcome::Differs {
            elements: a_map.len(),
            moved,
            tubes,
            inside: inside_bad,
            owner_chain: owner_bad,
            induced,
            dirty,
        }
    }
}


/// 一个样本：一窗里一个只动了摆放的候选，连同它的判决与两态对拍结果。
struct RigidParitySample {
    label: String,
    /// 锚点（合格锚点按根归组时可能不止一个）。
    anchors: String,
    category: &'static str,
    reason: String,
    /// 只有把 `CACHID` 从差分里剔掉才算「只动了摆放」（`AIOS_RIGID_PROBE_IGNORE_CACHID=1` 才会出现）。
    cachid_stripped: bool,
    /// `Δ` 有多大：纯平移给 `|t|`，含旋转标出来——「两态相等」若只是因为挪了 1e-9，得看得出来。
    delta_note: String,
    /// 锚点相对生成根的位置。
    placement: &'static str,
    root: Option<(RefNo, String)>,
    outcome: ParityOutcome,
    elapsed_secs: f64,
}


impl RigidParitySample {
    /// 两态结果的一句话，按类别选读法（被属主消费的类相等时报「属主不变量未变」）。
    fn summary(&self) -> String {
        self.outcome
            .summary(category_consumed_by_owner(self.category))
    }
}


/// `Δ` 的一句话：纯平移 → `|t|`（mm）；否则「含旋转」+ 平移分量。
fn describe_delta(delta: &glam::DMat4) -> String {
    match crate::data_interface::rigid_motion::pure_translation(delta) {
        Some(t) => format!("平移 {:.3} mm", t.length()),
        None => format!(
            "含旋转，平移分量 {:.3} mm",
            delta.w_axis.truncate().length()
        ),
    }
}


/// 语料目录里的库都登进一张 dbno → 文件表，目录库按需补开（与 e3d-model `tests/increment_real.rs::shared_resolver` 同款）：
/// 生成管件 / 型钢 / 托盘要读 CATA，目录库不在池里两端都建不出，对拍就没有判别力。
struct ProbeResolver(Arc<e3d_model::DirectoryDbResolver>);


impl e3d_io::db_element::DbFileResolver for ProbeResolver {
    fn resolve(&self, dbno: u32) -> Option<e3d_io::db_element::DbFilePin> {
        e3d_io::db_element::DbFileResolver::resolve(&*self.0, dbno)
    }
}


// ───────────────────── S7：图元级重建占比先量（探针：一根重算里有多少单元其实一字没变） ─────────────────────

/// 一根重算的计数：T 端这一根生成出来的单元记录，有多少件在 S 端同键存在且一字没变。
struct UnitRebuildCount {
    /// T 端单元记录总数（含隐式管身）。
    units: usize,
    /// 其中与 S 端同 `GeometryId`、且 [`ParityInvariants`] 全等的——core 用 `SEGREP` 省下、我方白算的那些。
    unchanged: usize,
    /// 只在 T 端有的记录（新件，`SEGREP` 也省不掉）。
    added: usize,
    /// 只在 S 端有的记录（删件）。
    removed: usize,
    /// S 端这一根整棵子树都不在（新根）：一件都省不下。
    fresh_root: bool,
}


impl UnitRebuildCount {
    /// 有单元才有占比；T 端一件都没出的根没有判别力，不进统计。
    fn ratio(&self) -> Option<f64> {
        (self.units > 0).then(|| self.unchanged as f64 / self.units as f64)
    }
}


/// 一个被重算的根量到的一行。
struct UnitRebuildRow {
    window: String,
    root: RefNo,
    noun: String,
    /// 这一窗放弃了凭证前移（护栏，ADR-056 实施约束 5）：`roots_S ∩ roots_T` 整批进 `regen`，
    /// 里头绝大多数根根本没被波及、天然 100% 白算。它是**根级**的浪费，与 S7 问的**单元级**
    /// 白算不是一回事，报告里分开统计。
    degraded: bool,
    count: UnitRebuildCount,
    elapsed_secs: f64,
}


/// 一根重算里白算了多少：T 端整根生成 vs S 端整根生成（都走 `generate_subtree`），逐件按
/// `GeometryId` 配对，用 [`ParityInvariants`] 判「一字没变」——与 S4 同口径：noun / 体积 / 三角数 /
/// 亏格 / 包围盒 / 世界矩阵，旋转分量绝对 1e-6、其余相对 1e-6。
///
/// S 端这一根不在索引里 = 新根，不去生成（那边本来就没有这棵子树），直接记 `fresh_root`。
fn unit_rebuild_of_root(
    base: &Arc<DbSet>,
    target: &Arc<DbSet>,
    root: RefNo,
) -> Result<UnitRebuildCount, String> {
    let invariants = |outcome: &e3d_model::GenerationOutcome| {
        outcome
            .elements
            .iter()
            .map(|generated| {
                (
                    generated.geometry_id.clone(),
                    ParityInvariants::of(generated, None),
                )
            })
            .collect::<BTreeMap<e3d_model::GeometryId, ParityInvariants>>()
    };
    let t_map = invariants(
        &e3d_model::generate_subtree(target.element(root))
            .map_err(|error| format!("T 端 {root}：{error}"))?,
    );
    let fresh_root = !base.element(root).exists().unwrap_or(false);
    let s_map = if fresh_root {
        BTreeMap::new()
    } else {
        invariants(
            &e3d_model::generate_subtree(base.element(root))
                .map_err(|error| format!("S 端 {root}：{error}"))?,
        )
    };
    let (mut unchanged, mut added) = (0usize, 0usize);
    for (id, inv_t) in &t_map {
        match s_map.get(id) {
            Some(inv_s) if inv_t.differences(inv_s).is_empty() => unchanged += 1,
            Some(_) => {}
            None => added += 1,
        }
    }
    Ok(UnitRebuildCount {
        units: t_map.len(),
        unchanged,
        added,
        removed: s_map.keys().filter(|id| !t_map.contains_key(id)).count(),
        fresh_root,
    })
}


/// 一列占比的中位数（空列给 0）。`values` 必须已按升序排好。
fn ratio_median(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    }
}


// ───── Q6：只 CACHID 候选的根级多算先量（t-49 / 计划 §8 Q6） ─────
// 口径按 t-77 `docs/evidence/2026-09-16-q6-cachid-only-cost-metric-design.md`：
// A = 今天的生产口径选根；B = 只 CACHID 的候选既不上卷也不做闭包种子。差集就是「多算的根」。

/// 「只动了戳」的候选（口径 §1.1 五条）：记录真变了，没换类型 / 没改挂 / 成员表没动 / 不 `opaque`，
/// 且**每一个**变了的属性都在 [`e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES`]
/// （t-47 落地的常量；今天 = `["CACHID", "SPAMAP"]`——`SPAMAP` 2026-09-19 用户拍板同档进表，N2 / t-334）里。
/// 名单只写一份——引用常量，不写字面量。
///
/// 与 `ElementDiff::is_placement_only` **互斥**，别混用：那个问「除了摆放还动了别的没有」（戳跟着
/// 摆放一起变不算数，Q5 / t-47），要求 `POS`/`ORI` 至少动一项；这个问「除了戳还动了没有」，要求
/// 摆放一项都没动。
fn stamp_only(diff: &ElementDiff) -> bool {
    stamp_only_with(diff, &[])
}


/// [`stamp_only`] 的参数化版本：`extra` 里的名字**也**当成戳。`extra` 为空时与 `stamp_only`
/// 逐位相同——五条判据只写这一份，缺省路径不另开分支。
///
/// 原本只服务 N2 / t-334 的「若 `SPAMAP` 也算第二个戳会多出多少盘」这一问：`extra` 由探针旋钮
/// `AIOS_*_PROBE_EXTRA_STAMP_NAMES` 给，缺省空。2026-09-19 `SPAMAP` 已进生产常量，那一问结了；旋钮留着，
/// 下次再有候选戳名字时照旧「先量后接」——缺省口径永远等于生产常量。
fn stamp_only_with(diff: &ElementDiff, extra: &[String]) -> bool {
    !diff.is_unchanged()
        && diff.type_changed.is_none()
        && diff.owner_changed.is_none()
        && diff.members.is_none()
        && !diff.opaque
        && !diff.attributes.is_empty()
        && diff.attributes.iter().all(|name| {
            e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES.contains(&name.as_str())
                || extra.iter().any(|allowed| allowed == name.as_str())
        })
}


/// 探针旋钮：额外当成戳的属性名（`;` 或 `,` 分隔，自动转大写）。缺省空 = 今天的口径。
fn extra_stamp_names(knob: &str) -> Vec<String> {
    std::env::var(knob)
        .ok()
        .map(|value| {
            value
                .split([';', ','])
                .map(|name| name.trim().to_ascii_uppercase())
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}


/// 只动了摆放的候选里戳跟着跳的**形状**标签（S8 探针 Q5 那一节）：「摆放」+ 每个在
/// `e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES` 里且这次也变了的名字（按常量的顺序），
/// 如「摆放 + SPAMAP」「摆放 + CACHID + SPAMAP」。名单引用常量，不写字面量。
fn placement_stamp_shape(diff: &ElementDiff) -> String {
    let mut label = String::from("摆放");
    for stamp in e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES {
        if diff.attributes.iter().any(|name| name == stamp) {
            label.push_str(" + ");
            label.push_str(stamp);
        }
    }
    label
}


/// 排除原因里的 refno（`RefNo` 印成 `2013287545/4294`、`RefnoEnum` 印成 `21909_17035` 一类）抹成 `#`
/// ——同一条规则挡下的原因才能并成一行。
fn anonymize_refnos(reason: &str) -> String {
    reason
        .split(' ')
        .map(|token| {
            let core = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            let looks_like_refno = core.chars().any(|c| c == '/' || c == '_')
                && core.chars().any(|c| c.is_ascii_digit())
                && core
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '/' || c == '_');
            if looks_like_refno {
                token.replacen(core, "#", 1)
            } else {
                token.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}


/// 每个多算根量到的一行（T4）。
struct StampOnlyRootRow {
    window: String,
    db: String,
    root: RefNo,
    noun: String,
    /// B 态里这根的去向：`advance`（S 端已发布，改走凭证前移）/ `lazy`（S 端没有，什么都不做）。
    destination: &'static str,
    /// 只有护栏按净候选数再判（B1）才省下的根——B0 里它仍进 regen。
    b1_only: bool,
    /// A 态这一窗放弃了凭证前移。
    degraded_a: bool,
    /// 种它的只 CACHID 候选数与 noun 分布。
    seeds: usize,
    seed_nouns: String,
    /// `None` = 没量（抽样没抽中 / 预算用尽 / 生成失败）。
    count: Option<UnitRebuildCount>,
    elapsed_secs: f64,
}


impl StampOnlyRootRow {
    /// 安全门的判读（口径 §1.3）：两端逐件全等才是「真白算」。
    fn verdict(&self) -> &'static str {
        match &self.count {
            None => "未量",
            Some(count) if count.fresh_root => "新根",
            Some(count) if count.units == 0 => "零单元",
            Some(count)
                if count.unchanged == count.units && count.added == 0 && count.removed == 0 =>
            {
                "绿"
            }
            Some(_) => "红",
        }
    }
}


/// 每窗一行（T3）。
struct StampOnlyWindowRow {
    label: String,
    db: String,
    stamp_only: usize,
    nothing_below: usize,
    candidates: usize,
    index_keys: usize,
    degraded_a: bool,
    degraded_b0: bool,
    degraded_b1: bool,
    regen_a: usize,
    regen_b0: usize,
    over_b0: usize,
    over_b1_extra: usize,
    /// `regen_A` 非空 ∧ `regen_B0` 为空：整库缓存重建会话的形状。
    whole_advance: bool,
    closure_dropped: usize,
    saved_units: usize,
    contracts_ok: bool,
}


#[derive(Default)]
struct StampOnlyDbTally {
    windows: usize,
    windows_with_stamp_only: usize,
    regen_a: usize,
    over_b0: usize,
    whole_advance: usize,
}


#[derive(Default)]
struct StampOnlyNounTally {
    over_roots: usize,
    units: usize,
    seconds: f64,
    red: usize,
}


/// ams7741 真库文件：`AIOS_PROJAMS_7741_FILE`，默认取本机 AMS 工程里的那一份。
fn live_ams7741_file() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var("AIOS_PROJAMS_7741_FILE").unwrap_or_else(
        |_| r"D:\AVEVA\Projects\E3D3.1\AvevaMarineSample\ams000\ams7741_0001".into(),
    ))
}

mod part1;
mod part2;
mod part3;
