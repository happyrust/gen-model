//! MBD 统一端点的宿主侧（plant3d-web#103 M7）：被选中的一个元素 → 标注类型 + 归属对象 → plant-mbd 统一入口
//! [`plant_mbd::layout_object`]。HTTP 端点 `GET /api/mbd/v2/object/{refno}` 在 `web_service::mbd`。
//!
//! # 判型（[`classify`]）
//!
//! PML `function/export/getmbdtype.pmlfnc` 加各窗体 `addonece` 的取对象口径，分两步：
//!
//! 1. **结构**（[`structural_match`]，纯逻辑，吃属主链各级的 [`LinkFacts`]）：沿属主链（含自身）认对象族与归属对象，
//!    先中者为准——
//!    - BRAN → `pipe`，归属 BRAN，管件 / ATTA 等成员上溯到它；属主是 HVAC 的 BRAN 不可标注（风管不出管道尺寸，
//!      与 `/pipe` 的 `NotPipeRoute` 同一道门）；
//!    - SUPPO → `support`，归属 SUPPO；
//!    - UDET 支架 `:SUPP`（[`udet_support`]，getmbdtype L48-61 `name of :supp of`）→ `support`，归属那一级（基于 ZONE
//!      的 UDET，归属类型报 [`UDET_SUPPORT`]），选中它本身也算；判规则用的区名是它的属主名（L52
//!      `name of owner of $!supp`），不是它自己。`UDTYPE` 翻成 `:名` 查 `DbSet` 里挂着的 DICT 库的 UDET 表
//!      （[`udet_catalog`]），链上没有一级设了 `UDTYPE` 就不查表；
//!    - EQUI → `equipment`，归属 EQUI，NOZZ / ELCONN / SUBE / 图元上溯到它（设备窗体的 `equi` 导航）；
//!    - WALL / GWALL / STWALL / FLOOR → `civil`，归属那块墙板，门窗 FITT、负体上溯到它（土建窗体按这四类上溯）；
//!    - 支架区（[`MbdTypeRules::is_support_zone`]）里 ZONE 一级的 STRU / REST 及其下属（FRMW / SCTN / PANE / HANG /
//!      PCLA…）→ `support`，归属见下节。
//!
//!    都不中（PIPE / ZONE / SITE 这类容器、CWALL、房间 FRMW、支架区外的 STRU…）→
//!    [`ObjectQueryError::NotAnnotatable`]。
//! 2. **关键字**：`DbOption.toml` 的 `[mbd_type_rules]`（[`crate::options::MbdTypeRulesConfig`]）按 SITE / ZONE 名
//!    在九种标注类型里定一种。
//!
//! 结构先于关键字，比 PML 窄一处：getmbdtype 对 ZONE 名含 MTGD / COMM / CASE / LIGHT 的**任何**元素都回 EQUI，
//! 这里只对 EQUI 名下的元素生效，BRAN 落在这种区里照样按管道判——设备窗体收到 BRAN 本来也只会报
//! 「Select equi pls」。
//!
//! AMS 里没有 `:SUPP`（guide §1），它的判定与取名只有合成测试；离线开库（`tests/common/mbd_db.rs`）不挂 DICT 库，
//! UDET 表是空的，认不出 `:SUPP`。
//!
//! # 支架归属（[`support_parts`]，PML `function/marksupport/getsuppname.pmlfnc`）
//!
//! - 有 SUPPO（风管支架那一支，L80-91）：归属 SUPPO，STRU 取它第一个 STRU 成员，「REST」取第一个 SUPC 成员。
//! - 在 `:SUPP` 里（L60-69：`zone of` 在 `:SUPP` 支架里就是 `:SUPP` 这一级）：归属 `:SUPP`，支架名是它的名字，STRU /
//!   REST 取它第一个 STRU / REST 成员，整个支架是它的全部后代。
//! - 都没有：AMS 的支架区里是成对的 ZONE 级 STRU + REST（对它们取 `zone of` 拿到的是整个支架区，不是一个支架），走
//!   PML 按名字配对的那一支（L22-58，取名见 [`pair_names`]）：REST 名取 `/REST` 之前的部分得支架名 S，配对的 STRU
//!   依次找 `S/STRU`、`S`；反过来 STRU 名取 `/STRU` 之前得 S，REST 依次找 `S/REST`、`S`。PML 是全库按名查
//!   （`name of $!name`）；这里先在同一 ZONE 的成员里依次找，都没有再全库按名依次找（[`resolve_pair`]；全库那一步查
//!   `DbSet` 里各 DESI 库的 NAME 表，表按库文件 + 会话缓存，不做全树扫）。同区先找，同区成对的支架结果与只在同区找
//!   时一样；与 PML 只差一种情形：同区有 `S`、别处另有 `S/STRU` 时这里取同区的 `S`。只认类型对得上的（PML 不看类型，
//!   REST 名不带 `/REST` 时 `S` 就是 REST 自己）。归属对象是 STRU；选中 REST / HANG / PCLA 而配不到 STRU 时 REST
//!   自己当归属对象，并在视图 `issues` 里留一条（入口转成 `data.view_issue` 告警）。
//!
//! # 出包（[`layout_classified`]）
//!
//! 管道两类读 BRAN 视图（[`super::branch_query_with_diameters`]）进 `layout_object`：EM9 的仪表管规则与表单缺省
//! （`LayoutRequest::instrument_pipe`、字高比例 3.0 等）由标注类型带进去。`/api/mbd/v2/pipe/{refno}` 别名仍走
//! [`layout_pipe`]，不判型、按 EM4 出图。设备两类读真视图（[`equipment_view`]：
//! [`super::equipment_query::query_equipment`] + 判型说明）进 `layout_object`，土建 / 建筑同样（[`civil_view`]：
//! [`super::civil_query::query_civil_with`]，按标注类型取土建或建筑的数），支架三类同样（[`support_view`]：
//! [`super::support_query::query_support`]；EM4 支架按 HANG 的 HREF 补取管道附件时宿主另补一条 info，点名认了哪几个，
//! [`support_pipe_atta_by_href_issue`]）。只有归属的占位视图（[`stub_source`]）只留给要「只看归属」的调用方。
//! `meta.source_version`：管道取 BRAN 的读取版本（所在库与读过的各库，与 `layout_pipe` 同一口径），其余类型取
//! 归属对象所在的库。
//!
//! 设备的基准点离自己的几何超过 1 m 时，新版求解器（plant-mbd `495aecd` 起）不画从它量起的定位类图元，自己点名；
//! 它没点名（配旧版求解器）时宿主在数据包里补一条 warning（[`equipment_base_far_issue`]），一台设备只留一条。
//!
//! 没有东西可标不是错误：空支管（库里没有成员）视图照给，求解器答零图元 + `data.empty_branch`
//! （[`super::branch_query_for_layout`]）；支架整包没有图元、求解器又没说为什么空时宿主补一条清点子树的说明
//! （[`support_empty_package_issue`]）。
//!
//! 没有截面的 STWALL / WALL 作为土建归属对象时不交求解器，回空包和一条说明（[`RULE_CIVIL_WALL_WITHOUT_SOLID`]）。

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use e3d_io::db_element::{DbElement, DbElementError, DbSet, DbSource};
use e3d_io::record::descriptor::DescriptorValue;
use e3d_io::refno::RefNo;
use e3d_model::category::{RouteDiscipline, route_discipline};
use e3d_model::udet::UdetCatalog;
use plant_mbd::{
    AnnotationType, CivilQueryResult, EquipmentQueryResult, GeometrySpace, InMemoryMbdSource,
    IssueCategory, IssueSeverity, MbdV2Issue, MbdV2Meta, MbdV2PipeData, MbdV2Subject,
    ObjectLayoutRequest, SupportQueryResult, layout_object,
};

use super::civil_faces::wall_without_solid;
use super::civil_query::{CivilMode, CivilQueryError, DoorRule, query_civil_with};
use super::equipment_query::{EquipmentQueryError, base_offset, query_equipment};
use super::host::{self, ChainLink, HostError, noun_of, soft};
use super::support_query::{
    SupportQueryError, empty_package_note, href_fallback_note, name_index, named_exactly,
    query_support,
};
use super::{
    BranchQueryError, SOURCE_TO_DESIGN_MM_TO_M, branch_query_for_layout, pipe_source_version,
    wire_refno,
};
use crate::options::{
    MbdTypeRuleConfig, MbdTypeRulesConfig, default_mbd_type_rules, effective_mbd_type_rules,
};

/// 土建 / 建筑的归属对象类型（PML 土建窗体 `coll all (FLOOR WALL GWALL STWALL)`）。
pub const CIVIL_NOUNS: [&str; 4] = ["WALL", "GWALL", "STWALL", "FLOOR"];
/// 支架区里能当支架根的 ZONE 级元素。
pub const SUPPORT_ROOT_NOUNS: [&str; 2] = ["STRU", "REST"];
/// PML 各窗体把标注存在名为 `<对象名>-MBD` 的 STRU 里（支架窗体遇到它直接 return），它不是支架。
pub const MBD_AID_SUFFIX: &str = "-MBD";
/// UDET 支架的类型名（getmbdtype `name of :supp of`、mbdStru `acttype eq ':SUPP'`），也是它的归属类型。
pub const UDET_SUPPORT: &str = ":SUPP";
/// 自身就是层级容器、没有标注的类型。
const CONTAINER_NOUNS: [&str; 5] = ["WORL", "SITE", "ZONE", "PIPE", "HVAC"];
/// 设计元素身上指向 UDET 定义的字（`e3d_model::udet`）。
const UDTYPE: &str = "UDTYPE";

/// 结构判出的对象族，与 `[[mbd_type_rules.rules]]` 的 `subject` 一一对应。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubjectKind {
    Pipe,
    Support,
    Equipment,
    Civil,
}

impl SubjectKind {
    pub const ALL: [Self; 4] = [Self::Pipe, Self::Support, Self::Equipment, Self::Civil];

    pub const fn wire_name(self) -> &'static str {
        match self {
            Self::Pipe => "pipe",
            Self::Support => "support",
            Self::Equipment => "equipment",
            Self::Civil => "civil",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        Self::ALL
            .into_iter()
            .find(|kind| kind.wire_name().eq_ignore_ascii_case(text))
    }

    /// 这个对象族能出哪些标注类型。
    pub fn accepts(self, annotation_type: AnnotationType) -> bool {
        use AnnotationType::*;
        match self {
            Self::Pipe => matches!(annotation_type, Em4Pipe | Em9Pipe),
            Self::Support => matches!(annotation_type, Em4Supp | Em9InstSupp | Em9PipeSupp),
            Self::Equipment => matches!(annotation_type, Em4Equi | Em9Equi),
            Self::Civil => matches!(annotation_type, Civil | Arch),
        }
    }

    /// plant-mbd 对象 fixture 里视图的键（`plant-mbd-cli` `object_case.rs`）。
    pub const fn view_key(self) -> &'static str {
        match self {
            Self::Pipe => "branch",
            Self::Support => "support",
            Self::Equipment => "equipment",
            Self::Civil => "civil",
        }
    }
}

/// plant-mbd `AnnotationType` 的 wire 值（`em4_pipe` …）→ 枚举，不分大小写。
pub fn parse_annotation_type(text: &str) -> Option<AnnotationType> {
    let text = text.trim();
    AnnotationType::ALL
        .into_iter()
        .find(|annotation_type| annotation_type.wire_name().eq_ignore_ascii_case(text))
}

/// 规则表的一条（已校验）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeRule {
    pub kind: SubjectKind,
    pub site_keywords: Vec<String>,
    pub zone_keywords: Vec<String>,
    pub annotation_type: AnnotationType,
}

impl TypeRule {
    /// 对象族相同，SITE / ZONE 关键字各自为空或命中（[`host::name_contains_any`]）。
    pub fn matches(
        &self,
        kind: SubjectKind,
        site_name: Option<&str>,
        zone_name: Option<&str>,
    ) -> bool {
        self.kind == kind
            && (self.site_keywords.is_empty()
                || host::name_contains_any(site_name, &self.site_keywords))
            && (self.zone_keywords.is_empty()
                || host::name_contains_any(zone_name, &self.zone_keywords))
    }
}

/// 生效的判型规则（`[mbd_type_rules]` 校验之后）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MbdTypeRules {
    pub support_zone_keywords: Vec<String>,
    pub support_zone_purposes: Vec<String>,
    pub support_exclude_keywords: Vec<String>,
    pub rules: Vec<TypeRule>,
}

impl MbdTypeRules {
    /// 缺省规则表（[`default_mbd_type_rules`]）。
    pub fn defaults() -> Self {
        Self::from_config(&default_mbd_type_rules()).0
    }

    /// 校验一份配置：认不出的 `subject` / `annotation_type`、对象族与标注类型对不上的规则跳过并各留一句话；
    /// 一条可用的都不剩时回落缺省规则表。
    pub fn from_config(config: &MbdTypeRulesConfig) -> (Self, Vec<String>) {
        let config = effective_mbd_type_rules(Some(config));
        let mut warnings = Vec::new();
        let mut rules = typed_rules(&config.rules, &mut warnings);
        if rules.is_empty() {
            warnings.push("没有一条可用的规则，回落缺省规则表".to_string());
            rules = typed_rules(&default_mbd_type_rules().rules, &mut Vec::new());
        }
        (
            Self {
                support_zone_keywords: config.support_zone_keywords,
                support_zone_purposes: config.support_zone_purposes,
                support_exclude_keywords: config.support_exclude_keywords,
                rules,
            },
            warnings,
        )
    }

    /// 本进程的规则表：第一次用到时按 `DbOption.toml` 校验一次，跳过的规则在 stderr 点名。
    pub fn current() -> Arc<Self> {
        static CURRENT: OnceLock<Arc<MbdTypeRules>> = OnceLock::new();
        CURRENT
            .get_or_init(|| {
                let (rules, warnings) = Self::from_config(&crate::options::mbd_type_rules());
                for warning in warnings {
                    eprintln!("⚠ [mbd_type_rules] {warning}");
                }
                Arc::new(rules)
            })
            .clone()
    }

    /// 第一条命中的规则给出的标注类型；一条都不中给 `None`。
    pub fn annotation_type(
        &self,
        kind: SubjectKind,
        site_name: Option<&str>,
        zone_name: Option<&str>,
    ) -> Option<AnnotationType> {
        self.rules
            .iter()
            .find(|rule| rule.matches(kind, site_name, zone_name))
            .map(|rule| rule.annotation_type)
    }

    /// 支架区：ZONE 的 NAME 含 `support_zone_keywords` 之一，或 PURP 属于 `support_zone_purposes`（AMS 的
    /// `/1RX02-LSUP`、`/1RX03-MSUP` 名字里没有 SUPP，靠 `PURP = SUPP` 认出来）。
    pub fn is_support_zone(&self, zone_name: Option<&str>, zone_purpose: Option<&str>) -> bool {
        host::name_contains_any(zone_name, &self.support_zone_keywords)
            || zone_purpose.is_some_and(|purpose| {
                self.support_zone_purposes
                    .iter()
                    .any(|wanted| wanted.trim().eq_ignore_ascii_case(purpose.trim()))
            })
    }

    /// 支架根的名字含 `support_exclude_keywords` 之一（缺省 `CIV`）就不算支架。
    pub fn excludes_support(&self, root_name: Option<&str>) -> bool {
        host::name_contains_any(root_name, &self.support_exclude_keywords)
    }

    /// 规则表的确定性指纹（FNV-1a 64-bit），用于 MBD 内存缓存键隔离不同规则配置。
    pub fn fingerprint(&self) -> u64 {
        fn feed_bytes(hash: &mut u64, bytes: &[u8]) {
            for &byte in bytes {
                *hash ^= u64::from(byte);
                *hash = hash.wrapping_mul(0x100000001b3);
            }
            *hash ^= 0xff;
            *hash = hash.wrapping_mul(0x100000001b3);
        }
        fn feed_list(hash: &mut u64, items: &[String]) {
            feed_bytes(hash, &(items.len() as u64).to_le_bytes());
            for item in items {
                feed_bytes(hash, item.as_bytes());
            }
        }
        let mut hash: u64 = 0xcbf29ce484222325;
        feed_list(&mut hash, &self.support_zone_keywords);
        feed_list(&mut hash, &self.support_zone_purposes);
        feed_list(&mut hash, &self.support_exclude_keywords);
        feed_bytes(&mut hash, &(self.rules.len() as u64).to_le_bytes());
        for rule in &self.rules {
            feed_bytes(&mut hash, rule.kind.wire_name().as_bytes());
            feed_bytes(&mut hash, rule.annotation_type.wire_name().as_bytes());
            feed_list(&mut hash, &rule.site_keywords);
            feed_list(&mut hash, &rule.zone_keywords);
        }
        hash
    }
}

fn typed_rules(configured: &[MbdTypeRuleConfig], warnings: &mut Vec<String>) -> Vec<TypeRule> {
    let mut rules = Vec::with_capacity(configured.len());
    for (index, rule) in configured.iter().enumerate() {
        let at = index + 1;
        let Some(kind) = SubjectKind::parse(&rule.subject) else {
            warnings.push(format!(
                "第 {at} 条规则的 subject {:?} 不认识（pipe / support / equipment / civil），跳过",
                rule.subject
            ));
            continue;
        };
        let Some(annotation_type) = parse_annotation_type(&rule.annotation_type) else {
            warnings.push(format!(
                "第 {at} 条规则的 annotation_type {:?} 不是 plant-mbd 的九种标注类型之一，跳过",
                rule.annotation_type
            ));
            continue;
        };
        if !kind.accepts(annotation_type) {
            warnings.push(format!(
                "第 {at} 条规则把 {} 判成 {}，对象族与标注类型对不上，跳过",
                kind.wire_name(),
                annotation_type.wire_name()
            ));
            continue;
        }
        rules.push(TypeRule {
            kind,
            site_keywords: rule.site_keywords.clone(),
            zone_keywords: rule.zone_keywords.clone(),
            annotation_type,
        });
    }
    rules
}

// ---- 结构判（纯逻辑） ------------------------------------------------------------------------------

/// 属主链上一级的判型事实：基础名词（[`host::noun_of`] 的写法）、UDET 名（`UDTYPE` 经 DICT 库的 UDET 表翻成的
/// `:名`，没派生或表里没有是 `None`）、存名。[`structural_match`] / [`udet_support`] 只看这些，合成测试直接造。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkFacts {
    pub noun: String,
    pub udet: Option<String>,
    pub name: Option<String>,
}

/// 属主链里的 UDET 支架（[`udet_support`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UdetSupport {
    /// `:SUPP` 那一级在链里的下标（链含自身，0 = 选中的元素）。
    pub level: usize,
    /// 判规则用的区名：getmbdtype L52 `name of owner of $!supp`（`:SUPP` 基于 ZONE，挂在真正的区下面）。
    pub zone_name: Option<String>,
}

/// [`structural_match`] 的结果：先中的对象族，与归属那一级在链里的下标。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StructuralMatch {
    /// BRAN（属主是 HVAC 的由调用方挡掉）。
    Pipe(usize),
    /// SUPPO（风管支架）。
    Suppo(usize),
    /// UDET 支架 `:SUPP`。
    UdetSupport(UdetSupport),
    Equipment(usize),
    /// WALL / GWALL / STWALL / FLOOR。
    Civil(usize),
    /// 上面几族都不中，选中的元素自己是层级容器（WORL / SITE / ZONE / PIPE / HVAC）。
    Container,
    /// 都不中：交给支架区那一步（ZONE 一级的 STRU / REST）。
    Other,
}

/// 结构判（模块文档「判型」第 1 步）：按 BRAN、SUPPO、`:SUPP`、EQUI、墙板的先后认对象族（不看远近）。`:SUPP` 排在
/// EQUI 前面同 getmbdtype（L48 先于 L64）；选中 `:SUPP` 本身（基础名词 ZONE）是支架，不是容器。
pub fn structural_match(chain: &[LinkFacts]) -> StructuralMatch {
    let first = |nouns: &[&str]| {
        chain
            .iter()
            .position(|link| nouns.contains(&link.noun.as_str()))
    };
    if let Some(level) = first(&["BRAN"]) {
        return StructuralMatch::Pipe(level);
    }
    if let Some(level) = first(&["SUPPO"]) {
        return StructuralMatch::Suppo(level);
    }
    if let Some(found) = udet_support(chain) {
        return StructuralMatch::UdetSupport(found);
    }
    if let Some(level) = first(&["EQUI"]) {
        return StructuralMatch::Equipment(level);
    }
    if let Some(level) = first(&CIVIL_NOUNS) {
        return StructuralMatch::Civil(level);
    }
    if chain
        .first()
        .is_some_and(|target| CONTAINER_NOUNS.contains(&target.noun.as_str()))
    {
        return StructuralMatch::Container;
    }
    StructuralMatch::Other
}

/// getmbdtype L48 `name of :supp of $!item`：属主链（含自身）上第一个 UDET 名是 `:SUPP` 的一级（不分大小写）。
pub fn udet_support(chain: &[LinkFacts]) -> Option<UdetSupport> {
    let level = chain.iter().position(|link| {
        link.udet
            .as_deref()
            .is_some_and(|udet| udet.trim().eq_ignore_ascii_case(UDET_SUPPORT))
    })?;
    Some(UdetSupport {
        level,
        zone_name: chain.get(level + 1).and_then(|owner| owner.name.clone()),
    })
}

// ---- 支架配对的取名（纯逻辑） ------------------------------------------------------------------------

/// PML getsuppname L22-58 的取名：ZONE 级 STRU / REST 的名字 → 支架名与依次要找的配对名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairNames {
    /// 支架名 S（PML `suppname`）：STRU 名取 `/STRU` 之前、REST 名取 `/REST` 之前的部分，没有这段就是名字本身。
    pub base: String,
    /// 配对件的类型：STRU 配 REST，REST 配 STRU。
    pub pair_noun: &'static str,
    /// 依次要找的名字：`S/REST`（或 `S/STRU`），再 `S`。
    pub candidates: [String; 2],
}

/// `own_noun` 只认 STRU / REST（别的给 `None`）；后缀按第一次出现截（PML `before`），大小写照原样比。
pub fn pair_names(own_noun: &str, own_name: &str) -> Option<PairNames> {
    let (own_suffix, pair_suffix, pair_noun) = match own_noun {
        "STRU" => ("/STRU", "/REST", "REST"),
        "REST" => ("/REST", "/STRU", "STRU"),
        _ => return None,
    };
    let base = own_name
        .find(own_suffix)
        .map_or(own_name, |at| &own_name[..at])
        .to_string();
    Some(PairNames {
        candidates: [format!("{base}{pair_suffix}"), base.clone()],
        base,
        pair_noun,
    })
}

/// 配对件在哪一层找到（[`resolve_pair`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairScope {
    /// 同一 ZONE 的成员。
    Zone,
    /// 全库按名（PML `name of $!name`）。
    Database,
}

/// 配对的先后：先在同一 ZONE 的成员里依次找 `candidates`，都没有再全库按名依次找；`lookup` 只交类型对得上的。
/// 同区先找，同区成对的结果与只在同区找时一样，也省掉绝大多数查表。
pub fn resolve_pair<T, E>(
    plan: &PairNames,
    mut lookup: impl FnMut(PairScope, &str) -> Result<Option<T>, E>,
) -> Result<Option<(T, PairScope)>, E> {
    for scope in [PairScope::Zone, PairScope::Database] {
        for name in &plan.candidates {
            if let Some(found) = lookup(scope, name)? {
                return Ok(Some((found, scope)));
            }
        }
    }
    Ok(None)
}

// ---- UDET 表 ---------------------------------------------------------------------------------------

/// 属主链各级的判型事实（[`LinkFacts`]）。链上有一级设了 `UDTYPE` 才查 UDET 表（[`udet_catalog`]）。
pub fn chain_facts(
    set: &Arc<DbSet>,
    chain: &[ChainLink],
) -> Result<Vec<LinkFacts>, DbElementError> {
    let mut facts = Vec::with_capacity(chain.len());
    let mut derived = Vec::with_capacity(chain.len());
    for link in chain {
        derived.push(udtype_key(&link.element)?.is_some());
        facts.push(LinkFacts {
            noun: link.noun.clone(),
            udet: None,
            name: soft(link.element.stored_name())?.flatten(),
        });
    }
    if !derived.contains(&true) {
        return Ok(facts);
    }
    let catalog = udet_catalog(set)?;
    for ((fact, link), derived) in facts.iter_mut().zip(chain).zip(derived) {
        if derived {
            let noun = catalog.display_noun(&link.element)?;
            fact.udet = noun.starts_with(':').then_some(noun);
        }
    }
    Ok(facts)
}

/// 元素的 `UDTYPE`（UDET 定义的键）：模板里没有、没写、为 0 都是 `None`。
fn udtype_key(element: &DbElement) -> Result<Option<u32>, DbElementError> {
    if !soft(element.has_attribute(UDTYPE))?.unwrap_or(false) {
        return Ok(None);
    }
    Ok(match soft(element.attribute(UDTYPE))?.flatten() {
        Some(DescriptorValue::Word { raw, .. }) if raw != 0 => Some(raw),
        _ => None,
    })
}

type UdetKey = Vec<(u32, DbSource)>;
type UdetSlots = Vec<(UdetKey, Arc<UdetCatalog>)>;

/// UDET 表的缓存槽位：一个进程里同时在用的 MDB 视图没几份。
const UDET_CACHE_SLOTS: usize = 8;

fn udet_slots() -> MutexGuard<'static, UdetSlots> {
    static SLOTS: OnceLock<Mutex<UdetSlots>> = OnceLock::new();
    SLOTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `DbSet` 里挂着的 DICT 库（`build_set` 按 MDB 声明挂进来）的 UDET 表，按这几个库的文件身份缓存在进程里；一个
/// DICT 库都没挂就是空表，认不出任何 UDET。
pub fn udet_catalog(set: &Arc<DbSet>) -> Result<Arc<UdetCatalog>, DbElementError> {
    let mut dicts: Vec<u32> = set
        .db_numbers()
        .into_iter()
        .filter(|dbnum| {
            set.db_type(*dbnum)
                .is_some_and(|db_type| db_type.eq_ignore_ascii_case("DICT"))
        })
        .collect();
    dicts.sort_unstable();
    let mut key = Vec::with_capacity(dicts.len());
    for dbnum in &dicts {
        key.push((*dbnum, set.metadata(*dbnum)?.source));
    }
    if let Some((_, hit)) = udet_slots().iter().find(|(slot, _)| *slot == key) {
        return Ok(hit.clone());
    }
    let catalog = Arc::new(UdetCatalog::scan(set, &dicts)?);
    let mut slots = udet_slots();
    if let Some((_, cached)) = slots.iter().find(|(slot, _)| *slot == key) {
        return Ok(cached.clone());
    }
    slots.push((key, catalog.clone()));
    if slots.len() > UDET_CACHE_SLOTS {
        slots.remove(0);
    }
    Ok(catalog)
}

/// [`classify`] 的结果。
#[derive(Debug, Clone)]
pub struct Classified {
    pub annotation_type: AnnotationType,
    pub kind: SubjectKind,
    /// 归属对象（BRAN / SUPPO / `:SUPP` / STRU / REST / EQUI / WALL / GWALL / STWALL / FLOOR）。
    pub subject_refno: RefNo,
    /// [`host::noun_of`] 的写法；UDET 支架是 [`UDET_SUPPORT`]（库里的基础名词是 ZONE）。
    pub subject_noun: String,
    /// 归属对象的 NAME 原文（`/…`），没存名是 `None`。
    pub subject_name: Option<String>,
    /// 属主链上 SITE / ZONE 的 NAME 原文；`:SUPP` 支架的 ZONE 名取它属主的名字（getmbdtype L52）。
    pub site_name: Option<String>,
    pub zone_name: Option<String>,
    /// 判型留下的非致命说明（目前只有「REST 配不到 STRU」），进占位视图的 `issues`。
    pub notes: Vec<String>,
}

impl Classified {
    pub fn subject_wire_refno(&self) -> String {
        wire_refno(self.subject_refno)
    }

    /// 数据包层的 `subject`。
    pub fn subject(&self) -> MbdV2Subject {
        MbdV2Subject {
            refno: self.subject_wire_refno(),
            noun: self.subject_noun.clone(),
        }
    }
}

#[derive(Debug)]
pub enum ObjectQueryError {
    /// refno 在所钉会话里不存在（→ 404）。
    NotFound {
        refno: RefNo,
    },
    /// 元素存在，但不是任何一种标注的对象（→ 422 `not_annotatable`）。
    NotAnnotatable {
        refno: RefNo,
        noun: String,
        reason: String,
    },
    /// 管道两类的出包失败，按 `/pipe` 的口径映射。
    Pipe(BranchQueryError),
    /// 统一入口拒绝（归属空、视图查不到；占位路径上理论上不会到这里）。
    Solver {
        refno: RefNo,
        message: String,
    },
    SourceChanged {
        dbnum: u32,
    },
    Db(DbElementError),
    Internal(String),
}

impl std::fmt::Display for ObjectQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound { refno } => write!(f, "refno {refno} 在所钉会话里不存在"),
            Self::NotAnnotatable {
                refno,
                noun,
                reason,
            } => write!(f, "{noun} {refno} 没有 MBD 标注：{reason}"),
            Self::Pipe(error) => write!(f, "{error}"),
            Self::Solver { refno, message } => write!(f, "{refno} 求解器拒绝：{message}"),
            Self::SourceChanged { dbnum } => write!(f, "库 {dbnum} 在读取期间变化，请重新读取"),
            Self::Db(error) => write!(f, "{error}"),
            Self::Internal(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ObjectQueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Pipe(error) => Some(error),
            Self::Db(error) => Some(error),
            _ => None,
        }
    }
}

impl From<DbElementError> for ObjectQueryError {
    fn from(error: DbElementError) -> Self {
        Self::Db(error)
    }
}

impl From<HostError> for ObjectQueryError {
    fn from(error: HostError) -> Self {
        match error {
            HostError::Db(error) => Self::Db(error),
            HostError::SourceChanged { dbnum } => Self::SourceChanged { dbnum },
            error @ HostError::Spamap { .. } => Self::Internal(error.to_string()),
        }
    }
}

impl From<EquipmentQueryError> for ObjectQueryError {
    fn from(error: EquipmentQueryError) -> Self {
        match error {
            EquipmentQueryError::NotFound { refno } => Self::NotFound { refno },
            EquipmentQueryError::Db(error) => Self::Db(error),
        }
    }
}

impl From<CivilQueryError> for ObjectQueryError {
    fn from(error: CivilQueryError) -> Self {
        match error {
            CivilQueryError::NotFound { refno } => Self::NotFound { refno },
            CivilQueryError::Db(error) => Self::Db(error),
        }
    }
}

impl From<SupportQueryError> for ObjectQueryError {
    fn from(error: SupportQueryError) -> Self {
        match error {
            SupportQueryError::NotFound { refno } => Self::NotFound { refno },
            SupportQueryError::Db(error) => Self::Db(error),
        }
    }
}

/// 判型：标注类型 + 归属对象，规则取 [`MbdTypeRules::current`]。口径见模块文档。
pub fn classify(set: &Arc<DbSet>, refno: RefNo) -> Result<Classified, ObjectQueryError> {
    classify_with(set, refno, &MbdTypeRules::current())
}

/// [`classify`]，规则由调用方给。
pub fn classify_with(
    set: &Arc<DbSet>,
    refno: RefNo,
    rules: &MbdTypeRules,
) -> Result<Classified, ObjectQueryError> {
    let element = set.element(refno);
    match element.exists() {
        Ok(true) => {}
        Ok(false)
        | Err(DbElementError::DbNotRegistered { .. } | DbElementError::NotFound { .. }) => {
            return Err(ObjectQueryError::NotFound { refno });
        }
        Err(error) => return Err(error.into()),
    }
    let chain = host::owner_chain(&element)?;
    let facts = chain_facts(set, &chain)?;
    let target = &chain[0];
    let site_name = facts
        .iter()
        .find(|link| link.noun == "SITE")
        .and_then(|site| site.name.clone());
    let zone_index = facts.iter().position(|link| link.noun == "ZONE");
    let mut zone_name = zone_index.and_then(|index| facts[index].name.clone());

    let (kind, subject, notes) = match structural_match(&facts) {
        StructuralMatch::Pipe(level) => {
            let bran = &chain[level];
            if route_discipline(&bran.element)? == RouteDiscipline::Hvac {
                return Err(not_annotatable(
                    target,
                    format!("{} 的属主是 HVAC，风管不出管道尺寸标注", describe(bran)),
                ));
            }
            (SubjectKind::Pipe, bran.clone(), Vec::new())
        }
        StructuralMatch::Suppo(level) => (SubjectKind::Support, chain[level].clone(), Vec::new()),
        StructuralMatch::UdetSupport(found) => {
            zone_name = found.zone_name;
            let subject = ChainLink {
                element: chain[found.level].element.clone(),
                noun: UDET_SUPPORT.to_string(),
            };
            (SubjectKind::Support, subject, Vec::new())
        }
        StructuralMatch::Equipment(level) => {
            (SubjectKind::Equipment, chain[level].clone(), Vec::new())
        }
        StructuralMatch::Civil(level) => (SubjectKind::Civil, chain[level].clone(), Vec::new()),
        StructuralMatch::Container => {
            let reason = if matches!(target.noun.as_str(), "PIPE" | "HVAC") {
                "它是 BRAN 的容器，请选其中一条 BRAN".to_string()
            } else {
                "层级容器没有标注，请选其中的构件".to_string()
            };
            return Err(not_annotatable(target, reason));
        }
        StructuralMatch::Other => {
            match zone_support(&chain, zone_index, zone_name.as_deref(), rules)? {
                ZoneSupport::Root { subject, notes } => (SubjectKind::Support, subject, notes),
                ZoneSupport::Refused(reason) => return Err(not_annotatable(target, reason)),
            }
        }
    };

    let Some(annotation_type) =
        rules.annotation_type(kind, site_name.as_deref(), zone_name.as_deref())
    else {
        return Err(not_annotatable(
            target,
            format!(
                "mbd_type_rules 里没有一条 {} 规则命中 SITE {} / ZONE {}",
                kind.wire_name(),
                site_name.as_deref().unwrap_or("（无名）"),
                zone_name.as_deref().unwrap_or("（无名）")
            ),
        ));
    };
    Ok(Classified {
        annotation_type,
        kind,
        subject_refno: subject.element.refno(),
        subject_noun: subject.noun.clone(),
        subject_name: soft(subject.element.stored_name())?.flatten(),
        site_name,
        zone_name,
        notes,
    })
}

enum ZoneSupport {
    Root {
        subject: ChainLink,
        notes: Vec<String>,
    },
    Refused(String),
}

/// 支架区里 ZONE 一级的 STRU / REST（AMS 没有 SUPPO、也没有 `:SUPP`，支架就是区里成对的 STRU + REST）。
fn zone_support(
    chain: &[ChainLink],
    zone_index: Option<usize>,
    zone_name: Option<&str>,
    rules: &MbdTypeRules,
) -> Result<ZoneSupport, DbElementError> {
    let target = &chain[0];
    let unrelated = || {
        ZoneSupport::Refused(format!(
            "{} 不在 BRAN / SUPPO / EQUI / WALL·GWALL·STWALL·FLOOR 之下，也不是支架区里 ZONE 一级的 STRU / REST 或其下属",
            target.noun
        ))
    };
    let Some(zone_index) = zone_index.filter(|index| *index > 0) else {
        return Ok(unrelated());
    };
    let zone = &chain[zone_index];
    let root = &chain[zone_index - 1];
    if !SUPPORT_ROOT_NOUNS.contains(&root.noun.as_str()) {
        return Ok(unrelated());
    }
    let purpose = host::optional_text(&zone.element, "PURP")?;
    if !rules.is_support_zone(zone_name, purpose.as_deref()) {
        return Ok(ZoneSupport::Refused(format!(
            "{} 所在的 {} 不是支架区（NAME 不含 {:?}，PURP {} 不在 {:?}），也不在 WALL / GWALL / STWALL / FLOOR 之下",
            describe(root),
            describe(zone),
            rules.support_zone_keywords,
            purpose.as_deref().unwrap_or("unset"),
            rules.support_zone_purposes
        )));
    }
    let root_name = soft(root.element.stored_name())?.flatten();
    if rules.excludes_support(root_name.as_deref()) {
        return Ok(ZoneSupport::Refused(format!(
            "{} 的名字含 {:?} 之一，PML 支架窗体不把它当支架",
            describe(root),
            rules.support_exclude_keywords
        )));
    }
    if root_name
        .as_deref()
        .is_some_and(|name| name.ends_with(MBD_AID_SUFFIX))
    {
        return Ok(ZoneSupport::Refused(format!(
            "{} 是 PML 存放标注的 STRU（名字以 {MBD_AID_SUFFIX} 结尾），不是支架",
            describe(root)
        )));
    }
    let parts = zone_level_parts(&zone.element, root, root_name)?;
    if let Some(stru) = parts.stru {
        return Ok(ZoneSupport::Root {
            subject: ChainLink {
                element: stru,
                noun: "STRU".to_string(),
            },
            notes: parts.notes,
        });
    }
    let base = parts.name.unwrap_or_default();
    let mut notes = parts.notes;
    notes.push(format!(
        "{} 在 {} 与全库都配不到 STRU（按名找过 {base}/STRU、{base}），以 REST 为归属对象",
        describe(root),
        describe(zone)
    ));
    Ok(ZoneSupport::Root {
        subject: root.clone(),
        notes,
    })
}

/// 一个支架的几个部分（PML getsuppname 回的 `[suppname, struname, restname]`）。
#[derive(Clone)]
pub struct SupportParts {
    /// PML `suppname`：SUPPO / `:SUPP` 的名字；ZONE 级支架是 STRU / REST 名去掉 `/STRU` / `/REST` 之后的部分。
    pub name: Option<String>,
    pub suppo: Option<DbElement>,
    /// UDET 支架 `:SUPP`（基于 ZONE），整个支架是它的全部后代。
    pub supp: Option<DbElement>,
    pub stru: Option<DbElement>,
    /// REST；风管支架（SUPPO）是第一个 SUPC 成员。
    pub rest: Option<DbElement>,
    /// 取支架时的非致命说明（全库按名配对时有库的 NAME 表读不动），进视图 `issues`。
    pub notes: Vec<String>,
}

impl SupportParts {
    /// 归属对象：SUPPO，否则 `:SUPP`，否则 STRU，否则 REST。
    pub fn root(&self) -> Option<&DbElement> {
        self.suppo
            .as_ref()
            .or(self.supp.as_ref())
            .or(self.stru.as_ref())
            .or(self.rest.as_ref())
    }
}

/// PML `getsuppname` 的移植（不判支架区，那是 [`classify`] 的事；口径见模块文档「支架归属」）：SUPPO、`:SUPP`、
/// ZONE 一级的 STRU / REST 依次认。都不在之下时给 `None`。
pub fn support_parts(element: &DbElement) -> Result<Option<SupportParts>, DbElementError> {
    let chain = host::owner_chain(element)?;
    if let Some(suppo) = chain.iter().find(|link| link.noun == "SUPPO") {
        return Ok(Some(SupportParts {
            name: soft(suppo.element.stored_name())?.flatten(),
            suppo: Some(suppo.element.clone()),
            supp: None,
            stru: suppo.element.members_of_type("STRU")?.into_iter().next(),
            rest: suppo.element.members_of_type("SUPC")?.into_iter().next(),
            notes: Vec::new(),
        }));
    }
    let facts = chain_facts(element.db_set(), &chain)?;
    if let Some(found) = udet_support(&facts) {
        let supp = &chain[found.level].element;
        return Ok(Some(SupportParts {
            name: facts[found.level].name.clone(),
            suppo: None,
            supp: Some(supp.clone()),
            stru: supp.members_of_type("STRU")?.into_iter().next(),
            rest: supp.members_of_type("REST")?.into_iter().next(),
            notes: Vec::new(),
        }));
    }
    let Some(zone_index) = chain
        .iter()
        .position(|link| link.noun == "ZONE")
        .filter(|index| *index > 0)
    else {
        return Ok(None);
    };
    let root = &chain[zone_index - 1];
    if !SUPPORT_ROOT_NOUNS.contains(&root.noun.as_str()) {
        return Ok(None);
    }
    let root_name = facts[zone_index - 1].name.clone();
    zone_level_parts(&chain[zone_index].element, root, root_name).map(Some)
}

/// ZONE 级 STRU / REST 按名字配对（PML getsuppname L22-58，取名 [`pair_names`]、先后 [`resolve_pair`]）。
fn zone_level_parts(
    zone: &DbElement,
    root: &ChainLink,
    root_name: Option<String>,
) -> Result<SupportParts, DbElementError> {
    let plan = root_name
        .as_deref()
        .and_then(|name| pair_names(&root.noun, name));
    let mut notes = Vec::new();
    let pair = match &plan {
        Some(plan) => find_pair(zone, plan, &mut notes)?,
        None => None,
    };
    let (stru, rest) = if root.noun == "STRU" {
        (Some(root.element.clone()), pair)
    } else {
        (pair, Some(root.element.clone()))
    };
    Ok(SupportParts {
        name: plan.map(|plan| plan.base),
        suppo: None,
        supp: None,
        stru,
        rest,
        notes,
    })
}

/// 配对件，先后见 [`resolve_pair`]。两步都查 NAME 表（[`named_in`]，每个名字查一次）：同区那一步只留属主是本区的，
/// 全库那一步取第一个。本区所在库没有可读的 NAME 表时，同区那一步退回逐个成员比名字（[`host::member_named`]）。
fn find_pair(
    zone: &DbElement,
    plan: &PairNames,
    notes: &mut Vec<String>,
) -> Result<Option<DbElement>, DbElementError> {
    let set = zone.db_set();
    let indexed = matches!(name_index(set, zone.db_no()), Ok(Some(_)));
    let mut looked_up: Vec<(String, Vec<(DbElement, bool)>)> = Vec::new();
    let found = resolve_pair(plan, |scope, name| {
        if scope == PairScope::Zone && !indexed {
            return host::member_named(zone, name, plan.pair_noun);
        }
        let at = match looked_up.iter().position(|(seen, _)| seen == name) {
            Some(at) => at,
            None => {
                let hits = named_in(set, zone, name, plan.pair_noun, notes)?;
                looked_up.push((name.to_string(), hits));
                looked_up.len() - 1
            }
        };
        Ok(looked_up[at]
            .1
            .iter()
            .find(|(_, in_zone)| scope == PairScope::Database || *in_zone)
            .map(|(element, _)| element.clone()))
    })?;
    Ok(found.map(|(element, _)| element))
}

/// 全库按名（PML `name of $!name`）：`DbSet` 里各 DESI 库的 NAME 表精确查 `name`（[`named_exactly`]，库号升序），
/// 留类型是 `noun`、在所钉会话里存名确是 `name` 的，各带一个「是不是 `zone` 的直属成员」。NAME 表读不动的库各留
/// 一句话（同一句不重复）。
fn named_in(
    set: &Arc<DbSet>,
    zone: &DbElement,
    name: &str,
    noun: &str,
    notes: &mut Vec<String>,
) -> Result<Vec<(DbElement, bool)>, DbElementError> {
    let mut issues = Vec::new();
    let refnos = named_exactly(set, name, &mut issues)?;
    for issue in issues {
        if !notes.contains(&issue) {
            notes.push(issue);
        }
    }
    let mut hits = Vec::new();
    for refno in refnos {
        let element = set.element(refno);
        if soft(noun_of(&element))?.as_deref() != Some(noun)
            || soft(element.stored_name())?.flatten().as_deref() != Some(name)
        {
            continue;
        }
        let in_zone = soft(element.owner())?
            .flatten()
            .is_some_and(|owner| owner.refno() == zone.refno());
        hits.push((element, in_zone));
    }
    Ok(hits)
}

fn not_annotatable(target: &ChainLink, reason: String) -> ObjectQueryError {
    ObjectQueryError::NotAnnotatable {
        refno: target.element.refno(),
        noun: target.noun.clone(),
        reason,
    }
}

/// 报错用的「noun 名字」，没存名用 `=w0/w1`。
fn describe(link: &ChainLink) -> String {
    let refno = link.element.refno();
    let name = link
        .element
        .stored_name()
        .ok()
        .flatten()
        .unwrap_or_else(|| format!("={}/{}", refno.word0, refno.word1 as i32));
    format!("{} {name}", link.noun)
}

/// `GET /api/mbd/v2/object/{refno}` 的主体：判型（[`classify`]）→ 出包（[`layout_classified`]）。
pub fn layout_object_refno(
    set: &Arc<DbSet>,
    refno: RefNo,
    input_refno: &str,
) -> Result<MbdV2PipeData, ObjectQueryError> {
    let classified = classify(set, refno)?;
    layout_classified(set, &classified, input_refno)
}

/// 带缓存的 [`layout_classified`]：命中且依赖库会话未推进时直接复用，否则现算并入缓存。
pub fn layout_classified_cached(
    set: &Arc<DbSet>,
    classified: &Classified,
    input_refno: &str,
    rules_fingerprint: u64,
    cache: &super::cache::MbdPackageCache,
) -> Result<MbdV2PipeData, ObjectQueryError> {
    let key = super::cache::MbdCacheKey {
        subject_refno: classified.subject_refno,
        annotation_type: classified.annotation_type,
        rules_fingerprint,
    };
    if let Some(hit) = cache.get_if_fresh(&key, input_refno, |dbnum, sesno| {
        super::cache::MbdPackageCache::db_is_fresh(set, dbnum, sesno)
    }) {
        return Ok(hit);
    }
    let data = layout_classified(set, classified, input_refno)?;
    cache.insert(key, data.clone());
    Ok(data)
}

/// 按判型结果出 V2 数据包；`input_refno` 原样回填，`branch_refno` / `subject.refno` 是归属对象的 `w0_w1`。
pub fn layout_classified(
    set: &Arc<DbSet>,
    classified: &Classified,
    input_refno: &str,
) -> Result<MbdV2PipeData, ObjectQueryError> {
    let request = ObjectLayoutRequest::new(
        classified.annotation_type,
        input_refno,
        classified.subject_wire_refno(),
        classified.subject_noun.clone(),
        SOURCE_TO_DESIGN_MM_TO_M,
    );
    if classified.kind == SubjectKind::Pipe {
        // 管道也走统一入口：EM9 的仪表管规则与表单缺省（字高比例 3.0 等）由标注类型带进去，
        // `/pipe/{refno}` 别名照旧按 EM4 出图。空支管不是错误，视图照给（`branch_query_for_layout`）。
        let queried = branch_query_for_layout(set, classified.subject_refno)
            .map_err(ObjectQueryError::Pipe)?;
        let source = InMemoryMbdSource {
            branches: vec![queried.result],
            ..InMemoryMbdSource::default()
        };
        let mut data =
            layout_object(&request, &source).map_err(|message| ObjectQueryError::Solver {
                refno: classified.subject_refno,
                message,
            })?;
        data.meta.source_version = Some(pipe_source_version(queried.source_version));
        return Ok(data);
    }
    if classified.annotation_type == AnnotationType::Civil
        && wall_without_solid(&set.element(classified.subject_refno))
    {
        return wall_without_solid_package(set, classified, input_refno);
    }
    // 支架整包没有图元时要补的那句清点，趁视图还在手里先写好。
    let mut support_inventory = None;
    // 设备基准点离几何太远的那句话，同样趁视图在手先写好。
    let mut far_base = None;
    let source = match classified.kind {
        SubjectKind::Equipment => {
            let view = equipment_view(set, classified)?;
            far_base = equipment_base_far_issue(&view);
            InMemoryMbdSource {
                equipments: vec![view],
                ..InMemoryMbdSource::default()
            }
        }
        SubjectKind::Civil => InMemoryMbdSource {
            civils: vec![civil_view(set, classified)?],
            ..InMemoryMbdSource::default()
        },
        SubjectKind::Support => {
            let view = support_view(set, classified)?;
            support_inventory = Some(empty_package_note(&view));
            InMemoryMbdSource {
                supports: vec![view],
                ..InMemoryMbdSource::default()
            }
        }
        _ => stub_source(classified),
    };
    let mut data =
        layout_object(&request, &source).map_err(|message| ObjectQueryError::Solver {
            refno: classified.subject_refno,
            message,
        })?;
    if let Some(inventory) = support_inventory
        && let Some(issue) = support_empty_package_issue(&data, inventory)
    {
        data.issues.push(issue);
    }
    let far_base = equipment_base_far_unsaid(&data, far_base);
    data.issues.extend(far_base);
    data.meta.source_version = Some(host::source_version(set, classified.subject_refno.dbno())?);
    if let Some(view) = source.supports.first() {
        data.issues.extend(support_pipe_atta_by_href_issue(
            classified.annotation_type,
            view,
        ));
    }
    Ok(data)
}

/// 支架整包没有图元时宿主补的说明（Info）的规则号。
pub const RULE_SUPPORT_EMPTY_PACKAGE: &str = "adapter.support_empty_package";
/// 求解器「支架没有一个元素成构件」的规则号（plant-mbd `support::em9::RULE_NO_PARTS`）：它已经把话说了。
const RULE_SUPPORT_NO_PARTS: &str = "support.no_parts";
/// 求解器「整包没有图元」的说明（plant-mbd `support::plane_layout::RULE_NOTHING_TO_ANNOTATE`，`d31a989` 起有）：
/// 能用的构件几个、因缺几何跳过几个、点附件几个，同样是在说为什么空。按字面比，旧版求解器里没有这个常量。
const RULE_SUPPORT_NOTHING_TO_ANNOTATE: &str = "support.nothing_to_annotate";

/// 支架的数据包一个图元都没有、求解器又没说为什么空（[`RULE_SUPPORT_NO_PARTS`] /
/// [`RULE_SUPPORT_NOTHING_TO_ANNOTATE`]）时，补一条 Info：`inventory` 是 [`empty_package_note`] 清点的子树。有图元、
/// 或求解器已经说了，给 `None`——一个空包只留一条「为什么空」。
///
/// 2026-11-11 全量扫描里 AMS 有 197 条这样的空包（EM4：型钢都没有截面 146 条、子树里没有可标注的构件 44 条；EM9
/// 仪表管支架：REST 下只有一个管夹 6 条、空 REST 1 条——最后这条求解器已有 `support.no_parts`），页面上是「什么都
/// 没有、也没有一句原因」。新版求解器对前 196 条也出了 `support.nothing_to_annotate`，这句清点只在配旧版求解器
/// （现网 `47eb83e` 没有那条说明）时出。
pub fn support_empty_package_issue(data: &MbdV2PipeData, inventory: String) -> Option<MbdV2Issue> {
    if !data.primitives.is_empty()
        || data.issues.iter().any(|issue| {
            matches!(
                issue.rule_id.as_deref(),
                Some(RULE_SUPPORT_NO_PARTS | RULE_SUPPORT_NOTHING_TO_ANNOTATE)
            )
        })
    {
        return None;
    }
    let subject = data.branch_refno.clone();
    Some(MbdV2Issue {
        id: format!("{subject}:{RULE_SUPPORT_EMPTY_PACKAGE}:0"),
        severity: IssueSeverity::Info,
        category: IssueCategory::Data,
        message: inventory,
        refno: Some(subject),
        isoline_idx: None,
        object_refno: None,
        rule_id: Some(RULE_SUPPORT_EMPTY_PACKAGE.to_string()),
    })
}

/// 没有截面的墙（[`wall_without_solid`]）作为土建归属对象时宿主回的空包里那条 Info 的规则号。
pub const RULE_CIVIL_WALL_WITHOUT_SOLID: &str = "adapter.civil_wall_without_solid";

/// 没有截面（`SPRE` 没设）的 STWALL / WALL 作为土建归属对象（[`wall_without_solid`]）：不交求解器，回一个空包——信封
/// 与求解器的土建包同样写（`annotation_type`、`subject`、`meta.layout_mode` = 标注类型、`meta.coverage` 声明本版本
/// 土建求解器已实现的产出类别），带一条 Info 说明为什么不标。
///
/// 交给求解器的话，墙面是 [`super::civil_faces::civil_shape_of`] 在这种墙上退回的 DESP 矩形，会按一堵凭空的墙标出
/// 厚度、标高与局部坐标系（AMS 的模板墙 15201/379 原先出 35 个图元）；PML 土建窗体在这种墙上什么都不画。建筑窗体本来
/// 就不标墙（求解器答空包 + `civil.arch_floor_only`），不走这里。
fn wall_without_solid_package(
    set: &Arc<DbSet>,
    classified: &Classified,
    input_refno: &str,
) -> Result<MbdV2PipeData, ObjectQueryError> {
    let subject = classified.subject_wire_refno();
    let mut data = MbdV2PipeData::empty(input_refno, subject.clone());
    data.annotation_type = Some(classified.annotation_type);
    data.subject = Some(classified.subject());
    data.meta = MbdV2Meta {
        geometry_space: GeometrySpace::SourceMm,
        source_to_design: Some(SOURCE_TO_DESIGN_MM_TO_M),
        layout_mode: Some(classified.annotation_type.wire_name().to_string()),
        coverage: Some(
            plant_mbd::civil::CIVIL_KINDS
                .iter()
                .map(|kind| (*kind).to_string())
                .collect(),
        ),
        ..MbdV2Meta::default()
    };
    data.issues.push(MbdV2Issue {
        id: format!("{subject}:{RULE_CIVIL_WALL_WITHOUT_SOLID}:0"),
        severity: IssueSeverity::Info,
        category: IssueCategory::Data,
        message: format!(
            "{} {subject} 没有截面（SPRE 没设）：在 E3D 里没有实体，不标——PML 土建窗体在这种墙上读不出厚度，不出图",
            classified.subject_noun
        ),
        refno: Some(subject.clone()),
        isoline_idx: None,
        object_refno: None,
        rule_id: Some(RULE_CIVIL_WALL_WITHOUT_SOLID.to_string()),
    });
    data.meta.source_version = Some(host::source_version(set, classified.subject_refno.dbno())?);
    Ok(data)
}

/// 设备的真视图：[`query_equipment`] 读归属 EQUI，判型的 `notes` 排在读取器的问题之前（统一端点与
/// `examples/mbd_object_dump` 共用）。
pub fn equipment_view(
    set: &Arc<DbSet>,
    classified: &Classified,
) -> Result<EquipmentQueryResult, ObjectQueryError> {
    let mut view = query_equipment(set, classified.subject_refno)?;
    view.issues.splice(0..0, classified.notes.iter().cloned());
    Ok(view)
}

/// 设备标注的基准点离设备几何太远时宿主补的说明（Warning）的规则号（[`equipment_base_far_issue`]）。
pub const RULE_EQUIPMENT_BASE_FAR_FROM_GEOMETRY: &str = "adapter.equipment_base_far_from_geometry";
/// 基准点离设备包围盒超过这么远（mm）才点名（决定 #34，与求解器 `equipment.base_far_from_geometry` 同一阈值）。
pub const EQUIPMENT_BASE_FAR_MM: f64 = 1000.0;
/// 求解器自己的「基准点离设备本体太远」（plant-mbd `equipment::RULE_BASE_FAR_FROM_GEOMETRY`，`495aecd` 起有）：
/// 它出了，宿主那条就不补（[`equipment_base_far_unsaid`]）。按字面比，旧版求解器里没有这个常量。
pub const RULE_SOLVER_EQUIPMENT_BASE_FAR: &str = "equipment.base_far_from_geometry";

/// 设备的基准点（第一个 ELCONN，否则设备原点）离自己几何的包围盒超过 [`EQUIPMENT_BASE_FAR_MM`] 时补一条 Warning，
/// 写明距离与基准点取的是什么；图元不动——旧版求解器的设备名、坐标块、定位尺寸、偏转角照 PML 都从基准点量。没超过、
/// 基准点或包围盒缺一个（求解器另有说明）给 `None`。
///
/// AMS 全部 1163 台设备里超过 1 m 的 88 台；超过 5 m 的 68 台全是仪表站点里没有 ELCONN 的 EM9 设备（5.9–27.7 m，
/// 65 台名字是复制件、3 台无名，23 台原点正好在世界原点），标注围着原点摆、离设备十几二十米；1–5 m 的 20 台
/// （2026-11-12 核对：这 68 台的实体图元在 SPAMAP 里都有条目，e3d-model 给它们建的网格也都在包围盒里）。
pub fn equipment_base_far_issue(view: &EquipmentQueryResult) -> Option<MbdV2Issue> {
    let offset = base_offset(view).filter(|offset| offset.distance_mm > EQUIPMENT_BASE_FAR_MM)?;
    let base = if offset.from_elconn {
        "第一个电气连接点（ELCONN）"
    } else {
        "设备原点（没有电气连接点）"
    };
    let subject = view.subject_refno.clone();
    Some(MbdV2Issue {
        id: format!("{subject}:{RULE_EQUIPMENT_BASE_FAR_FROM_GEOMETRY}:0"),
        severity: IssueSeverity::Warning,
        category: IssueCategory::Data,
        message: format!(
            "标注的基准点取的是{base}，离设备几何的包围盒 {:.1} m：设备名、坐标块、定位尺寸与偏转角都从这一点量（照 \
             PML），会摆在离设备很远的地方。多半是复制进来的设备没有摆位，请在模型里核对",
            offset.distance_mm / 1000.0
        ),
        refno: Some(subject),
        isoline_idx: None,
        object_refno: None,
        rule_id: Some(RULE_EQUIPMENT_BASE_FAR_FROM_GEOMETRY.to_string()),
    })
}

/// 宿主那条 [`equipment_base_far_issue`] 还要不要补：数据包里求解器已经点了名（[`RULE_SOLVER_EQUIPMENT_BASE_FAR`]，
/// 它同时不画从基准点量起的定位类图元）就不补，一台设备只留一条；旧版求解器不说，照补。
pub fn equipment_base_far_unsaid(
    data: &MbdV2PipeData,
    issue: Option<MbdV2Issue>,
) -> Option<MbdV2Issue> {
    let said = data
        .issues
        .iter()
        .any(|said| said.rule_id.as_deref() == Some(RULE_SOLVER_EQUIPMENT_BASE_FAR));
    issue.filter(|_| !said)
}

/// 土建 / 建筑的真视图：[`query_civil_with`] 按标注类型取数（建筑只给 NXTR、楼板旁的墙带门，门规则取
/// [`DoorRule::current`]），判型的 `notes` 排在读取器的问题之前（统一端点与 `examples/mbd_object_dump` 共用）。
pub fn civil_view(
    set: &Arc<DbSet>,
    classified: &Classified,
) -> Result<CivilQueryResult, ObjectQueryError> {
    let mut view = query_civil_with(
        set,
        classified.subject_refno,
        CivilMode::of(classified.annotation_type),
        &DoorRule::current(),
    )?;
    view.issues.splice(0..0, classified.notes.iter().cloned());
    Ok(view)
}

/// 支架三类的真视图：[`query_support`] 读归属支架（SUPPO、`:SUPP`，或 ZONE 级 STRU + REST），判型的 `notes` 排在
/// 读取器的问题之前（统一端点与 `examples/mbd_object_dump` 共用）。
pub fn support_view(
    set: &Arc<DbSet>,
    classified: &Classified,
) -> Result<SupportQueryResult, ObjectQueryError> {
    Ok(query_support(set, classified)?)
}

/// EM4 支架的管道附件按 HANG 的 HREF 补取时宿主补的说明（Info）的规则号（[`support_pipe_atta_by_href_issue`]）。
pub const RULE_SUPPORT_PIPE_ATTA_BY_HREF: &str = "adapter.support_pipe_atta_by_href";

/// EM4 支架按名字一个管道附件都没取到、改按 HANG 的 `HREF` 补取了（`support_query` 模块文档「管道附件」）时补一条
/// Info，点名认了哪几个（[`href_fallback_note`]）；别的支架、别的类型给 `None`。这是对 PML 的放宽：PML 只认名字
/// （`suiSupport.addattatopartobjects`，`suiSupport.pmlobj:3712-3713`），在没有管道附件的支架上出错停画（读代码推断），
/// 补取之后管道信息、中心标识与找墙照常出。
///
/// AMS 的 2207 个 EM4 支架里补取的 59 个（118 个可标注候选），HREF 所指的 ATTA 都读得到 SPREF、都在 BRAN 下（51 个
/// 认 1 个、5 个认 2 个、2 个认 4 个、1 个认 5 个）；133 个无名支架的 HANG 都没有指着 ATTA（2026-11-12 核对）。
pub fn support_pipe_atta_by_href_issue(
    annotation_type: AnnotationType,
    view: &SupportQueryResult,
) -> Option<MbdV2Issue> {
    let message = href_fallback_note(annotation_type, view)?;
    let subject = view.subject_refno.clone();
    Some(MbdV2Issue {
        id: format!("{subject}:{RULE_SUPPORT_PIPE_ATTA_BY_HREF}:0"),
        severity: IssueSeverity::Info,
        category: IssueCategory::Data,
        message,
        refno: Some(subject),
        isoline_idx: None,
        object_refno: None,
        rule_id: Some(RULE_SUPPORT_PIPE_ATTA_BY_HREF.to_string()),
    })
}

/// 归属对象的占位视图：只有 refno / noun / NAME，判型的 `notes` 进 `issues`。设备、土建、支架都已走真视图
/// （[`equipment_view`] / [`civil_view`] / [`support_view`]），这里只留给要「只看归属」的调用方；管道不用（读
/// BRAN 视图），给空源。
pub fn stub_source(classified: &Classified) -> InMemoryMbdSource {
    let subject_refno = classified.subject_wire_refno();
    let subject_noun = classified.subject_noun.clone();
    let name = classified.subject_name.clone();
    let issues = classified.notes.clone();
    let mut source = InMemoryMbdSource::default();
    match classified.kind {
        SubjectKind::Support => source.supports.push(SupportQueryResult {
            subject_refno,
            subject_noun,
            name,
            issues,
            ..Default::default()
        }),
        SubjectKind::Civil => source.civils.push(CivilQueryResult {
            subject_refno,
            subject_noun,
            name,
            issues,
            ..Default::default()
        }),
        SubjectKind::Equipment => source.equipments.push(EquipmentQueryResult {
            subject_refno,
            subject_noun,
            name,
            issues,
            ..Default::default()
        }),
        SubjectKind::Pipe => {}
    }
    source
}
