//! 属性变化 → 模型生成影响的判定（「宁多勿漏」保守机制）。
//! 取代 `pdms_io::EleOperationDetail::is_geometry_update` 的「白名单 + 类型硬门」旧语义。
//! 旧语义只有「类型命中硬编码名单」且「改动属性命中极小几何属性集」才判为需重生成，
//!   （[`attribute_no_event`]，attlib.dat 离线解出，全 7 个是激光/照明/温度属性，均不在模型 schema）；
//!   （[`attribute_is_metadata_only`]，2026-09-15 S6；此前只放行 `NAME`/`DESC`/`PURP`/`FUNC`/`LCHKDA`）；
//! 属性清单来源：AVEVA Everything3D `core.dll` / `Core3D.dll` 逆向（`DCHC/EVALAT`
//! 设计变化层为主，`wnoevt` 事件门作 DCHC 之前的短路）+ 运行库 `att_meta`(702) 交叉校验（100% 命中），

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, OnceLock};

use aios_core::pdms_types::{TOTAL_LOOP_NOUN_NAMES, TOTAL_VERT_NOUN_NAMES};
use aios_core::{NamedAttrValue, RefU64Vec, RefnoEnum};
pub use e3d_model::increment::NoModelTier;
use serde::Deserialize;

use crate::e3d_direct::ele_ops::{ChildrenDelta, EleOperationData, EleOperationDetail, ModifiedElement, classify_children_delta};

/// 属性对模型生成输入的影响（三态，保留作向后兼容 / 粗判）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttributeModelImpact {
    AffectsModel,
    KnownNeutral,
    Unknown,
}

/// 更细的「效果分类」——把 bool/三态升级为 effect（对齐 core.dll/Core3D 逆向
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AttributeEffect {
    /// 纯业务元数据：NAME/DESC/PURP/FUNC，不影响几何/模型。
    DataOnly,
    /// 仅位姿/方位：POS/ORI/…，只需更新 world transform，网格不变。
    TransformOnly,
    /// 直接几何输入：尺寸/形状/图元/P-point 参数，改动直接改元素网格。
    DirectGeometry,
    /// 目录/规格/设计表/连接依赖：CATR/SPRE/PRTREF/HREF/… 经外部目录或邻居级联影响几何。
    DependencyCascade,
    /// 结构/成员/类型：OWNER/CHILDREN/NOUN/TYPE/LEVE，改变层级、生成分派或参与范围。
    StructuralMembership,
    /// 未知属性：静态清单未覆盖，保守视为影响模型。
    Unknown,
}

impl AttributeEffect {
    /// 是否影响模型（需重生成或变换更新）。仅 `DataOnly` 为否。
    #[inline]
    pub fn affects_model(self) -> bool { !matches!(self, AttributeEffect::DataOnly) }
}

/// 一次操作对模型的处理动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationImpact {
    /// 需重生成几何模型（新增/删除/几何或未知属性变化）。
    Regen,
    /// 仅位姿变化：不重生成网格，只更新子树的 world transform。
    TransformOnly,
    /// 无需处理（纯业务元数据变化 / 无操作）。
    Skip,
}

/// 一次操作的「效果汇总」：动作标志 + 观察到的效果集合 + 保留的原始 DCHC code + 变更属性名。
#[derive(Debug, Clone, Default)]
pub struct OperationEffectSummary {
    /// 命中需重生成的效果（DirectGeometry/DependencyCascade/StructuralMembership/Unknown）。
    pub impact_regen: bool,
    /// 命中纯位姿效果（TransformOnly）。
    pub impact_transform: bool,
    /// 本次变更观察到的去重效果集合（排序）。
    pub effects: Vec<AttributeEffect>,
    /// 若可静态获得，保留 Core3D 原始设计变化码（DCHC，取变更属性里的最大值）。
    pub max_dchc: Option<i32>,
    /// 归一化后的变更属性名（含 `UDA:<id>`）。
    pub changed_attributes: Vec<String>,
    /// 数组属性中实际变化的 `(属性名, 一基 qualifier)`。
    pub qualified_changes: Vec<(String, usize)>,
    /// Ordered child-list semantics when present.
    pub children_delta: Option<ChildrenDelta>,
}

impl OperationEffectSummary {
    /// 归约为调度用的三态动作。
    pub fn impact(&self) -> OperationImpact {
        if self.impact_regen {
            OperationImpact::Regen
        } else if self.impact_transform {
            OperationImpact::TransformOnly
        } else {
            OperationImpact::Skip
        }
    }
}

/// 纯位姿/方位属性：只改这些时走「仅更新 world transform」的便宜路径（网格不变）。
pub const TRANSFORM_ONLY_ATTR_NAMES: &[&str] = &["POS", "ORI"];

/// 业务元数据（不影响模型）。
/// `FUNCTION`：字典 4270 名与运行库 descriptor 表里都没有这个名字，它从落表那天起一次都
/// 没命中过，而真名 `FUNC`（633 个 noun 上有，字典 DCHC=0）反而落 `Unknown` 整根重算。
/// 两个**戳**（`CACHID` / `SPAMAP`，e3d-model `PLACEMENT_STAMP_ATTRIBUTES`）也登记在这里：效果表判它们
pub const DATA_ONLY_ATTR_NAMES: &[&str] =
    &["NAME", "DESC", "PURP", "FUNC", "CACHID", "SPAMAP", "LCHKDA"];

/// 结构/成员/类型属性（改变层级、生成分派或参与范围）。
pub const STRUCTURAL_ATTR_NAMES: &[&str] = &["OWNER", "CHILDREN", "NOUN", "TYPE", "LEVE", "LEVEL"];

/// 目录/规格/设计表/连接依赖属性（经外部目录或邻居级联影响几何；含未来可反向传播的引用）。
/// 三组，按序：catalogue / specification / design-template 引用（`CATR`…`IPARAM`）、
pub const DEPENDENCY_CASCADE_ATTR_NAMES: &[&str] = &[
    "CATR", "CREF", "SPRE", "SPREF", "PSPREF", "FSPREF", "SCREF", "PSPE", "PRTREF", "DESP", "DKEY",
    "DDPR", "GMREF", "GMRE", "GSTR", "GTYP", "DPRO", "DTRE", "ISPE", "DDANGLE", "DDHEIGHT",
    "DDRADIUS", "IPARAM", "HREF", "TREF", "LSTU", "HSTU", "STYP", "CONN", "HPOS", "TPOS", "HDIR",
    "TDIR", "HBOR", "TBOR", "ADIR", "RDIR", "LDIR", "ZDIS", "LEAV", "CURD", "CURTYP", "OPDI",
    "ROUT", "DRNS", "DRNE", "DETR", "DELP", "RINS", "CTYP", "JFRE", "JLIN", "PKEY", "PPRO", "PSTR",
    "PTRE", "PTYP", "PVER", "PKDI",
];

/// 直接几何输入：尺寸、图元 / P-point 参数、loop/profile 定义等直接改元素自身网格的属性。
pub const DIRECT_GEOMETRY_ATTR_NAMES: &[&str] = &[
    // 管路、连接与方向依赖。
    "ANGF", "ANGL", "ABOR", "LBOR", "PBOR", "SBOR", "BORE",
    // 通用 primitive 尺寸/形状参数。
    "XLEN", "YLEN", "ZLEN", "LENG", "HEIG", "DIAM", "RADI", "IRAD", "ORAD", "FRAD", "DRAD", "CRAD",
    "DTOP", "DBOT", "XBOT", "YBOT", "XTOP", "YTOP", "XOFF", "YOFF", "ZOFF", "THIC", "WIDE", "DEPT",
    "SIZE", "SHEA", "TAPER", "ECC", "DWID", "DHEI", "DIMD", "SDIA", "SHEI", "STHI", "SWID",
    "ARRHEI", "ARRI", "ARRWID", "LEAHEI", "LEAWID", "MAXA", "CENT", "DCEN", "UBOT", "UCEN", "UTOP",
    // P-point / profile 参数。
    // （2026-07-26 清理：曾混入 31 条 dabacon noun 名（SCTN/STWALL/POHE/POLYHE/SPVE…），
    "PTDI", "PTCI", "PAXI", "PHEI", "PANG", "PPOS", "PXDI", "PYDI", "PZDI", "PAAX", "PBAX", "PBBT",
    "PBDI", "PBDM", "PBOF", "PBTP", "PCAX", "PCBT", "PCOF", "PCON", "PCTP", "PDIA", "PDIS", "PLAX",
    "POFF", "PRAD", "PTCD", "PTCP", "PTCPOS", "PTDM", "PWID", "PXBS", "PXLE", "PXTS", "PYBS",
    "PYLE", "PYTS", "PZAXI", "PZLE", "PARA", "PARAM",
    "UNIPAR", // loop/profile/negative geometry definitions。
    "NAPP", "NGMR", "SJUS", "ORRF", "PTOF", "VXREF", "CLFL", "JUSL", "NUMB", "RPRO",
    "TUFL", // 可见性、负实体和布尔生成开关。
    "OBST", "NEG", "POSI", "BOOL",
    // 顶点/坐标：SPVE/SVER/PVER 等顶点改坐标时 modified_attrs 为 PX/PY/PZ。
    "PX", "PY", "PZ", "DX", "DY", // 定位变体、朝向 Y/Z 轴分量与弯角。
    "POSL", "POSS", "POSE", "NPOS", "CPOS", "YDIR", "ZDIR", "BANG",
];

/// 属性 → 效果的事实源之一：五张**手写**表，按效果分组声明，组间顺序不再携带语义。
pub const ATTRIBUTE_EFFECT_TABLES: &[(&[&str], AttributeEffect)] = &[
    (DATA_ONLY_ATTR_NAMES, AttributeEffect::DataOnly),
    (STRUCTURAL_ATTR_NAMES, AttributeEffect::StructuralMembership),
    (TRANSFORM_ONLY_ATTR_NAMES, AttributeEffect::TransformOnly),
    (DEPENDENCY_CASCADE_ATTR_NAMES, AttributeEffect::DependencyCascade),
    (DIRECT_GEOMETRY_ATTR_NAMES, AttributeEffect::DirectGeometry),
];

/// 第六张效果表：E3D 字典里设计变化码 DCHC ∈ {1, 2, 4}、而上面五张手写表**一个都没登记**的
/// 来源是 core 自己的口径：字典 DCHC 非 0 的属性，Core3D `change/EVALAT`（`0x1022C679`）会为它排重画
///   运行库 schema 判为 `ELEMENT` 引用的名字（`STAREF ENDREF JOIS JOIE CFRA PFRE …`）。后者此前
/// - `direct_geometry`：其余 DCHC = 4 的名字（尺寸 / 表示 / 可见性 / 楼梯栏杆桥架族 …）。
/// `dictionary_change_class_attr_names.json`，随源码入库、编译期嵌入；手抄 217 个名字必漂。
/// 钉「与字典快照的差集为空」，[`tests::attribute_effect_tables_have_no_duplicate_names`]
#[derive(Debug, Deserialize)]
pub struct DictionaryChangeClassAttrNames {
    /// DCHC = 1 / 2，或 DCHC = 4 且 schema `att_type == ELEMENT` → [`AttributeEffect::DependencyCascade`]。
    pub dependency_cascade: Vec<String>,
    /// 其余 DCHC = 4 → [`AttributeEffect::DirectGeometry`]。
    pub direct_geometry: Vec<String>,
}

impl DictionaryChangeClassAttrNames {
    /// 两侧合起来的 `(名字, 效果)`，供合并进查找表与守卫测试逐名核对。
    pub fn entries(&self) -> impl Iterator<Item = (&str, AttributeEffect)> + '_ {
        self.dependency_cascade
            .iter()
            .map(|name| (name.as_str(), AttributeEffect::DependencyCascade))
            .chain(
                self.direct_geometry
                    .iter()
                    .map(|name| (name.as_str(), AttributeEffect::DirectGeometry)),
            )
    }
}

/// 嵌入的第六张表（见 [`DictionaryChangeClassAttrNames`]），懒解析一次。
pub fn dictionary_change_class_attr_names() -> &'static DictionaryChangeClassAttrNames {
    static TABLE: OnceLock<DictionaryChangeClassAttrNames> = OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str(include_str!("dictionary_change_class_attr_names.json"))
            .expect("dictionary_change_class_attr_names.json 随源码入库，必须是合法 JSON")
    })
}

/// 合并后的查找表，懒加载一次：五张手写表在前，第六张（字典生成）表只补空位——两边按构造
fn attribute_effects() -> &'static HashMap<&'static str, AttributeEffect> {
    static TABLE: OnceLock<HashMap<&'static str, AttributeEffect>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table: HashMap<&'static str, AttributeEffect> = ATTRIBUTE_EFFECT_TABLES
            .iter()
            .flat_map(|(names, effect)| names.iter().map(move |name| (*name, *effect)))
            .collect();
        for (name, effect) in dictionary_change_class_attr_names().entries() {
            table.entry(name).or_insert(effect);
        }
        table
    })
}

/// 归一化属性名：去掉 `att.` 前缀与限定段，大写。
pub fn normalize_attribute_name(raw_name: &str) -> String {
    raw_name
        .trim()
        .trim_start_matches("att.")
        .trim_start_matches("ATT.")
        .split('.')
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase()
}

/// 细粒度效果分类：查 [`ATTRIBUTE_EFFECT_TABLES`] 合并出的映射，未命中则 `Unknown`。
pub fn classify_attribute_effect(raw_name: &str) -> AttributeEffect {
    let name = normalize_attribute_name(raw_name);
    if let Some(effect) = attribute_effects().get(name.as_str()) {
        return *effect;
    }
    // `PARA1`/`PARAM7` 这类带序号的参数变体不逐个登记，按前缀归入几何输入。
    if name.starts_with("PARA") {
        return AttributeEffect::DirectGeometry;
    }
    AttributeEffect::Unknown
}

/// 带 att_meta 提示的效果分类（A2 · ELEMENT 自动级联）。
/// `is_reference` 由调用方从 `aios_e3d_record::attr_types` 提供；仅当 `classify_attribute_effect` 返回 `Unknown` 时归入 `DependencyCascade`。
pub fn classify_attribute_effect_with_meta(raw_name: &str, is_reference: bool) -> AttributeEffect {
    let base = classify_attribute_effect(raw_name);
    if is_reference && matches!(base, AttributeEffect::Unknown) {
        AttributeEffect::DependencyCascade
    } else {
        base
    }
}

/// 某属性名是否为**引用类型**（`attlib.dat` 中的 `ELEMENT` / `ELEMENT_ARRAY`）——A2 ELEMENT 自动级联的数据源。
pub fn attribute_is_reference(dictionary: &e3d_attlib::AttlibData, raw_name: &str) -> bool {
    aios_e3d_record::attr_types::is_reference_attr(dictionary, &normalize_attribute_name(raw_name))
}

/// 三态分类（向后兼容）：由细粒度效果归约——DataOnly→KnownNeutral、Unknown→Unknown、其余→AffectsModel。
pub fn classify_attribute_model_impact(raw_name: &str) -> AttributeModelImpact {
    match classify_attribute_effect(raw_name) {
        AttributeEffect::DataOnly => AttributeModelImpact::KnownNeutral,
        AttributeEffect::Unknown => AttributeModelImpact::Unknown,
        _ => AttributeModelImpact::AffectsModel,
    }
}

/// 保留的 Core3D 原始设计变化码（DCHC，字段 596407）。
/// （UDA、伪属性）返回 `None`。
pub fn raw_dchc_code(raw_name: &str) -> Option<i32> {
    match normalize_attribute_name(raw_name).as_str() {
        "REDRAW" => Some(4),
        "INTUBE" => Some(1),
        name => dchc_change_classes().get(name).copied(),
    }
}

/// E3D 属性字典的 DCHC 快照：由 `output/gen_dchc_fixture.py` 从字典导出
/// （`output/noun_attr_fields.json`，ADR-008）提炼为 `dchc_change_classes.json`
fn dchc_change_classes() -> &'static HashMap<String, i32> {
    static TABLE: OnceLock<HashMap<String, i32>> = OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str(include_str!("dchc_change_classes.json"))
            .expect("dchc_change_classes.json 随源码入库，必须是合法 JSON")
    })
}

/// 暴露 E3D 属性字典 DCHC 快照，供 `datacenter_read_set` 计算名称口径纯元数据名单。
pub(crate) fn dchc_change_classes_snapshot() -> &'static HashMap<String, i32> { dchc_change_classes() }

/// E3D 字典 `PLCF` 字段（652066）的快照：`change/IDCHNG`（Core3D `0x1022E302`）在读 DCHC 之后
/// 由 `output/gen_dchc_fixture.py` 与 DCHC 同批导出为 `plcf_flags.json`，随源码入库。
pub fn raw_plcf(raw_name: &str) -> Option<bool> {
    let name = normalize_attribute_name(raw_name);
    dchc_change_classes()
        .contains_key(&name)
        .then(|| plcf_flagged_names().contains(name.as_str()))
}

/// E3D 字典 `WNOEVT` 字段（299311034）：core `putAtt` 流程里 **DCHC 之前的第一道门**——
/// 名单由 `attlib.dat` 纯离线解出（`e3d_attlib::dict::AttrDict` / `output/gen_wnoevt_flags.py`，
/// 解 DCHC 4270/4270 · PLCF 58/58 逐条校准后同批导出 `wnoevt_flags.json` 随源码入库）。E3D 3.1 全字典
pub fn attribute_no_event(raw_name: &str) -> bool {
    wnoevt_no_event_names().contains(&normalize_attribute_name(raw_name))
}

/// gen-model 侧的模型面读点模块（开发计划 2026-09-15 D2 / S5）：目录求值入口、房间、结构连接、电缆端点、
/// direct 窗口规划器与刚体前移。生成读取集合的第二半从这些文件里扫（第一半是 e3d-model 整个 `src`，
/// 由它自己的 `data/attribute-read-set.json` 交付）。与 `output/gen_read_set.py::GEN_MODEL_READ_MODULES`
/// 一字不差，守卫钉两边相等。
pub const GEN_MODEL_READ_MODULES: [&str; 10] = [
    "src/fast_model/cata_model.rs",
    "src/fast_model/room_model.rs",
    "src/fast_model/room_topology.rs",
    "src/fast_model/room_predicate.rs",
    "src/fast_model/room_resident.rs",
    "src/fast_model/room_sync/room_read_through.rs",
    "src/model_domain/structural_connection.rs",
    "src/model_domain/cable_endpoint.rs",
    "src/fast_model/window_root_plan.rs",
    "src/model_domain/rigid_motion.rs",
];

/// e3d-io 目录表达式求值环境（`DbElementParamEnv`）——替生成器读属性的第三处。这一侧整体**只作文档、不进判决**，
/// 进判决的只有 [`E3D_IO_DESIGN_SIDE_READS`] 点名的那几个（见 [`generation_read_set`]）。
/// 与 `gen_read_set.py::E3D_IO_CATALOGUE_EVAL_FILES` 一字不差。
pub const E3D_IO_CATALOGUE_EVAL_FILES: [&str; 7] = [
    "src/db_param_env/mod.rs",
    "src/db_param_env/gtoref.rs",
    "src/db_param_env/ispe.rs",
    "src/db_param_env/pod.rs",
    "src/db_param_env/rpro.rs",
    "src/record/catalogue_eval.rs",
    "src/record/catalogue_expr.rs",
];

/// e3d-io 目录求值环境在**设计元素**上读、而 e3d-model 与本仓模型面两半都没有收的名字——那一侧里唯一进
/// [`generation_read_set`] 的部分。与 `gen_read_set.py::E3D_IO_DESIGN_SIDE_READS` 一字不差。
/// 那一侧不能整侧投票：它字典 DCHC = 0 的名字大多只读在目录 `DATA` / `SELE` 行上（`PURP` 还是老五个元数据名
/// 之一），整侧投票等于把元数据门对这些名字关掉。所以设计侧的读点逐个点名，判据只有一条——读它的那个元素是不是
/// DESI 元素。
/// `COMPRE`（GitHub #132，e3d-io `03414fd`）：目录表达式里的 `ATTRIB POD`（管外径）在设计件自己没有 `LSTU` 时，
/// 经它的 `COMPRE` 找到被支撑的构件，再走那只构件的 `LSTU` / `HSTU` 到管子的目录件取 `PARA[2]`
/// DCHC = 0，不点名的话只改 `COMPRE` 的支撑件被元数据门放行、停在旧外径上。
pub const E3D_IO_DESIGN_SIDE_READS: [&str; 1] = ["COMPRE"];

/// `generation_read_set.json` 的形状（`output/gen_read_set.py` 生成）。
#[derive(Debug, Deserialize)]
pub struct GenerationReadSetFile {
    /// **戳**（2026-09-16 Q5）：是属性名，但源码提它只为**按名字把它排除掉**——差分层判「只动了摆放」
    /// 自己写的排除名单反过来把它挡住。真被传进 e3d-io 的按名读取口就照旧算读、照旧回到 `names`，
    pub stamp_literals: Vec<String>,
    /// e3d-model `data/attribute-read-set.json` 的 `names` 原样一份——守卫钉它与
    /// `e3d_model::attribute_read_set()` 逐名相等，两个仓的产物漂开就红。
    pub e3d_model: Vec<String>,
    /// gen-model 模型面模块的读点。
    pub gen_model: ReadSetSide,
    /// e3d-io 目录求值环境的读点，`vote == false`；其中在设计元素上读的那几个另列在
    /// [`ReadSetSide::design_side_names`]，进判决。
    pub e3d_io_catalogue_eval: ReadSetSide,
    /// **判决用的那一份**：`e3d_model ∪ gen_model.names ∪ e3d_io_catalogue_eval.design_side_names`。
    pub names: Vec<String>,
}

/// 读取集合的一侧：扫了哪些文件、读到哪些属性名、还见到哪些不是属性也不是 noun 的大写字面量。
#[derive(Debug, Deserialize)]
pub struct ReadSetSide {
    /// 是否参与 [`generation_read_set`] 那一票（缺省参与）。
    #[serde(default = "default_true")]
    pub vote: bool,
    /// 相对各自 crate 根的文件路径。
    pub files: Vec<String>,
    /// 属性名（在字典 ∪ 运行库 schema 里、或直接传进 e3d-io 读取口的大写字面量），升序。
    pub names: Vec<String>,
    /// `names` 里**在设计元素上读**、因此进 [`generation_read_set`] 那一票的名字，升序。只有不投票的那一侧
    /// （e3d-io 目录求值）用它——整侧不投票，设计侧的读点逐个点名（[`E3D_IO_DESIGN_SIDE_READS`]，GitHub #132）；
    #[serde(default)]
    pub design_side_names: Vec<String>,
    /// 既不是属性名也不是字典 noun 的大写字面量，升序（让守卫分清「新冒出的」与「早知道不是属性的」）。
    pub non_attribute_literals: Vec<String>,
}

fn default_true() -> bool { true }

/// 嵌入的 `generation_read_set.json`，懒解析一次。
pub fn generation_read_set_file() -> &'static GenerationReadSetFile {
    static FILE: OnceLock<GenerationReadSetFile> = OnceLock::new();
    FILE.get_or_init(|| {
        serde_json::from_str(include_str!("generation_read_set.json"))
            .expect("generation_read_set.json 随源码入库，必须是合法 JSON")
    })
}

/// **生成读取集合**（开发计划 2026-09-15 D2 / S5）：模型生成器会读到的属性名——e3d-model 整个 `src`
/// 出现的属性名字面量 ∪ gen-model 模型面模块（[`GEN_MODEL_READ_MODULES`]）出现的属性名字面量，
/// 按最宽口径扫（多收只少跳一次、漏收是一张停在旧形状上的网格）。
/// 本轮（S5）只交付产物与护栏，判决还没换。2026-09-15：138 个名字（2026-09-19 重生成后 139——e3d-model 09-18
/// 老五个元数据名 `NAME DESC PURP FUNC LCHKDA` 一个都不在。
/// e3d-io 目录求值环境读到的名字（`e3d_io_catalogue_eval`，`ANGL RADI HEIG DESP UNIPAR` 与目录侧
/// `DATA.PURP/DKEY/NUMB`、`SELE.QUES/ANSW/MAXA/TANS`）整侧**不进这一票**：设计侧那几个大多 DCHC ≠ 0 或已在
/// e3d-model 一侧，DCHC = 0 的那些大多只在目录元素上读，而元数据门只跑 DESI 窗口。**例外逐个点名**
/// （[`E3D_IO_DESIGN_SIDE_READS`]，产物的 `e3d_io_catalogue_eval.design_side_names`，GitHub #132）：它在**设计元素**
/// 上读、别的两半又没收的名字进这一票——今天只有 `COMPRE`（支撑件的管外径经它找到被支撑的构件），2026-11-11 进票，
pub fn generation_read_set() -> &'static HashSet<String> {
    static SET: OnceLock<HashSet<String>> = OnceLock::new();
    SET.get_or_init(|| generation_read_set_file().names.iter().cloned().collect())
}

/// 生成器是否读这个属性名（归一化后查 [`generation_read_set`]）。
pub fn generation_reads_attribute(raw_name: &str) -> bool {
    generation_read_set().contains(&normalize_attribute_name(raw_name))
}

/// `plcf_flags.json` 里 `PLCF == 1` 的属性名集合，懒解析一次。
fn plcf_flagged_names() -> &'static HashSet<String> {
    #[derive(Deserialize)]
    struct PlcfFlags {
        names: Vec<String>,
    }
    static TABLE: OnceLock<HashSet<String>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let flags: PlcfFlags = serde_json::from_str(include_str!("plcf_flags.json"))
            .expect("plcf_flags.json 随源码入库，必须是合法 JSON");
        flags.names.into_iter().collect()
    })
}

/// `wnoevt_flags.json` 里 `WNOEVT == 1` 的属性名集合（事件门），懒解析一次。
/// 与 DCHC/PLCF 同批由 `output/gen_wnoevt_flags.py`（及 `e3d_attlib::dict`）从 `attlib.dat` 导出。
fn wnoevt_no_event_names() -> &'static HashSet<String> {
    #[derive(Deserialize)]
    struct WnoevtFlags {
        names: Vec<String>,
    }
    static TABLE: OnceLock<HashSet<String>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let flags: WnoevtFlags = serde_json::from_str(include_str!("wnoevt_flags.json"))
            .expect("wnoevt_flags.json 随源码入库，必须是合法 JSON");
        flags.names.into_iter().collect()
    })
}

/// 「只改了这个属性，模型一个字都不用动」的**两票**判据（direct 窗口规划器的元数据门，
/// 2026-09-08 立、2026-09-15 S6 改口径）：E3D 字典的设计变化码说它是 0（core 自己也不为它重画，
/// `IDCHNG` 门），**并且**生成器不读它（[`generation_read_set`]：e3d-model 整个 `src` 与 gen-model
/// 字典 3941 个 DCHC = 0 的名字里，读取集合挡 `BRAD CLGREF CMPR COMPRE DIR ELDATA FILL GRDREF GTYP HREF HSPE JFRE
/// 真拿来生成的输入；`COMPRE` 是 e3d-io 目录求值替生成器在设计件上读的，GitHub #132；`GRDREF` 是 REFGLN 对侧网格面；
/// 只是 category 非图形名词表里的名字，按扫描规则宽收），其余 3915 个都放行。其中 11 个被
/// 手写表登记成几何 / 级联输入（`DKEY DDPR FSPREF SCREF STYP CURD PTYP` 与 `SIZE MAXA ORRF PTOF`）：
/// 「新名字真的没人读吗」。`JFRE` 自 2026-11-06（e3d-model `222a0ef`，SJOI 梁认领）起被生成器读到，离开这一档。
/// `None`）——它是 3.1 运行库 schema 里的项目 UDA，字典按构造就不会收它，这一票不是「还没补上」而是
/// **永远不会有**。它的第一票由戳表 [`attribute_is_cache_stamp`]（e3d-model
/// 两态全等 0 红。第二票照旧问读取集合（守卫 `stamp_literals ∩ names = ∅`）。`UDA:<id>` 与任何别的字典
/// （`docs/evidence/2026-09-16-q6-spamap-denominator-audit.md` §4.1）。名单仍只有 e3d-model 那一份，这里不点名。
pub fn attribute_is_metadata_only(raw_name: &str) -> bool {
    // WNOEVT 事件门（DCHC 之前的第一道门）：core 对置位属性不发任何变更事件，
    if attribute_no_event(raw_name) {
        return true;
    }
    // 分组成员指针门（在 DCHC 之前）：`GPREF` 改的是「这个分组收录谁」，不是几何输入。
    // 它拿不到 DCHC 票（隐式属性，`desvir.dat` 声明、字典与运行库 schema 都不收），
    if attribute_is_group_member_pointer(raw_name) {
        return true;
    }
    (raw_dchc_code(raw_name) == Some(0) || attribute_is_cache_stamp(raw_name))
        && !generation_reads_attribute(raw_name)
}

/// 分组成员指针：`GPREF`，GPITEM 指向被收录元素的隐式属性。
/// 它自己的 owner 链决定，一分不动（`group_membership.rs` 模块文档与计划
/// 为什么不进效果表 [`DATA_ONLY_ATTR_NAMES`]：`GPREF` 是隐式属性，`desvir.dat` 2.10
pub fn attribute_is_group_member_pointer(raw_name: &str) -> bool { normalize_attribute_name(raw_name) == "GPREF" }

/// 这个名字是不是**戳**（e3d-model `element_diff::PLACEMENT_STAMP_ATTRIBUTES`：`CACHID`，2026-09-19 起还有 `SPAMAP`）：
/// 应用随图形 / 空间索引重建写的簿记计数，不是设计变更。归一化后按名查；名单只有 e3d-model 那一份，
/// 读取集合产物的 `stamp_literals` 与它逐名相等（守卫钉两边）。
pub fn attribute_is_cache_stamp(raw_name: &str) -> bool {
    let name = normalize_attribute_name(raw_name);
    e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES
        .iter()
        .any(|stamp| *stamp == name)
}

/// 老名单（2026-09-08 至 S6 之前的元数据门）：效果表 [`AttributeEffect::DataOnly`] **且** 字典 DCHC = 0，
/// 恰好 `NAME DESC PURP FUNC LCHKDA`。S6 起它不再决定放不放行（那是 [`attribute_is_metadata_only`]），
/// （e3d-model [`NoModelTier`]），让「门变宽以后多省了多少」在回执上读得出来。
pub fn attribute_is_curated_metadata(raw_name: &str) -> bool {
    classify_attribute_effect(raw_name) == AttributeEffect::DataOnly
        && raw_dchc_code(raw_name) == Some(0)
}

/// 判断一个 `:Name` 形态的 UDA 在 `UdaCatalog` 里是否明确定义为**非数值型**（GitHub #331）。
/// 的通道是目录表达式 `ParamEnv::uda_number`（`e3d-io::db_param_env::uda_value_number` /
/// `e3d-model::hvac_tube::uda_value_number`），它只对数值型（`REAL` / `INT` 等，例如
/// `:HXYsize`）返回数，对 `TEXT` / `TEXTAR` / `WORD` / `WORDAR` / `LOG` / `REF` 恒返 `None`。
/// 数值型 UDA（如 `:HXYsize`）、无字典、字典未定义、或旧式无名 `UDA:<id>` 一律返回 `false`（保守触发）。
pub fn uda_is_non_numeric_metadata(raw_name: &str, uda_catalog: Option<&e3d_io::uda_catalog::UdaCatalog>) -> bool {
    let Some(bare) = raw_name.trim().strip_prefix(':') else {
        return false;
    };
    if bare.is_empty() {
        return false;
    }
    let Some(catalog) = uda_catalog else {
        return false;
    };
    let defs = catalog.by_name(bare);
    !defs.is_empty()
        && defs.iter().all(|def| {
            def.value_type.as_deref().is_some_and(|vt| {
                matches!(
                    vt.trim().to_ascii_uppercase().as_str(),
                    "TEXT" | "TEXTAR" | "WORD" | "WORDAR" | "LOG" | "REF"
                )
            })
        })
}

/// 一次改动的全部属性名过元数据门的结论：`None` = 至少一个属性没拿到两票（或一个属性都没有），
/// 照常上卷；`Some(档)` = 全部放行，档位按 [`attribute_is_curated_metadata`] 分——全在老名单里是
pub fn metadata_only_tier<'a>(names: impl IntoIterator<Item = &'a str>) -> Option<NoModelTier> {
    metadata_only_tier_with_uda(names, None)
}

/// [`metadata_only_tier`] 的带 UDA 字典版（GitHub #331）：除原有两票规则外，对 `:Name` 形态且在
/// `uda_catalog` 中全部同名定义均为非数值型（`TEXT`/`WORD`/`LOG`/`REF`）的 UDA 放行归入
/// [`NoModelTier::UnreadAttribute`]；数值型 UDA（如 `:HXYsize`）与未知 UDA 照旧保守拒放。
pub fn metadata_only_tier_with_uda<'a>(
    names: impl IntoIterator<Item = &'a str>,
    uda_catalog: Option<&e3d_io::uda_catalog::UdaCatalog>,
) -> Option<NoModelTier> {
    let mut tier: Option<NoModelTier> = None;
    let mut any = false;
    for name in names {
        if !attribute_is_metadata_only(name) && !uda_is_non_numeric_metadata(name, uda_catalog) {
            return None;
        }
        any = true;
        if attribute_is_cache_stamp(name) {
            continue;
        }
        tier = Some(match tier {
            Some(NoModelTier::UnreadAttribute) => NoModelTier::UnreadAttribute,
            _ if attribute_is_curated_metadata(name) => NoModelTier::MetadataOnly,
            _ => NoModelTier::UnreadAttribute,
        });
    }
    any.then(|| tier.unwrap_or(NoModelTier::CacheStamp))
}

pub(crate) fn element_diff_metadata_tier_with_uda(
    diff: &e3d_model::element_diff::ElementDiff,
    uda_catalog: Option<&e3d_io::uda_catalog::UdaCatalog>,
) -> Option<NoModelTier> {
    if diff.type_changed.is_some()
        || diff.owner_changed.is_some()
        || diff.members.is_some()
        || diff.opaque
    {
        return None;
    }
    metadata_only_tier_with_uda(diff.attributes.iter().map(String::as_str), uda_catalog)
}

/// 属性是否命中「已知会影响模型」的分类——除 `DataOnly` 与 `Unknown` 之外的一切。
pub fn attribute_affects_model(raw_name: &str) -> bool {
    !matches!(
        classify_attribute_effect(raw_name),
        AttributeEffect::DataOnly | AttributeEffect::Unknown
    )
}

/// 收集一次修改里所有变动过的属性名（归一化 + UDA 以 `UDA:<id>` 表示）。
fn collect_modified_attribute_names(modified: &ModifiedElement) -> Vec<String> {
    let mut names = modified
        .added_attrs
        .keys()
        .chain(modified.deleted_attrs.keys())
        .chain(modified.modified_attrs.keys())
        .chain(modified.added_explicit_attrs.keys())
        .chain(modified.deleted_explicit_attrs.keys())
        .chain(modified.modified_explicit_attrs.keys())
        .map(|name| normalize_attribute_name(name))
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    names.extend(
        modified
            .added_uda_attrs
            .keys()
            .chain(modified.deleted_uda_attrs.keys())
            .chain(modified.modified_uda_attrs.keys())
            .map(|id| format!("UDA:{id}")),
    );
    names.sort();
    names.dedup();
    names
}

/// 汇总一次操作的效果（宁多勿漏），并保留原始 DCHC code。
///   拿到两票的记 `DataOnly`、不排工作，哪怕手写表把它登记在别处；没拿到的按效果表归类：
///   （DirectGeometry/DependencyCascade/StructuralMembership/Unknown，含 `UDA:*`）记重生成；
/// - `None` → 无动作。
/// `model_skip_unread_attribute_changes` 已退役）——预览与窗口规划器因此天然同口径，
pub fn classify_operation_effects(dictionary: &e3d_attlib::AttlibData, op: &EleOperationData) -> OperationEffectSummary {
    classify_operation_effects_with(op, |name| attribute_is_reference(dictionary, name))
}

fn classify_operation_effects_with(op: &EleOperationData, is_reference: impl Fn(&str) -> bool) -> OperationEffectSummary {
    let mut summary = OperationEffectSummary::default();
    match &op.detail {
        EleOperationDetail::Add(_) | EleOperationDetail::Deleted => {
            summary.impact_regen = true;
            summary.effects.push(AttributeEffect::StructuralMembership);
        }
        EleOperationDetail::None => {}
        EleOperationDetail::Modified(modified) => {
            summary.qualified_changes = modified.qualified_attribute_changes();
            if let Some((old, new)) = &modified.children_changed {
                // G3：成员/顺序差分按 `primaryList` 门控（core.dll 只对 primaryList 类型做
                summary.children_delta = gated_children_delta(&modified.noun, old, new);
                summary.impact_regen = true;
                summary.effects.push(AttributeEffect::StructuralMembership);
            }
            let changed = collect_modified_attribute_names(modified);
            summary.changed_attributes = changed.clone();

            // 无法确认改了什么（如非 detail 解析导致属性差异为空）→ 保守重生成。
            if changed.is_empty() && !summary.impact_regen {
                summary.impact_regen = true;
                summary.effects.push(AttributeEffect::Unknown);
            }
            let mut dchc: Option<i32> = None;
            for name in &changed {
                let effect = if name.starts_with("UDA:") {
                    AttributeEffect::Unknown
                } else if attribute_is_metadata_only(name) {
                    // 「不影响模型」是**少算**方向，判据与 direct 窗口规划器的元数据门
                    // （`window_root_plan::change_metadata_tier`）共用同一道两票（字典 DCHC=0 ∧
                    // 生成器不读）：门放行的名字这里也不排工作，哪怕手写表把它登记成几何 /
                    AttributeEffect::DataOnly
                } else {
                    // A2：未命中静态清单的引用属性(att_type=ELEMENT)→DependencyCascade（进级联反查）。
                    classify_attribute_effect_with_meta(name, is_reference(name))
                };
                if let Some(code) = raw_dchc_code(name) {
                    dchc = Some(dchc.map_or(code, |c| c.max(code)));
                }
                match effect {
                    // 效果表说是元数据、两票却没拿全的，规划器照旧上卷整根重算，这里就不能报
                    AttributeEffect::DataOnly if !attribute_is_metadata_only(name) => {
                        summary.impact_regen = true;
                    }
                    AttributeEffect::DataOnly => {}
                    AttributeEffect::TransformOnly if is_loop_container_noun(&modified.noun) => {
                        // A point/vertex's local POS is an input of its owner's
                        // mesh, not a standalone instance transform.
                        summary.impact_regen = true;
                    }
                    AttributeEffect::TransformOnly => summary.impact_transform = true,
                    AttributeEffect::DirectGeometry
                    | AttributeEffect::DependencyCascade
                    | AttributeEffect::StructuralMembership
                    | AttributeEffect::Unknown => summary.impact_regen = true,
                }
                if !summary.effects.contains(&effect) {
                    summary.effects.push(effect);
                }
            }
            summary.max_dchc = dchc;
        }
    }
    summary.effects.sort();
    summary.effects.dedup();
    summary
}

/// 判定一次操作应如何处理模型（宁多勿漏）：由 [`classify_operation_effects`] 归约为三态动作。
pub fn classify_operation_impact(op: &EleOperationData) -> OperationImpact {
    // The action does not distinguish Unknown from DependencyCascade: both regenerate.
    // Only the detailed classification needs the project's reference dictionary.
    classify_operation_effects_with(op, |_| false).impact()
}

/// Core3D R13 / T2c 第一批：这个已知 noun 的变化只会制造模型队列噪音。
pub fn noun_is_no_geometry_model_entry(noun: &str) -> bool {
    let noun = noun.trim().to_ascii_uppercase();
    let Some(caps) = crate::noun_dict::default_noun_capabilities().get(&noun) else {
        return false;
    };
    if is_loop_container_noun(&noun)
        || matches!(noun.as_str(), "WORL" | "WORLD" | "SITE" | "ZONE" | "FTUB")
    {
        return false;
    }
    !crate::model_domain::generation_root::noun_is_significant(&noun)
        && !crate::model_domain::generation_root::noun_is_primitive(&noun)
        && !caps.geomset
        && !caps.extrusion
        && caps.graphics_behaviour.unwrap_or(0) == 0
}

/// 是否为 loop/坐标辅助类型（LOOP/PLOO/VERT/PAVE、*DATU 等）：这些自身不是
/// 几何生成根，需上溯到非容器 owner（如 PANE/EXTR/WALL/GENSEC）再重生成。
pub use crate::e3d_direct::primitives::is_loop_container_noun;

pub fn named_attr_refno(value: &NamedAttrValue) -> Option<RefnoEnum> {
    let refno = match value {
        NamedAttrValue::RefU64Type(r) => RefnoEnum::from(*r),
        NamedAttrValue::RefnoEnumType(r) => *r,
        _ => return None,
    };
    refno.is_valid().then_some(refno)
}

/// Extract the OLD and NEW OWNER references from a modify op (element relocation).
/// Returns `(old_owner, new_owner)`; either side is `None` when not present.
/// Non-modify ops always return `(None, None)`.
pub fn owner_change(op: &EleOperationData) -> (Option<RefnoEnum>, Option<RefnoEnum>) {
    let EleOperationDetail::Modified(modified) = &op.detail else {
        return (None, None);
    };
    let mut old_owner = None;
    let mut new_owner = None;
    for (name, (old, new)) in modified
        .modified_attrs
        .iter()
        .chain(&modified.modified_explicit_attrs)
    {
        if normalize_attribute_name(name) == "OWNER" {
            old_owner = named_attr_refno(old);
            new_owner = named_attr_refno(new);
        }
    }
    for (name, old) in modified
        .deleted_attrs
        .iter()
        .chain(&modified.deleted_explicit_attrs)
    {
        if normalize_attribute_name(name) == "OWNER" {
            old_owner = named_attr_refno(old);
        }
    }
    for (name, new) in modified
        .added_attrs
        .iter()
        .chain(&modified.added_explicit_attrs)
    {
        if normalize_attribute_name(name) == "OWNER" {
            new_owner = named_attr_refno(new);
        }
    }
    (old_owner, new_owner)
}

/// 提取一次修改里 OWNER 属性的新旧引用（元素被搬迁时，新旧 owner 两侧都需重生成）。
pub fn changed_owner_refnos(op: &EleOperationData) -> Vec<RefnoEnum> {
    let (old, new) = owner_change(op);
    old.into_iter().chain(new).collect()
}

// ── core.dll DB_UserChanges 六变化桶（P2 · G1/G2/G3）─────────────────────────

/// core.dll `DB_UserChanges` 的六个变化桶（对象偏移升序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ChangeBucket {
    /// +0：`elementCreated(elem)` —— 新建的元素本身。
    Created,
    /// +8：`elementDeleted(elem)` —— 删除的元素本身。
    Deleted,
    /// +16：`elementIncluded(elem, owner)` —— 因 OWNER 变化被搬迁的元素本身。
    Moved,
    /// +24：`elementCreated` 写其 owner；`elementIncluded` 写**新旧两个** owner；
    MemberChanged,
    /// +32：`elementReordered(member)` —— primaryList 成员表里位置变化（码 == 3）的成员。
    Reordered,
    /// +40：`attributeModified(elem, attr, qual)` —— 普通属性变化的元素本身。
    Modified,
}

impl ChangeBucket {
    /// 全部六个桶（顺序 = core.dll `DB_UserChanges` 对象偏移升序）。
    pub const ALL: [ChangeBucket; 6] = [
        ChangeBucket::Created,
        ChangeBucket::Deleted,
        ChangeBucket::Moved,
        ChangeBucket::MemberChanged,
        ChangeBucket::Reordered,
        ChangeBucket::Modified,
    ];
}

/// 一个 `Add` 操作里新元素的 owner（G2：新建元素时其 owner 必须记 MemberChanged，
/// 时返回 `None`。
pub fn added_owner(op: &EleOperationData) -> Option<RefnoEnum> {
    let EleOperationDetail::Add(ele) = &op.detail else {
        return None;
    };
    let direct = RefnoEnum::from(ele.owner);
    if direct.is_valid() {
        return Some(direct);
    }
    let from_map = ele.att_map().get_owner();
    from_map.is_valid().then_some(from_map)
}

fn push_bucket(out: &mut Vec<(ChangeBucket, RefnoEnum)>, bucket: ChangeBucket, refno: RefnoEnum) {
    if refno.is_valid() && !out.contains(&(bucket, refno)) {
        out.push((bucket, refno));
    }
}

/// 一次元素操作产生的 `(桶, refno)` 分配，忠实于 core.dll `DB_UserChanges` 写入语义
pub fn user_change_buckets(op: &EleOperationData) -> Vec<(ChangeBucket, RefnoEnum)> {
    let mut out: Vec<(ChangeBucket, RefnoEnum)> = Vec::new();
    let refno = RefnoEnum::from(op.refno);
    match &op.detail {
        EleOperationDetail::Add(_) => {
            push_bucket(&mut out, ChangeBucket::Created, refno);
            if let Some(owner) = added_owner(op) {
                push_bucket(&mut out, ChangeBucket::MemberChanged, owner);
            }
        }
        EleOperationDetail::Deleted => {
            push_bucket(&mut out, ChangeBucket::Deleted, refno);
        }
        EleOperationDetail::None => {}
        EleOperationDetail::Modified(modified) => {
            let (old_owner, new_owner) = owner_change(op);
            if old_owner.is_some() || new_owner.is_some() {
                push_bucket(&mut out, ChangeBucket::Moved, refno);
                if let Some(o) = old_owner {
                    push_bucket(&mut out, ChangeBucket::MemberChanged, o);
                }
                if let Some(n) = new_owner {
                    push_bucket(&mut out, ChangeBucket::MemberChanged, n);
                }
            }
            // 非 OWNER 的普通属性变化 → Modified(elem)（attributeModified）。
            let has_non_owner_attr = collect_modified_attribute_names(modified)
                .iter()
                .any(|name| name != "OWNER");
            if has_non_owner_attr {
                push_bucket(&mut out, ChangeBucket::Modified, refno);
            }
            // primaryList 成员表变化：owner 元素本身 → MemberChanged
            if let Some((old, new)) = &modified.children_changed {
                if gated_children_delta(&modified.noun, old, new).is_some() {
                    push_bucket(&mut out, ChangeBucket::MemberChanged, refno);
                }
            }
        }
    }
    out
}

const CORE_PRIMARY_LIST_SNAPSHOT_JSON: &str =
    include_str!("../../tests/fixtures/core-primary-list-e3d31.json");

#[derive(Deserialize)]
struct CorePrimaryListSnapshot {
    nouns: HashMap<String, bool>,
}

static CORE_PRIMARY_LIST_SNAPSHOT: LazyLock<CorePrimaryListSnapshot> = LazyLock::new(|| {
    serde_json::from_str(CORE_PRIMARY_LIST_SNAPSHOT_JSON)
        .unwrap_or_else(|error| panic!("embedded core primaryList snapshot is invalid: {error}"))
});

fn primary_list_snapshot_value(noun: &str) -> Option<bool> {
    let normalized = noun.trim().to_ascii_uppercase();
    CORE_PRIMARY_LIST_SNAPSHOT.nouns.get(&normalized).copied()
}

/// `DB_Noun::primaryList(noun)` 的离线提示（G3 门控数据源）。
/// 快照覆盖 `noun_flags.json` 的全部 1931 个 noun，没有 unknown（2026-08-28 起）。
/// 此前那 52 个「core 未返回字段值」是**读取通道的假象**——旧通道
/// 换成 core 自己导出的 `DB_Noun::findNoun` 之后 52 个全部解析，且**全部为
/// `noun_flags.json` 之外的类型，不再是读不出来的类型。
pub fn primary_list_hint(noun: &str) -> bool {
    match primary_list_snapshot_value(noun) {
        Some(value) => value,
        None => true,
    }
}

/// 成员/顺序差分，按 `primaryList` **显式**门控（纯函数）：非 primaryList 类型
/// （`primary_list == false`）返回 `None`（不产生成员/顺序事件），primaryList 类型
pub fn classify_children_delta_gated(old: &RefU64Vec, new: &RefU64Vec, primary_list: bool) -> Option<ChildrenDelta> {
    primary_list.then(|| classify_children_delta(old, new))
}

/// 生产路径的成员/顺序差分：用 [`primary_list_hint`] 门控 [`classify_children_delta_gated`]。
pub fn gated_children_delta(noun: &str, old: &RefU64Vec, new: &RefU64Vec) -> Option<ChildrenDelta> {
    classify_children_delta_gated(old, new, primary_list_hint(noun))
}

#[cfg(test)]
pub(crate) fn fixture_dictionary() -> &'static e3d_attlib::AttlibData {
    static FIXTURE: std::sync::OnceLock<e3d_attlib::AttlibData> = std::sync::OnceLock::new();
    FIXTURE.get_or_init(|| {
        let pack = e3d_io::SchemaPack::open_version(e3d_io::bundled_schema_root(), "e3d31").unwrap();
        e3d_attlib::AttlibData::parse_file(pack.attlib().unwrap()).unwrap()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet, HashMap};

    #[test]
    fn the_first_no_geometry_entry_batch_is_exactly_the_evidenced_1272_nouns() {
        let mut nouns = crate::noun_dict::default_noun_capabilities()
            .iter()
            .filter(|caps| noun_is_no_geometry_model_entry(&caps.noun_name))
            .map(|caps| caps.noun_name.as_str())
            .collect::<Vec<_>>();
        nouns.sort_unstable();
        assert_eq!(nouns.len(), 1272);
        for expected in ["DB", "PIPE"] {
            assert!(nouns.contains(&expected), "{expected} 是已知无几何普通 noun，应进入第一批");
        }
        for protected in ["ZONE", "PAVE", "FTUB", "TUBE", "EQUI", "BOX"] {
            assert!(!nouns.contains(&protected), "{protected} 有根语义、几何代理、significant 或 primitive，必须保留");
        }
        assert!(!noun_is_no_geometry_model_entry("UNKNOWN_FUTURE_NOUN"));
    }

    fn modified_operation(attr_name: &str) -> EleOperationData { modified_operation_with_attrs(&[attr_name]) }

    fn modified_operation_with_attrs(attr_names: &[&str]) -> EleOperationData {
        let mut modified_attrs = HashMap::new();
        for attr_name in attr_names {
            modified_attrs.insert(
                (*attr_name).to_string(),
                (NamedAttrValue::StringType("old".into()), NamedAttrValue::StringType("new".into())),
            );
        }
        EleOperationData::new(
            aios_core::RefU64((7997u64 << 32) | 1),
            1,
            EleOperationDetail::Modified(ModifiedElement {
                current_data: Default::default(),
                added_attrs: Default::default(),
                deleted_attrs: Default::default(),
                modified_attrs,
                added_explicit_attrs: Default::default(),
                deleted_explicit_attrs: Default::default(),
                modified_explicit_attrs: Default::default(),
                added_uda_attrs: Default::default(),
                deleted_uda_attrs: Default::default(),
                modified_uda_attrs: Default::default(),
                noun: "DAMP".to_string(),
                children_changed: None,
            }),
        )
    }

    fn set_operation_noun(op: &mut EleOperationData, noun: &str) {
        if let EleOperationDetail::Modified(modified) = &mut op.detail {
            modified.noun = noun.to_string();
        }
    }

    #[test]
    fn pipe_spec_reference_regenerates_but_name_only_skips_model_work() {
        for attr_name in ["SPRE", "SPREF", "PSPREF"] {
            let op = modified_operation(attr_name);
            assert_eq!(
                classify_operation_impact(&op),
                OperationImpact::Regen,
                "{attr_name} must regenerate the pipe delivery unit"
            );
            assert_eq!(
                classify_operation_effects(fixture_dictionary(), &op).effects,
                vec![AttributeEffect::DependencyCascade],
                "{attr_name} must participate in reverse-reference cascade"
            );
        }
        assert_eq!(classify_attribute_effect("FSPREF"), AttributeEffect::DependencyCascade);
        assert!(attribute_is_metadata_only("FSPREF"));
        assert_eq!(classify_operation_impact(&modified_operation("FSPREF")), OperationImpact::Skip);
        assert_eq!(
            classify_operation_impact(&modified_operation("NAME")),
            OperationImpact::Skip,
            "NAME is persisted and reflected in the tree without regenerating geometry"
        );
    }

    #[test]
    fn structural_part_edits_route_to_the_expected_incremental_work() {
        for attr_name in ["FRAD", "HEIG", "DESP"] {
            assert_eq!(
                classify_operation_impact(&modified_operation(attr_name)),
                OperationImpact::Regen,
                "{attr_name} changes FLOOR/WALL geometry"
            );
        }
        assert_eq!(
            classify_operation_impact(&modified_operation("POS")),
            OperationImpact::TransformOnly,
            "moving a structural part only needs an instance transform update"
        );
        assert_eq!(
            classify_operation_effects(fixture_dictionary(), &modified_operation("SPRE")).effects,
            vec![AttributeEffect::DependencyCascade],
            "changing a WALL/STWALL profile reference must regenerate catalogue dependants"
        );
        assert_eq!(
            classify_operation_impact(&modified_operation("NAME")),
            OperationImpact::Skip,
            "renaming a structural part updates the tree without rebuilding geometry"
        );
        for attr_name in ["GTYP", "SPRE", "BANG", "DRNS", "DRNE", "FRAD"] {
            assert_eq!(
                classify_operation_impact(&modified_operation(attr_name)),
                OperationImpact::Regen,
                "{attr_name} changes GENSEC profile or sweep geometry"
            );
        }
    }

    #[test]
    fn metadata_only_changes_are_known_neutral() {
        for name in [
            "NAME", "DESC", "PURP", "FUNC", "CACHID", "LCHKDA", "att.NAME", "att.DESC",
        ] {
            assert!(!attribute_affects_model(name), "{name}");
            assert_eq!(classify_attribute_model_impact(name), AttributeModelImpact::KnownNeutral, "{name}");
        }
    }

    #[test]
    fn transform_catalogue_topology_and_dimensions_affect_model() {
        for name in [
            "POS", "ORI", "OWNER", "children", "att.CATR", "SPRE", "DIAM", "XLEN", "HREF", "DDPR",
            "PRTREF", "HEIG", "PARA", "PARAM1",
        ] {
            assert!(attribute_affects_model(name), "{name}");
        }
    }

    #[test]
    fn unknown_attribute_is_conservative() {
        assert_eq!(classify_attribute_model_impact("SOME_WEIRD_ATTR"), AttributeModelImpact::Unknown);
    }

    #[test]
    fn effects_are_classified() {
        assert_eq!(classify_attribute_effect("NAME"), AttributeEffect::DataOnly);
        assert_eq!(classify_attribute_effect("att.POS"), AttributeEffect::TransformOnly);
        assert_eq!(classify_attribute_effect("DIAM"), AttributeEffect::DirectGeometry);
        assert_eq!(classify_attribute_effect("HEIG"), AttributeEffect::DirectGeometry);
        assert_eq!(classify_attribute_effect("CATR"), AttributeEffect::DependencyCascade);
        assert_eq!(classify_attribute_effect("PRTREF"), AttributeEffect::DependencyCascade);
        assert_eq!(classify_attribute_effect("OWNER"), AttributeEffect::StructuralMembership);
        assert_eq!(classify_attribute_effect("WHATEVER_X"), AttributeEffect::Unknown);
    }

    #[test]
    fn curated_attribute_tables_map_to_their_declared_effects_and_actions() {
        for name in DATA_ONLY_ATTR_NAMES {
            assert_eq!(classify_attribute_effect(name), AttributeEffect::DataOnly, "{name}");
            let expected = if attribute_is_metadata_only(name) {
                OperationImpact::Skip
            } else {
                OperationImpact::Regen
            };
            assert_eq!(classify_operation_impact(&modified_operation(name)), expected, "{name}");
        }
        for name in TRANSFORM_ONLY_ATTR_NAMES {
            assert_eq!(classify_attribute_effect(name), AttributeEffect::TransformOnly, "{name}");
            assert_eq!(classify_operation_impact(&modified_operation(name)), OperationImpact::TransformOnly, "{name}");
        }
        for name in STRUCTURAL_ATTR_NAMES {
            assert_eq!(classify_attribute_effect(name), AttributeEffect::StructuralMembership, "{name}");
            assert_eq!(classify_operation_impact(&modified_operation(name)), OperationImpact::Regen, "{name}");
        }
        for name in DEPENDENCY_CASCADE_ATTR_NAMES {
            assert_eq!(classify_attribute_effect(name), AttributeEffect::DependencyCascade, "{name}");
            let expected = if attribute_is_metadata_only(name) {
                OperationImpact::Skip
            } else {
                OperationImpact::Regen
            };
            assert_eq!(classify_operation_impact(&modified_operation(name)), expected, "{name}");
        }
    }

    #[test]
    fn core_user_change_kinds_and_effect_precedence_are_total() {
        let added = EleOperationData::new(
            aios_core::RefU64((7997u64 << 32) | 2),
            1,
            EleOperationDetail::Add(Default::default()),
        );
        let deleted = EleOperationData::new(
            aios_core::RefU64((7997u64 << 32) | 3),
            1,
            EleOperationDetail::Deleted,
        );
        let none = EleOperationData::new(
            aios_core::RefU64((7997u64 << 32) | 4),
            1,
            EleOperationDetail::None,
        );
        assert_eq!(classify_operation_impact(&added), OperationImpact::Regen);
        assert_eq!(classify_operation_impact(&deleted), OperationImpact::Regen);
        assert_eq!(classify_operation_impact(&none), OperationImpact::Skip);
        let empty_modified = modified_operation_with_attrs(&[]);
        let empty_summary = classify_operation_effects(fixture_dictionary(), &empty_modified);
        assert_eq!(empty_summary.impact(), OperationImpact::Regen);
        assert_eq!(empty_summary.effects, vec![AttributeEffect::Unknown]);
        let mixed = classify_operation_effects(fixture_dictionary(), &modified_operation_with_attrs(&["NAME", "POS", "DIAM"]));
        assert_eq!(mixed.impact(), OperationImpact::Regen);
        assert!(mixed.effects.contains(&AttributeEffect::DataOnly));
        assert!(mixed.effects.contains(&AttributeEffect::TransformOnly));
        assert!(mixed.effects.contains(&AttributeEffect::DirectGeometry));
        let data_and_transform = classify_operation_effects(fixture_dictionary(), &modified_operation_with_attrs(&["NAME", "ORI"]));
        assert_eq!(data_and_transform.impact(), OperationImpact::TransformOnly);
    }

    #[test]
    fn children_and_uda_changes_conservatively_regenerate() {
        let mut children = modified_operation("NAME");
        if let EleOperationDetail::Modified(modified) = &mut children.detail {
            modified.children_changed = Some(Default::default());
        }
        let children_summary = classify_operation_effects(fixture_dictionary(), &children);
        assert_eq!(children_summary.impact(), OperationImpact::Regen);
        assert!(children_summary.effects.contains(&AttributeEffect::StructuralMembership));
        let mut uda = modified_operation_with_attrs(&[]);
        if let EleOperationDetail::Modified(modified) = &mut uda.detail {
            modified.added_uda_attrs.insert(42, NamedAttrValue::StringType("custom geometry input".into()));
        }
        let uda_summary = classify_operation_effects(fixture_dictionary(), &uda);
        assert_eq!(uda_summary.impact(), OperationImpact::Regen);
        assert_eq!(uda_summary.changed_attributes, vec!["UDA:42"]);
        assert_eq!(uda_summary.effects, vec![AttributeEffect::Unknown]);
    }

    #[test]
    fn point_container_position_regenerates_parent_geometry() {
        let mut op = modified_operation("POS");
        set_operation_noun(&mut op, "POIN");
        assert_eq!(classify_operation_impact(&op), OperationImpact::Regen);
        set_operation_noun(&mut op, "DAMP");
        assert_eq!(classify_operation_impact(&op), OperationImpact::TransformOnly);
    }

    #[test]
    fn hvac_component_attribute_changes_follow_the_update_contract() {
        assert_eq!(classify_attribute_effect("DESP"), AttributeEffect::DependencyCascade, "DESP 是设计参数依赖，改它要重生成");
        for noun in ["DAMP", "STRT", "TRNS", "BATT", "BEND"] {
            assert!(!is_loop_container_noun(noun), "{noun} 不是点容器，POS 应走便宜的 transform 路径");
            let mut desp = modified_operation("DESP");
            set_operation_noun(&mut desp, noun);
            assert_eq!(classify_operation_impact(&desp), OperationImpact::Regen, "{noun} DESP 改动必须重生成");
            for attr in ["POS", "ORI"] {
                let mut moved = modified_operation(attr);
                set_operation_noun(&mut moved, noun);
                assert_eq!(
                    classify_operation_impact(&moved),
                    OperationImpact::TransformOnly,
                    "{noun} {attr} 只需更新 world transform"
                );
            }
            let mut renamed = modified_operation("NAME");
            set_operation_noun(&mut renamed, noun);
            assert_eq!(classify_operation_impact(&renamed), OperationImpact::Skip, "{noun} 改名是 DataOnly");
        }
    }

    /// U-T3：电缆桥架路由/材料的变化分类。`POINTR`/`RPATH` 是点容器（noun_caps `point=true`），
    /// POINTR 位移；`CTMTRL` 成员表变化（NEW/DELETE CTSTRA，T-03/T-04）也必须 Regen。
    #[test]
    fn cable_tray_route_and_material_changes_regenerate() {
        for noun in ["POINTR", "RPATH"] {
            assert!(is_loop_container_noun(noun), "{noun} 应是点容器（其 POS 是属主几何输入）");
            let mut moved = modified_operation("POS");
            set_operation_noun(&mut moved, noun);
            assert_eq!(classify_operation_impact(&moved), OperationImpact::Regen, "{noun} POS 必须重生成属主几何");
        }
        use aios_core::pdms_types::{RefU64, RefU64Vec};
        let mut members = modified_operation_with_attrs(&[]);
        set_operation_noun(&mut members, "CTMTRL");
        if let EleOperationDetail::Modified(modified) = &mut members.detail {
            modified.children_changed = Some((
                RefU64Vec(vec![RefU64(1), RefU64(2)]),
                RefU64Vec(vec![RefU64(1), RefU64(2), RefU64(3)]),
            ));
        }
        assert_eq!(classify_operation_impact(&members), OperationImpact::Regen, "CTMTRL 成员表增减（增删 CTSTRA）必须重生成");
    }

    #[test]
    fn child_list_change_distinguishes_reorder_from_membership() {
        use aios_core::pdms_types::{RefU64, RefU64Vec};
        let mut reordered = modified_operation_with_attrs(&[]);
        if let EleOperationDetail::Modified(modified) = &mut reordered.detail {
            modified.children_changed = Some((RefU64Vec(vec![RefU64(1), RefU64(2)]), RefU64Vec(vec![RefU64(2), RefU64(1)])));
        }
        assert_eq!(classify_operation_effects(fixture_dictionary(), &reordered).children_delta, Some(ChildrenDelta::Reordered));
        let mut membership = modified_operation_with_attrs(&[]);
        if let EleOperationDetail::Modified(modified) = &mut membership.detail {
            modified.children_changed = Some((RefU64Vec(vec![RefU64(1), RefU64(2)]), RefU64Vec(vec![RefU64(1), RefU64(3)])));
        }
        assert_eq!(classify_operation_effects(fixture_dictionary(), &membership).children_delta, Some(ChildrenDelta::MemberChanged));
    }

    #[test]
    fn b_evt_01_owner_change_records_move_and_both_owner_membership() {
        let old = aios_core::RefU64((7997u64 << 32) | 10);
        let new = aios_core::RefU64((7997u64 << 32) | 20);
        let mut op = modified_operation_with_attrs(&[]);
        if let EleOperationDetail::Modified(m) = &mut op.detail {
            m.modified_attrs.insert("OWNER".into(), (NamedAttrValue::RefU64Type(old), NamedAttrValue::RefU64Type(new)));
        }
        let elem = RefnoEnum::from(op.refno);
        let buckets = user_change_buckets(&op);
        assert!(buckets.contains(&(ChangeBucket::Moved, elem)), "moved element must enter Moved: {buckets:?}");
        assert!(
            buckets.contains(&(ChangeBucket::MemberChanged, RefnoEnum::from(old))),
            "old owner must enter MemberChanged: {buckets:?}"
        );
        assert!(
            buckets.contains(&(ChangeBucket::MemberChanged, RefnoEnum::from(new))),
            "new owner must enter MemberChanged: {buckets:?}"
        );
        assert!(
            !buckets.iter().any(|(b, _)| *b == ChangeBucket::Modified),
            "pure OWNER change must not enter Modified: {buckets:?}"
        );
    }

    #[test]
    fn b_evt_02_created_element_records_owner_membership() {
        use aios_e3d_record::ele_data::EleData;
        let elem = aios_core::RefU64((7997u64 << 32) | 7);
        let owner = aios_core::RefU64((7997u64 << 32) | 55);
        let mut ele = EleData::default();
        ele.owner = owner;
        let op = EleOperationData::new(elem, 1, EleOperationDetail::Add(ele));
        assert_eq!(added_owner(&op), Some(RefnoEnum::from(owner)));
        let buckets = user_change_buckets(&op);
        assert!(
            buckets.contains(&(ChangeBucket::Created, RefnoEnum::from(elem))),
            "new element must enter Created: {buckets:?}"
        );
        assert!(
            buckets.contains(&(ChangeBucket::MemberChanged, RefnoEnum::from(owner))),
            "created element's owner must enter MemberChanged: {buckets:?}"
        );
    }

    #[test]
    fn b_evt_03_member_diff_only_runs_for_primary_list_types() {
        use aios_core::pdms_types::{RefU64, RefU64Vec};
        let old = RefU64Vec(vec![RefU64(1), RefU64(2)]);
        let reordered = RefU64Vec(vec![RefU64(2), RefU64(1)]);
        assert_eq!(classify_children_delta_gated(&old, &reordered, true), Some(ChildrenDelta::Reordered));
        assert_eq!(classify_children_delta_gated(&old, &reordered, false), None);
        // 生产提示来自 core.dll 快照：DAMP=true，TP=false。ROD 曾经是 52 个「读不出
        assert!(primary_list_hint("DAMP"));
        assert!(primary_list_hint(" damp "));
        assert!(!primary_list_hint("TP"));
        assert!(!primary_list_hint("ROD"));
        assert!(primary_list_hint("NOT-A-NOUN"));
        assert_eq!(gated_children_delta("DAMP", &old, &reordered), Some(ChildrenDelta::Reordered));
        assert_eq!(gated_children_delta("TP", &old, &reordered), None);
        let mut non_primary = modified_operation("NAME");
        set_operation_noun(&mut non_primary, "TP");
        if let EleOperationDetail::Modified(modified) = &mut non_primary.detail {
            modified.children_changed = Some((old.clone(), reordered.clone()));
        }
        assert!(
            user_change_buckets(&non_primary)
                .iter()
                .all(|(bucket, _)| *bucket != ChangeBucket::MemberChanged)
        );
        let mut primary = non_primary;
        set_operation_noun(&mut primary, "DAMP");
        assert!(
            user_change_buckets(&primary)
                .iter()
                .any(|(bucket, _)| *bucket == ChangeBucket::MemberChanged)
        );
    }

    fn each_rs_file(dir: &std::path::Path, visit: &mut impl FnMut(&std::path::Path, &str)) {
        let entries = std::fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("读取目录 {} 失败: {error}", dir.display()));
        for entry in entries {
            let path = entry.expect("目录项不可读").path();
            if path.is_dir() {
                each_rs_file(&path, visit);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let text = std::fs::read_to_string(&path)
                    .unwrap_or_else(|error| panic!("读取 {} 失败: {error}", path.display()));
                visit(&path, &text);
            }
        }
    }

    /// 记录（`kind == 3` → `elementReordered(member)`），我们的 `classify_children_delta`
    #[test]
    fn the_reordered_bucket_has_no_producer_and_no_consumer() {
        let own_source = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/model_domain/model_impact.rs"));
        let bucket = concat!("ChangeBucket::", "Reordered");
        assert_eq!(own_source.matches(bucket).count(), 1, "model_impact.rs 里这个桶的提及数变了：它今天只列在 ALL 数组里、没有任何产出点，见 ADR-032 边界 A");
        let src_root = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
        let mut consumers: Vec<String> = Vec::new();
        each_rs_file(&src_root, &mut |path, text| {
            if !path.ends_with("model_impact.rs") && text.contains(bucket) {
                consumers.push(path.display().to_string());
            }
        });
        assert!(consumers.is_empty(), "有人开始消费 Reordered 桶了（{consumers:?}）：它今天恒为空，见 ADR-032 边界 A");
    }

    #[test]
    fn core_primary_list_snapshot_is_complete_and_self_consistent() {
        let snapshot: serde_json::Value = serde_json::from_str(CORE_PRIMARY_LIST_SNAPSHOT_JSON).unwrap();
        assert_eq!(snapshot["schema"], 1);
        assert_eq!(snapshot["field_id"], 297853135);
        assert_eq!(snapshot["core_sha256"], "668783707a924c343759e99e8676fa8482d14987f4d83f10a83246001a7f5c18");
        assert_eq!(snapshot["count"], 1931);
        assert_eq!(snapshot["resolved_count"], 1931);
        assert_eq!(snapshot["unknown_count"], 0);
        assert_eq!(snapshot["true_count"], 1142);
        assert_eq!(snapshot["false_count"], 789);
        let nouns = snapshot["nouns"].as_object().unwrap();
        let unknown = snapshot["unknown"].as_array().unwrap();
        assert_eq!(nouns.len(), 1931);
        assert!(
            unknown.is_empty(),
            "the 52 unknowns were a read-channel artefact; a refreshed snapshot that \
             brings them back means the exporter regressed onto db_get_element_info"
        );
        assert_eq!(
            nouns
                .values()
                .filter(|value| value.as_bool() == Some(true))
                .count(),
            1142
        );
        assert_eq!(
            nouns
                .values()
                .filter(|value| value.as_bool() == Some(false))
                .count(),
            789
        );

        // shape "unknown" can still take.
        assert_eq!(primary_list_snapshot_value("NOT-A-NOUN"), None);
        assert!(primary_list_hint("NOT-A-NOUN"));
    }

    #[test]
    fn b_evt_04_reorder_and_membership_are_distinct_but_both_regenerate() {
        use aios_core::pdms_types::{RefU64, RefU64Vec};
        let base = RefU64Vec(vec![RefU64(1), RefU64(2)]);
        let reordered = RefU64Vec(vec![RefU64(2), RefU64(1)]);
        let membership = RefU64Vec(vec![RefU64(1), RefU64(3)]);
        assert_eq!(classify_children_delta(&base, &reordered), ChildrenDelta::Reordered);
        assert_eq!(classify_children_delta(&base, &membership), ChildrenDelta::MemberChanged);
        assert_ne!(classify_children_delta(&base, &reordered), classify_children_delta(&base, &membership));
        for new in [reordered, membership] {
            let mut op = modified_operation_with_attrs(&[]);
            if let EleOperationDetail::Modified(m) = &mut op.detail {
                m.children_changed = Some((base.clone(), new));
            }
            assert_eq!(
                classify_operation_impact(&op),
                OperationImpact::Regen,
                "child-list change must regenerate the parent generation root"
            );
        }
    }

    #[test]
    fn array_attribute_effect_retains_changed_qualifier() {
        let mut op = modified_operation_with_attrs(&[]);
        if let EleOperationDetail::Modified(modified) = &mut op.detail {
            modified.modified_attrs.insert(
                "PARA".into(),
                (NamedAttrValue::F32VecType(vec![1.0, 2.0, 3.0]), NamedAttrValue::F32VecType(vec![1.0, 9.0, 3.0])),
            );
        }
        let summary = classify_operation_effects(fixture_dictionary(), &op);
        assert_eq!(summary.qualified_changes, vec![("PARA".into(), 2)]);
        assert_eq!(summary.impact(), OperationImpact::Regen);
    }

    #[test]
    fn all_dictionary_geometry_nouns_follow_the_same_update_contract() {
        let classifier = crate::noun_dict::default_noun_classifier();
        let geometry_nouns: BTreeSet<String> = classifier
            .primitive_nouns().into_iter().chain(classifier.geomset_nouns()).chain(classifier.extrusion_nouns()).collect();
        assert_eq!(classifier.len(), 1931, "dabacon noun snapshot drifted");
        assert_eq!(geometry_nouns.len(), 395, "primitive∪geomset∪extrusion snapshot drifted");
        for noun in geometry_nouns {
            let mut rename = modified_operation("NAME");
            set_operation_noun(&mut rename, &noun);
            assert_eq!(classify_operation_impact(&rename), OperationImpact::Skip, "{noun}: NAME must remain data-only");
            let mut moved = modified_operation("POS");
            set_operation_noun(&mut moved, &noun);
            let expected = if is_loop_container_noun(&noun) {
                OperationImpact::Regen
            } else {
                OperationImpact::TransformOnly
            };
            assert_eq!(classify_operation_impact(&moved), expected, "{noun}: POS must follow point-vs-instance semantics");
            let mut geometry = modified_operation("DIAM");
            set_operation_noun(&mut geometry, &noun);
            assert_eq!(
                classify_operation_impact(&geometry),
                OperationImpact::Regen,
                "{noun}: direct geometry input must regenerate"
            );
        }
    }

    #[test]
    fn owner_move_retains_both_membership_sides() {
        let old = aios_core::RefU64((7997u64 << 32) | 10);
        let new = aios_core::RefU64((7997u64 << 32) | 20);
        let mut op = modified_operation_with_attrs(&[]);
        if let EleOperationDetail::Modified(modified) = &mut op.detail {
            modified.modified_attrs.insert(
                "OWNER".into(),
                (NamedAttrValue::RefU64Type(old), NamedAttrValue::RefU64Type(new)),
            );
        }
        assert_eq!(owner_change(&op), (Some(RefnoEnum::from(old)), Some(RefnoEnum::from(new))));
        assert_eq!(changed_owner_refnos(&op), vec![RefnoEnum::from(old), RefnoEnum::from(new)]);
        assert_eq!(classify_operation_impact(&op), OperationImpact::Regen);
    }

    #[test]
    fn explicit_owner_move_retains_both_membership_sides() {
        let old = aios_core::RefU64((7997u64 << 32) | 10);
        let new = aios_core::RefU64((7997u64 << 32) | 20);
        let mut op = modified_operation_with_attrs(&[]);
        if let EleOperationDetail::Modified(modified) = &mut op.detail {
            modified.modified_explicit_attrs.insert(
                "OWNER".into(),
                (NamedAttrValue::RefU64Type(old), NamedAttrValue::RefU64Type(new)),
            );
        }
        assert_eq!(owner_change(&op), (Some(RefnoEnum::from(old)), Some(RefnoEnum::from(new))));
        assert_eq!(changed_owner_refnos(&op), vec![RefnoEnum::from(old), RefnoEnum::from(new)]);
        assert_eq!(classify_operation_impact(&op), OperationImpact::Regen);
    }

    #[test]
    fn all_dictionary_nouns_have_a_total_incremental_update_policy() {
        let capabilities = crate::noun_dict::default_noun_capabilities();
        let nouns = capabilities
            .iter()
            .filter_map(|caps| {
                let noun = caps.noun_name.trim().to_ascii_uppercase();
                (!noun.is_empty()).then_some(noun)
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(nouns.len(), 1931, "dabacon noun snapshot drifted");
        for noun in nouns {
            let mut metadata = modified_operation("NAME");
            set_operation_noun(&mut metadata, &noun);
            assert_eq!(classify_operation_impact(&metadata), OperationImpact::Skip, "{noun}: metadata-only");
            let mut transform = modified_operation("POS");
            set_operation_noun(&mut transform, &noun);
            let expected = if is_loop_container_noun(&noun) {
                OperationImpact::Regen
            } else {
                OperationImpact::TransformOnly
            };
            assert_eq!(
                classify_operation_impact(&transform),
                expected,
                "{noun}: point positions regenerate their owner geometry"
            );
            let mut structure = modified_operation("OWNER");
            set_operation_noun(&mut structure, &noun);
            assert_eq!(classify_operation_impact(&structure), OperationImpact::Regen, "{noun}: owner move");
            let mut unknown = modified_operation("UNCLASSIFIED_MODEL_INPUT");
            set_operation_noun(&mut unknown, &noun);
            assert_eq!(
                classify_operation_impact(&unknown),
                OperationImpact::Regen,
                "{noun}: unknown attributes must conservatively regenerate"
            );
        }
    }

    #[test]
    fn every_non_significant_point_container_is_skipped_as_a_generation_root() {
        let point_nouns = crate::noun_dict::default_noun_capabilities().point_nouns();
        assert_eq!(point_nouns.len(), 44, "dabacon point capability drifted");
        let mut core_significant = Vec::new();
        for noun in &point_nouns {
            assert!(is_loop_container_noun(noun), "{noun}: point container must roll up to its real geometry owner");
            if crate::model_domain::generation_root::core_significant_bit(noun) == Some(true) {
                core_significant.push(noun.clone());
            }
        }
        assert_eq!(core_significant, vec!["AIDTEX".to_string()], "AIDTEX is the only point container core calls significant");
        assert!(!is_loop_container_noun("BOX"));
    }

    #[test]
    fn datum_coordinate_helpers_regenerate_their_owner_geometry() {
        for noun in ["JLDATU", "PLDATU", "ENDATU"] {
            assert!(is_loop_container_noun(noun), "{noun}");
            let mut moved = modified_operation("POS");
            set_operation_noun(&mut moved, noun);
            assert_eq!(
                classify_operation_impact(&moved),
                OperationImpact::Regen,
                "{noun} coordinates are inputs of the owner geometry"
            );
        }
    }

    #[test]
    fn effect_affects_model_only_excludes_data_only() {
        assert!(!AttributeEffect::DataOnly.affects_model());
        for e in [
            AttributeEffect::TransformOnly,
            AttributeEffect::DirectGeometry,
            AttributeEffect::DependencyCascade,
            AttributeEffect::StructuralMembership,
            AttributeEffect::Unknown,
        ] {
            assert!(e.affects_model(), "{e:?}");
        }
    }

    fn runtime_attribute_names() -> BTreeSet<String> {
        aios_e3d_record::attr_types::all_attr_types(fixture_dictionary())
            .keys()
            .map(|name| name.trim().to_ascii_uppercase())
            .filter(|name| !name.is_empty())
            .collect()
    }

    /// （见 [`raw_dchc_code`] / `dchc_change_classes.json`）。快照入库后本函数
    /// 对账测试从此不再依赖未入库的 `output/noun_attr_fields.json`，任何环境都必跑。
    fn dictionary_change_classes() -> Option<BTreeMap<String, i64>> {
        Some(
            dchc_change_classes()
                .iter()
                .map(|(name, code)| (name.clone(), i64::from(*code)))
                .collect(),
        )
    }

    #[test]
    fn curated_tables_are_reconciled_against_the_runtime_schema() {
        let runtime = runtime_attribute_names();
        if runtime.is_empty() {
            return; // 无 schema 的环境软跳过
        }
        let unmatched = |table: &[&str]| -> String {
            table
                .iter()
                .map(|n| n.to_ascii_uppercase())
                .filter(|n| !runtime.contains(n))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ")
        };
        assert!(
            unmatched(TRANSFORM_ONLY_ATTR_NAMES).is_empty(),
            "走便宜路径的属性必须真实存在，否则等于白写：{}",
            unmatched(TRANSFORM_ONLY_ATTR_NAMES)
        );
        // 白写，而是**把真属性挡在减免之外还看不出来**——`FUNCTION` 就这么躺了很久（字典与
        // descriptor 表都没有这个名字，真名是 `FUNC`），旧断言还把它当既成事实钉住。
        assert!(
            unmatched(DATA_ONLY_ATTR_NAMES).is_empty(),
            "判为纯元数据的属性必须真实存在，否则真名那条反而落 Unknown 整根重算：{}",
            unmatched(DATA_ONLY_ATTR_NAMES)
        );
        assert_eq!(unmatched(STRUCTURAL_ATTR_NAMES), "CHILDREN, LEVEL, NOUN");
        assert_eq!(
            unmatched(DEPENDENCY_CASCADE_ATTR_NAMES),
            "CONN, DDANGLE, DDHEIGHT, DDRADIUS, GMREF, \
             IPARAM, PVER, RDIR, SPREF"
        );

        let direct = unmatched(DIRECT_GEOMETRY_ATTR_NAMES);
        assert_eq!(direct.split(", ").count(), 30, "DIRECT_GEOMETRY 对不上 attlib 语义表的条目数漂移：{direct}");
        for noun_name in ["POHE", "POLYHE", "SEXT", "SPVE", "SCTN", "STWALL"] {
            assert!(!direct.contains(noun_name), "{noun_name} 是 noun 名死分支，2026-07-26 已从清单移除，不应回流");
        }
    }

    #[test]
    fn attribute_effect_tables_have_no_duplicate_names() {
        let mut seen: BTreeMap<&str, AttributeEffect> = BTreeMap::new();
        let mut duplicates = Vec::new();
        for (names, effect) in ATTRIBUTE_EFFECT_TABLES {
            for name in *names {
                if let Some(previous) = seen.insert(name, *effect) {
                    duplicates.push(format!("{name}({previous:?} vs {effect:?})"));
                }
            }
        }
        for (name, effect) in dictionary_change_class_attr_names().entries() {
            if let Some(previous) = seen.insert(name, effect) {
                duplicates.push(format!("{name}({previous:?} vs {effect:?} [字典表])"));
            }
        }
        assert!(duplicates.is_empty(), "同一属性出现在多张效果表里：{}", duplicates.join(", "));
    }

    #[test]
    fn dictionary_change_class_table_covers_every_unregistered_nonzero_attribute() {
        let curated: BTreeSet<&str> = ATTRIBUTE_EFFECT_TABLES
            .iter()
            .flat_map(|(names, _)| names.iter().copied())
            .collect();
        let expected: BTreeSet<&str> = dchc_change_classes()
            .iter()
            .filter(|(name, code)| matches!(code, 1 | 2 | 4) && !curated.contains(name.as_str()))
            .map(|(name, _)| name.as_str())
            .collect();
        let table = dictionary_change_class_attr_names();
        let actual: BTreeSet<&str> = table.entries().map(|(name, _)| name).collect();
        let missing: Vec<&str> = expected.difference(&actual).copied().collect();
        let stale: Vec<&str> = actual.difference(&expected).copied().collect();
        assert!(
            missing.is_empty() && stale.is_empty(),
            "字典表与快照的差集不为空，重跑 output/gen_dchc_fixture.py：快照有、表没有 {missing:?}；表有、快照没有 {stale:?}"
        );
        assert_eq!(actual.len(), table.dependency_cascade.len() + table.direct_geometry.len(), "两侧之间有重名");
        assert_eq!(actual.len(), 217, "第六张表条数漂移");
        for side in [&table.dependency_cascade, &table.direct_geometry] {
            assert!(
                side.windows(2).all(|pair| pair[0] < pair[1]),
                "第六张表两侧必须严格升序：{side:?}"
            );
        }
        for name in ["HZAXI", "LHEA", "LTAI", "TZAXI"] {
            assert!(
                table.dependency_cascade.iter().any(|n| n == name),
                "{name} 是 DCHC=1/2 的头尾连通属性，必须在 dependency_cascade 侧"
            );
        }
        for name in &table.direct_geometry {
            assert_eq!(raw_dchc_code(name), Some(4), "{name} 在几何侧却不是 DCHC=4");
        }
        for name in &table.dependency_cascade {
            assert!(
                matches!(raw_dchc_code(name), Some(1 | 2 | 4)),
                "{name} 的 DCHC 不在 {{1,2,4}} 里"
            );
        }
    }

    #[test]
    fn dictionary_change_class_table_maps_to_its_declared_effects_and_actions() {
        for (name, effect) in dictionary_change_class_attr_names().entries() {
            assert_eq!(classify_attribute_effect(name), effect, "{name}");
            assert_eq!(classify_operation_impact(&modified_operation(name)), OperationImpact::Regen, "{name}");
            assert!(!attribute_is_metadata_only(name), "{name}");
        }
    }

    #[test]
    fn dictionary_change_class_table_routes_schema_references_to_the_cascade_side() {
        if runtime_attribute_names().is_empty() {
            return; // 无 schema 的环境软跳过
        }
        let table = dictionary_change_class_attr_names();
        for name in &table.direct_geometry {
            assert!(!attribute_is_reference(fixture_dictionary(), name), "{name} 是 schema ELEMENT 引用，却登记在几何侧——重跑生成脚本");
        }
        for name in &table.dependency_cascade {
            let head_or_tail = matches!(raw_dchc_code(name), Some(1 | 2));
            assert!(
                head_or_tail || attribute_is_reference(fixture_dictionary(), name),
                "{name} 既不是 DCHC=1/2 也不是 ELEMENT 引用，不该在级联侧"
            );
        }
        for (name, effect) in table.entries() {
            assert_eq!(
                classify_attribute_effect_with_meta(name, attribute_is_reference(fixture_dictionary(), name)),
                effect,
                "{name}: 带 / 不带 meta 的分类必须同答"
            );
        }
        assert_eq!(table.dependency_cascade.len(), 23);
        for name in ["STAREF", "ENDREF", "JOIS", "JOIE", "CFRA", "PFRE"] {
            assert!(
                table.dependency_cascade.iter().any(|n| n == name),
                "{name} 是 core EVALAT 规则里点过名的引用属性，应在级联侧"
            );
        }
    }

    #[test]
    fn direct_geometry_table_maps_to_its_declared_effect_and_action() {
        for name in DIRECT_GEOMETRY_ATTR_NAMES {
            assert_eq!(classify_attribute_effect(name), AttributeEffect::DirectGeometry, "{name}");
            let expected = if attribute_is_metadata_only(name) {
                OperationImpact::Skip
            } else {
                OperationImpact::Regen
            };
            assert_eq!(classify_operation_impact(&modified_operation(name)), expected, "{name}");
        }
    }

    #[test]
    fn numbered_parameter_variants_fall_back_to_the_prefix_rule() {
        for name in ["PARA1", "PARAM7", "PARAXYZ"] {
            assert_eq!(classify_attribute_effect(name), AttributeEffect::DirectGeometry, "{name}");
        }
    }

    #[test]
    fn exemption_tables_match_the_dictionary_change_class() {
        let Some(dchc) = dictionary_change_classes() else {
            return; // 未导出字典的环境软跳过
        };
        for name in DATA_ONLY_ATTR_NAMES {
            if let Some(code) = dchc.get(&name.to_ascii_uppercase()) {
                assert_eq!(*code, 0, "{name} 被判为 DataOnly（完全跳过），字典却给了设计变化码 {code}");
            }
        }
        for name in TRANSFORM_ONLY_ATTR_NAMES {
            assert_eq!(
                dchc.get(&name.to_ascii_uppercase()).copied(),
                Some(3),
                "{name} 走 world-transform 便宜路径，但它不在内核位姿类（DCHC=3）里"
            );
        }
        let pose_class = dchc
            .iter()
            .filter(|(_, code)| **code == 3)
            .map(|(name, _)| name.as_str())
            .collect::<BTreeSet<_>>();
        assert_eq!(pose_class, BTreeSet::from(["BFORI", "ORI", "POS"]), "内核位姿类成员漂移，TRANSFORM_ONLY 的取值范围需要重新评估");
    }

    #[test]
    fn runtime_noun_attribute_pairs_respect_dictionary_change_classes() {
        let Some(dchc) = dictionary_change_classes() else {
            return; // 未导出字典的环境软跳过
        };
        let attrs = aios_e3d_record::attr_types::all_attr_types(fixture_dictionary());
        let mut total = 0usize;
        let mut compared = 0usize;
        for name in attrs.keys() {
            let name = name.trim().to_ascii_uppercase();
            if name.is_empty() {
                continue;
            }
            total += 1;
            let Some(code) = dchc.get(&name) else {
                continue;
            };
            compared += 1;
            let effect = classify_attribute_effect_with_meta(&name, attribute_is_reference(fixture_dictionary(), &name));
            if *code != 0 {
                assert_ne!(effect, AttributeEffect::DataOnly, "{name}: DCHC={code} 不能被完全跳过");
            }
            if effect == AttributeEffect::TransformOnly {
                assert_eq!(*code, 3, "{name}: 只有 DCHC=3 才能走纯位姿便宜路径");
            }
        }
        assert!(total > 4_000, "运行时 attribute 数过少: {total}");
        assert!(compared > 3_500, "与活字典 DCHC 可比的 attribute 数过少: {compared}/{total}");
    }

    #[test]
    fn dchc_codes_cover_forced_and_dictionary_snapshot() {
        assert_eq!(raw_dchc_code("REDRAW"), Some(4));
        assert_eq!(raw_dchc_code("INTUBE"), Some(1));
        assert_eq!(raw_dchc_code("POS"), Some(3));
        assert_eq!(raw_dchc_code("HBOR"), Some(1));
        assert_eq!(raw_dchc_code("NAME"), Some(0));
        assert_eq!(raw_dchc_code("DIAM"), Some(4));
        // 字典没有的（UDA、未知名）仍是 None。
        assert_eq!(raw_dchc_code("UDA:42"), None);
        assert_eq!(raw_dchc_code("NO_SUCH_ATTR"), None);
    }

    fn strip_test_module(source: &str) -> &str {
        let cut = source.match_indices("#[cfg(test)]").find_map(|(at, attr)| {
            source[at + attr.len()..].trim_start().starts_with("mod ").then_some(at)
        });
        cut.map_or(source, |cut| &source[..cut])
    }

    fn uppercase_literals(source: &str, out: &mut BTreeSet<String>) {
        let bytes = source.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] != b'"' {
                i += 1;
                continue;
            }
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && end - start < 8 {
                let c = bytes[end];
                let ok = if end == start {
                    c.is_ascii_uppercase()
                } else {
                    c.is_ascii_uppercase() || c.is_ascii_digit()
                };
                if !ok {
                    break;
                }
                end += 1;
            }
            if end - start >= 2 && end < bytes.len() && bytes[end] == b'"' {
                out.insert(source[start..end].to_string());
                i = end + 1;
            } else {
                i += 1;
            }
        }
    }

    /// 直接传进 e3d-io 读取口的字面量（`.get_double("X")` / `.attribute("X")` …）。
    fn direct_reader_literals(source: &str, out: &mut BTreeSet<String>) {
        const READERS: &[&str] = &[
            ".get_string(\"",
            ".get_integer(\"",
            ".get_double(\"",
            ".get_bool(\"",
            ".get_ref(\"",
            ".get_integer_array(\"",
            ".get_double_array(\"",
            ".get_ref_array(\"",
            ".get_position(\"",
            ".get_direction(\"",
            ".get_orientation(\"",
            ".get_element(\"",
            ".get_element_array(\"",
            ".attribute(\"",
            ".has_attribute(\"",
        ];
        for reader in READERS {
            let mut from = 0;
            while let Some(at) = source[from..].find(reader) {
                let open = from + at + reader.len();
                let close = source[open..]
                    .find('"')
                    .map(|o| open + o)
                    .expect("closing quote");
                out.insert(source[open..close].to_string());
                from = close;
            }
        }
    }

    fn scan_read_literals(root: &std::path::Path, files: &[String]) -> (BTreeSet<String>, BTreeSet<String>) {
        let mut literals = BTreeSet::new();
        let mut direct = BTreeSet::new();
        for file in files {
            let path = root.join(file);
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("读取 {} 失败: {error}", path.display()));
            let source = strip_test_module(&source);
            uppercase_literals(source, &mut literals);
            direct_reader_literals(source, &mut direct);
        }
        (literals, direct)
    }

    /// e3d-io 的按名读取口，它照旧落进 `names`，守卫那条「戳不许出现在 names」立刻红。
    fn classify_read_literals(
        literals: &BTreeSet<String>,
        direct: &BTreeSet<String>,
    ) -> (BTreeSet<String>, BTreeSet<String>) {
        let universe: BTreeSet<String> = dchc_change_classes().keys().cloned().chain(runtime_attribute_names()).collect();
        let nouns: BTreeSet<&str> = e3d_model::category::dictionary_noun_names().collect();
        let stamps: BTreeSet<&str> = e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES.into_iter().collect();
        let names = literals
            .iter()
            .filter(|l| {
                direct.contains(*l) || (universe.contains(*l) && !stamps.contains(l.as_str()))
            })
            .cloned().collect();
        let other = literals
            .iter()
            .filter(|l| {
                !universe.contains(*l)
                    && !direct.contains(*l)
                    && !nouns.contains(l.as_str())
                    && !stamps.contains(l.as_str())
            })
            .cloned().collect();
        (names, other)
    }

    fn sorted_set(list: &[String]) -> BTreeSet<String> {
        let set: BTreeSet<String> = list.iter().cloned().collect();
        assert_eq!(set.len(), list.len(), "名单里有重复：{list:?}");
        assert!(
            list.windows(2).all(|pair| pair[0] < pair[1]),
            "名单必须严格升序：{list:?}"
        );
        set
    }

    /// S5 护栏（gen-model 半边）：产物的三半与源码逐名相等——`e3d_model` 一半等于 e3d-model 自己嵌入的
    #[test]
    fn the_generation_read_set_mirrors_e3d_model_and_the_model_side_modules() {
        if runtime_attribute_names().is_empty() {
            return; // 无 schema 的环境软跳过
        }
        let file = generation_read_set_file();
        let e3d_model_side = sorted_set(&file.e3d_model);
        let upstream: BTreeSet<String> = e3d_model::attribute_read_set()
            .iter()
            .map(|n| n.to_string())
            .collect();
        assert_eq!(
            e3d_model_side, upstream,
            "generation_read_set.json 的 e3d_model 一半与 e3d-model data/attribute-read-set.json 漂开了，重跑 output/gen_read_set.py"
        );

        // 戳（2026-09-16 Q5）：三处名单——生成脚本的 STAMP_LITERALS（产物里这一格）、e3d-model 差分层
        // 那张表、e3d-model 自己那份产物——必须是同一份，漂开就红。
        assert_eq!(
            file.stamp_literals,
            e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES,
            "stamp_literals 与 element_diff::PLACEMENT_STAMP_ATTRIBUTES 漂开了，重跑 output/gen_read_set.py"
        );
        assert_eq!(
            file.stamp_literals,
            e3d_model::attribute_reads::attribute_read_set_file().stamp_literals,
            "两仓产物的 stamp_literals 漂开了，重跑 output/gen_read_set.py"
        );
        assert!(file.gen_model.vote);
        assert_eq!(
            file.gen_model.files,
            GEN_MODEL_READ_MODULES
                .iter()
                .map(|f| f.to_string())
                .collect::<Vec<_>>(),
            "gen_model.files 与 GEN_MODEL_READ_MODULES 不一致"
        );
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let (literals, direct) = scan_read_literals(root, &file.gen_model.files);
        let (names, other) = classify_read_literals(&literals, &direct);
        assert_eq!(sorted_set(&file.gen_model.names), names, "gen_model.names 与源码重扫不一致，重跑 output/gen_read_set.py");
        assert_eq!(
            sorted_set(&file.gen_model.non_attribute_literals),
            other,
            "gen_model.non_attribute_literals 与源码重扫不一致，重跑 output/gen_read_set.py"
        );
        assert_eq!(file.gen_model.names, ["CFRA", "CREF", "DESP", "ENDREF", "JOIE", "JOIS", "PARA", "PFRE", "ROUTND", "STAREF"]);
        assert!(file.gen_model.design_side_names.is_empty());
        // e3d-io 目录求值那一侧整体不投票，只有它在设计元素上读的那几个名字进并集（GitHub #132；
        let design_side = sorted_set(&file.e3d_io_catalogue_eval.design_side_names);
        let union: BTreeSet<String> = e3d_model_side.union(&names).chain(design_side.iter()).cloned().collect();
        assert_eq!(
            sorted_set(&file.names),
            union,
            "names 必须恰好是 e3d_model ∪ gen_model.names ∪ e3d_io_catalogue_eval.design_side_names"
        );
        assert_eq!(generation_read_set().len(), file.names.len());
        assert!(generation_reads_attribute("pos") && generation_reads_attribute(" JOIS "));
        for stamp in &file.stamp_literals {
            assert!(!generation_reads_attribute(stamp), "{stamp} 是戳却进了第二票——多半是新加了一处按名读取口，先弄清那处读是不是几何输入");
        }
    }

    /// S5 护栏（e3d-io 半边）：目录求值环境读到的名字如实记录、按同一条规则可重扫，但整侧 `vote == false`——
    /// `ATTRIB … OF PSPE OF PIPE` 的属主链 token），设计侧的 `ANGL RADI HEIG DESP` 已在 e3d-model 一侧、`UNIPAR`
    /// [`E3D_IO_DESIGN_SIDE_READS`]——那张名单上的名字进第二票（GitHub #132 的 `COMPRE` 就是这样进去的）；
    #[test]
    fn the_e3d_io_catalogue_evaluation_reads_are_documented_but_not_a_vote() {
        if runtime_attribute_names().is_empty() {
            return; // 无 schema 的环境软跳过
        }
        let file = generation_read_set_file();
        let side = &file.e3d_io_catalogue_eval;
        assert!(!side.vote, "e3d-io 目录求值的读点不进第二票（见 generation_read_set 文档）");
        assert_eq!(
            side.files,
            E3D_IO_CATALOGUE_EVAL_FILES
                .iter()
                .map(|f| f.to_string())
                .collect::<Vec<_>>()
        );
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/shared/e3d-io");
        assert!(root.join("Cargo.toml").is_file(), "e3d-io 应在 {}（Cargo.toml 的 path 依赖）", root.display());
        let (literals, direct) = scan_read_literals(&root, &side.files);
        let (names, other) = classify_read_literals(&literals, &direct);
        assert_eq!(sorted_set(&side.names), names, "重跑 output/gen_read_set.py");
        assert_eq!(sorted_set(&side.non_attribute_literals), other, "重跑 output/gen_read_set.py");
        assert_eq!(
            side.design_side_names,
            E3D_IO_DESIGN_SIDE_READS
                .iter()
                .map(|n| n.to_string())
                .collect::<Vec<_>>(),
            "design_side_names 与 E3D_IO_DESIGN_SIDE_READS 不一致，重跑 output/gen_read_set.py"
        );
        let design_side = sorted_set(&side.design_side_names);
        for name in &design_side {
            assert!(names.contains(name), "{name} 不在 e3d-io 目录求值的扫描里：E3D_IO_DESIGN_SIDE_READS 里这一条陈旧了");
            assert!(generation_reads_attribute(name), "{name} 在设计元素上读，却没进第二票");
        }
        let mut zero: Vec<&str> = side
            .names
            .iter()
            .filter(|n| raw_dchc_code(n) == Some(0))
            .map(String::as_str).collect();
        zero.sort_unstable();
        const CATALOGUE_SIDE_ZERO: [&str; 9] = ["ANSW", "CMPR", "DKEY", "MAXA", "PSPE", "PTYP", "PURP", "QUES", "TANS",];
        // 设计侧：读它的那个元素是 DESI 元素，进票。今天只有 `COMPRE`（GitHub #132）。
        let design_side_zero: Vec<&str> = design_side
            .iter()
            .map(String::as_str)
            .filter(|n| raw_dchc_code(n) == Some(0))
            .collect();
        assert_eq!(design_side_zero, ["COMPRE"]);
        for name in CATALOGUE_SIDE_ZERO {
            assert!(!design_side.contains(name), "{name} 不能既算目录侧又算设计侧");
        }
        let mut classified: Vec<&str> = CATALOGUE_SIDE_ZERO.iter().copied().chain(design_side_zero.iter().copied()).collect();
        classified.sort_unstable();
        assert_eq!(
            zero, classified,
            "e3d-io 目录求值读到的 DCHC=0 名字变了：核一遍新名字是不是在设计元素上读的——是就加进 \
             E3D_IO_DESIGN_SIDE_READS（进第二票），不是才加进这里的目录侧名单"
        );
        // `COMPRE` 归设计侧的依据钉在 e3d-io 的源码形状上：它只经 `COMPONENT_REFERENCE` 这一个常量读，读它的是求值
        // 环境里的**设计件**（`tube_component` 的 `design.reference(COMPONENT_REFERENCE)`）。形状变了
        let env_source = [
            "src/db_param_env/mod.rs",
            "src/db_param_env/gtoref.rs",
            "src/db_param_env/ispe.rs",
            "src/db_param_env/pod.rs",
            "src/db_param_env/rpro.rs",
        ]
        .into_iter()
        .map(|rel| {
            let raw = std::fs::read_to_string(root.join(rel))
                .unwrap_or_else(|e| panic!("e3d-io {rel} 可读: {e}"));
            strip_test_module(&raw).to_owned()
        })
        .collect::<Vec<_>>()
        .join("\n");
        assert!(
            env_source.contains("const COMPONENT_REFERENCE: &str = \"COMPRE\";"),
            "e3d-io 不再把 COMPRE 记在 COMPONENT_REFERENCE 里"
        );
        assert!(!direct.contains("COMPRE"), "COMPRE 多了一处直接按名读取：核一遍那一处读的是不是设计件");
        assert_eq!(env_source.matches(".reference(COMPONENT_REFERENCE)").count(), 1, "COMPONENT_REFERENCE 的读点不再只有一处");
        assert!(env_source.contains("design.reference(COMPONENT_REFERENCE)"), "COMPRE 不再是在求值环境的设计件上读的");
        let vote = generation_read_set();
        for name in &side.names {
            if !vote.contains(name) {
                assert!(
                    raw_dchc_code(name) != Some(0) || CATALOGUE_SIDE_ZERO.contains(&name.as_str()),
                    "{name}"
                );
            }
        }
    }

    /// S5 验收：集合里 DCHC=0 的成员逐个点名（今天二十六个。二十五个来自 e3d-model：`DIR` catalogue_point、
    /// HRGATE 门开没开的 `SWING`（handrail），外加按扫描规则宽收的名词名 `RESTRI`（category，不是读点）；
    /// 一个来自 e3d-io 目录求值的设计侧读点：支撑件的管外径经 `COMPRE` 找被支撑的构件
    /// （[`E3D_IO_DESIGN_SIDE_READS`]，GitHub #132）——core 会话内不为它们重画，我们却真拿它们生成，S6 的第二票就是
    #[test]
    fn the_generation_read_set_pins_its_dchc_zero_members_and_excludes_the_metadata_five() {
        let mut zero: Vec<&str> = generation_read_set()
            .iter()
            .filter(|n| raw_dchc_code(n) == Some(0))
            .map(String::as_str).collect();
        zero.sort_unstable();
        assert_eq!(
            zero,
            [
                "BRAD", "CLGREF", "CMPR", "COMPRE", "DIR", "ELDATA", "FILL", "GRDREF", "GTYP",
                "HREF", "HSPE", "JFRE", "MINBEN", "NARE", "NBORE", "NGMR", "OUTD", "PDAREF",
                "PKEY", "PSPE", "RESTRI", "ROUTND", "SWING", "TREF", "UKEY", "VXREF", "WTHREF"
            ]
        );
        for name in DATA_ONLY_ATTR_NAMES {
            assert!(!generation_reads_attribute(name), "{name} 被生成器读到了——元数据门第二票会把它关掉，先弄清那处读是不是几何输入");
        }
        for name in [
            "POS", "ORI", "DIAM", "HEIG", "SPRE", "CATR", "JOIS", "STAREF", "PARA",
        ] {
            assert!(generation_reads_attribute(name), "{name}");
        }
        // ——多出的一个是 `LBOR`（e3d-model 09-18 `226154c` 风管那条带进的读点，那边的产物早已 134，这边的副本
        // 2026-09-27：GENSEC datum 标架带进 `HPREF`（140，当时漏改这里）；关节负体带进 `JOIS` / `JOIE` / `CREF` /
        // 2026-09-28：详图式扶手立柱 / 端头 / 门的现算标架（e3d-model `transform::handrail_post_world`，
        // 2026-10-16：e3d-model 电缆 EXTGEO 锚点解算在途（vendor cable.rs）带进 `CMPR` / `ENDPOI` /
        // 2026-10-21：随 e3d-model `f2a3b88`（墙 FIXING 的 LMIRR 镜像 + GENSEC 端部 datum 现算标架）重生成，
        // 2026-10-22：e3d-model `7d9c943`（按主项目 SYS 库的外项目表补外项目库）读 `DB` 元素的 `DBNO` /
        // 2026-10-22：e3d-model `1cc594a`（通用图元 GENPRI 的 SMLib B-rep）读 `ATTDAT.ELDATA`（154）；字典 DCHC=0，
        // 2026-10-22：e3d-model `f21e7a1`（楼梯踏步 TREAD）读梯段的 `TWIDTH` / `TREADO` / `OGOING` / `RISE`
        // 2026-10-22：e3d-model `704c632`（详图式栏杆按两端距离截段）读 `SZDI` / `EZDI`（161）；都不是 DCHC=0，
        // 2026-10-22：e3d-model `69dea3f`（放坡构件的 P 点按 `SLODIR` 判管身共轴）读 `SLODIR`（162）；字典 DCHC=4，
        // 2026-10-22：e3d-model `845f4e5`（目录 LINE 写 `Line` 记录）读目录 LINE 的 `PTS`（163）；不是 DCHC=0，
        // 2026-10-23：e3d-model `28d0402`（SNOD 名下关节 SJOI 的现算标架）读 `CUTP` / `JLIN`（165）；都不是 DCHC=0，
        // 2026-10-24：e3d-model `eb7e633`（布局式梯段 STRFLT）读 `INSTOP` / `FTHICK` / `ORISE` / `UEXTNS` / `LEXTNS`（170），
        // 2026-10-25：e3d-model 变截面 SANN 的放样读 `DRAD` / `DWID`（173）；都不是 DCHC=0，上面那一列不变。
        // 2026-11-04：e3d-model 本次 AMS 九库收口重生成（`PJOI` / `SCOJ` 节点目录环件 + 零尺寸 bodyless +
        // 2026-11-06：e3d-model `222a0ef`（SJOI 的 GJTORG 收尾）读 `JFRE`，`5775ecb`（空 GTYP 的 PJOI
        // 2026-11-05：e3d-model 把 RVM 导出搬进库模块 `rvm_export`（原在 `src/bin`，不扫），EXSCAN 管号读路由
        // 2026-11-07：e3d-model `a67420a`（桥架件自己的托盘空间 `cable_tray_body`）读 `TRAYW` / `TRAYH` / `OLENG` /
        // 2026-11-10：e3d-model 并入 `fix/aps-cable-rnode`（合并提交 `c9daddb`）。`aedf45f`（电缆几何转正）起 cable 读
        // 2026-11-10：e3d-model `fix/pjoi-orientation`（PJOI 的朝向照 Core3D 的 `GJTORI` + `GNAORI` 现算，
        // e3d-model #34）起 datum 读目录侧 p-line 集的 `NARE`（指自家中性轴线的引用，关节的滚转取那条线的 `PLAX`）
        // 2026-11-11：GitHub #132。e3d-io `03414fd`（POD 接上 `COMPRE` 两条链）起，目录求值环境在设计件上读
        // `COMPRE`（支撑件没有 `LSTU` 时经它找被支撑的构件，再取那只构件的管外径）。这是 e3d-io 一侧的读点，
        // e3d-model 与本仓模型面两半都扫不到它；它是设计侧的读点，经 `E3D_IO_DESIGN_SIDE_READS` 点名进票（203）。
        // `COMPRE` 是字典 DCHC=0，上面那一列从 18 个变成 19 个。
        // 2026-11-11：e3d-model `fix/slyk-ptpos-of-cref`（目录 P 点 `PTPOS` 里取连接支管头 / 尾的那一种，
        // e3d-model #39）起 catalogue_point 读 P 点的位置表达式 `PTCPOS`（204）；字典 DCHC=4，上面那一列不变。
        // 2026-11-11：e3d-model `fix/pjoi-drawn-43`（PJOI 画不画照 Core3D 交给目录图元的显示过滤，e3d-model #43）
        // 去掉 11-06 那道 `RREF` 门（`category::referenced_by_host_section` 整只删掉），生成器不再读 `RREF`（203）。
        // 2026-11-12：e3d-model `fix/gensec-beam-42`（`GJTORG` 的梁是 GENSEC 那一支，e3d-model #42）起 datum 读连接梁
        // GENSEC 的 `JLNS` / `JLNE`（起端 / 末端的连接线，关节原点落到那条线上）（205）；这两个都不在上面那一列里，
        // 那一列的断言照旧过。同一批并入的 e3d-io `ATTRIB LOHE`（e3d-model #50）与 `TABITEM` → `TABITE` 的订正
        // 2026-11-14：e3d-model `1cf69f9`（变截面 SREC 读 DX/DY/DXL/DYL 放样，#65）起 section 读 `DXL` / `DYL`
        // 2026-11-15：e3d-model `9eb1ec7`（同库跨板 `CMPF.CFRA → COFI` 开孔，#63）起 catalogue 读 `COFI.PFRE`、
        // 2026-11-24：e3d-model `4bac94c`（REFGLN 按两张 GRIDPL 的交线裁网格参考线）读 `GRDREF` /
        // 2026-11-27–29：随 e3d-model main 11-26 到 11-28 的 14 个提交（到 `3352bb6`：板类成孔、ZDJ / YCYK 订正、
        // 2026-11-30：e3d-model `7740a7b4`（CTWALL）读 `EDISTA` / `SDISTA` / `VANGLE` / `VDISTA` / `WLDRND`（均为 DCHC=4），`e3d_model` 一半 250 → 255，并集 251 → 256。
        // 2026-12-06：`b042ca59` 引入 `window_root_plan.rs` 的 `DESP` 与宽收名词 `ROUTND`（移除已删 `src/api/room_code.rs`），并集 256 → 257。
        // 2026-12-08：e3d-model `37944b5`（2026-12-06，项目发现改用 e3d-io 的原语）起那边的产物里已经没有 `DBNO` / `PROJ`，这边的镜像没有跟。
        // 照 `attribute_read_set()` 逐名镜像：`e3d_model` 一半 256 → 254，并集 257 → 255。这两个都不在上面 DCHC=0 那一列里，那一列不变。
        assert_eq!(generation_read_set().len(), 255, "读取集合条数漂移");
    }

    #[test]
    fn plcf_is_report_only_and_matches_the_dictionary_snapshot() {
        for name in ["POS", "ORI", "BFORI", "SPRE", "HEIG", "PARA", "att.pos"] {
            assert_eq!(raw_plcf(name), Some(true), "{name}");
        }
        for name in ["NAME", "DESC", "DIAM", "XLEN", "HPOS", "TPOS", "LEVE"] {
            assert_eq!(raw_plcf(name), Some(false), "{name}");
        }
        for name in [
            "OWNER",
            "UDA:42",
            "CACHID",
            "REDRAW",
            "INTUBE",
            "NO_SUCH_ATTR",
        ] {
            assert_eq!(raw_plcf(name), None, "{name}");
        }
        let flagged = plcf_flagged_names();
        assert_eq!(flagged.len(), 58, "PLCF==1 的条数漂移");
        let mut zero_class: Vec<&str> = flagged
            .iter()
            .filter(|name| raw_dchc_code(name) == Some(0))
            .map(String::as_str).collect();
        zero_class.sort_unstable();
        assert_eq!(zero_class, vec!["CLGREF"]);
        for name in flagged {
            assert!(
                matches!(raw_dchc_code(name), Some(0 | 3 | 4)),
                "{name}: PLCF==1 却是 DCHC 1/2——头尾连通属性不该置放置缓存旗标"
            );
        }
        let pose: BTreeSet<&str> = dchc_change_classes()
            .iter()
            .filter(|(_, code)| **code == 3)
            .map(|(name, _)| name.as_str())
            .collect();
        for name in pose {
            assert_eq!(raw_plcf(name), Some(true), "位姿类 {name} 必须置 PLCF");
        }

        // 源码钉：不进判决。本文件之外任何 .rs 提到 raw_plcf 都算越界。
        let src_root = std::path::PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/src"));
        let mut callers: Vec<String> = Vec::new();
        each_rs_file(&src_root, &mut |path, text| {
            if !path.ends_with("model_impact.rs") && text.contains("raw_plcf") {
                callers.push(path.display().to_string());
            }
        });
        assert!(callers.is_empty(), "PLCF 只作报表 / 探针，不进任何判决（D4）；有人开始消费它了：{callers:?}");
    }

    /// 正设计变化码（DCHC 0 或 None），所以无条件短路它不会漏算任何几何输入（守住「宁多勿漏」）。
    #[test]
    fn wnoevt_gate_is_disjoint_from_reads_and_geometry() {
        let names = wnoevt_no_event_names();
        assert_eq!(names.len(), 7, "WNOEVT==1 的条数漂移");
        for name in [
            "DPOSCA", "EVITCA", "EVITCP", "EXTEMP", "LIGTCA", "LIGTCP", "TEMPLI",
        ] {
            assert!(names.contains(name), "{name} 应在 WNOEVT 名单里");
            assert!(attribute_no_event(name), "{name}");
            assert!(attribute_no_event(&format!("att.{name}")), "att.{name}");
            assert!(attribute_is_metadata_only(name), "{name} 事件门应短路为不动模型");
            assert!(!generation_reads_attribute(name), "{name} 竟被生成器读取——无条件短路会漏算，需人工复核");
            assert!(
                matches!(raw_dchc_code(name), None | Some(0)),
                "{name} 竟带正 DCHC 码——不该无条件短路"
            );
            assert_eq!(classify_operation_impact(&modified_operation(name)), OperationImpact::Skip, "{name} 应短路为 Skip");
        }
        for name in ["POS", "ORI", "BORE", "DIAM", "HEIG", "NAME", "UDA:7"] {
            assert!(!attribute_no_event(name), "{name} 不该命中 WNOEVT 事件门");
        }
    }

    /// 修的是实测出来的真实误判：`GPREF` 是隐式属性（`desvir.dat` 2.10 声明，E3D 字典 4270 名
    #[test]
    fn the_group_member_pointer_is_not_a_geometry_dependency() {
        assert_eq!(raw_dchc_code("GPREF"), None, "GPREF 进了字典快照？那这条例外该撤掉，改走两票");
        assert!(attribute_is_reference(fixture_dictionary(), "GPREF"), "GPREF 不再是 ELEMENT 引用，A2 分支不再命中，本例外需重新评估");
        assert!(!generation_reads_attribute("GPREF"), "生成器读了 GPREF？那是显示域之外的用途，短路会漏算");
        for spelling in ["GPREF", "gpref", "att.GPREF", " GPREF "] {
            assert!(attribute_is_group_member_pointer(spelling), "{spelling} 应命中分组成员指针门");
            assert!(attribute_is_metadata_only(spelling), "{spelling} 应被放行（不排几何工作）");
        }
        assert!(!attribute_is_group_member_pointer("GPWL"));
        assert!(!attribute_is_group_member_pointer("GPSET"));
        assert!(!attribute_is_group_member_pointer("GPITEM"));
        assert!(!attribute_is_group_member_pointer("NAME"));
        assert_eq!(classify_operation_impact(&modified_operation("GPREF")), OperationImpact::Skip, "GPREF 改动不该触发几何重算");
        assert_eq!(raw_dchc_code("SCOSEL"), Some(0));
        assert!(!attribute_is_group_member_pointer("SCOSEL"), "SCOSEL 不该走指针门，它有 DCHC 票");
        assert_eq!(classify_operation_impact(&modified_operation("SCOSEL")), OperationImpact::Skip, "SCOSEL 改动不该触发几何重算");
        for name in ["SPRE", "SPREF", "CATR", "DIAM", "POS"] {
            assert!(!attribute_is_group_member_pointer(name), "{name}");
            assert_ne!(classify_operation_impact(&modified_operation(name)), OperationImpact::Skip, "{name} 是几何输入，不该被这道门放过");
        }
    }

    /// 第一票由 e3d-model 的戳表给，第二票照旧问读取集合——放行，但不是老名单。
    #[test]
    fn metadata_only_needs_dchc_zero_and_an_unread_attribute() {
        for name in ["NAME", "DESC", "PURP", "FUNC", "LCHKDA", "name", "att.NAME"] {
            assert!(attribute_is_metadata_only(name), "{name}");
            assert!(attribute_is_curated_metadata(name), "{name}");
        }
        for name in ["DUTY", "PRES", "MATR", "BUIL", "ACCREF", "att.DUTY"] {
            assert_eq!(raw_dchc_code(name), Some(0), "{name}");
            assert!(!generation_reads_attribute(name), "{name}");
            assert_eq!(classify_attribute_effect(name), AttributeEffect::Unknown, "{name}");
            assert!(attribute_is_metadata_only(name), "{name}");
            assert!(!attribute_is_curated_metadata(name), "{name}");
        }
        for name in [
            "DIR", "FILL", "GTYP", "NGMR", "PKEY", "UKEY", "VXREF", "att.dir",
        ] {
            assert_eq!(raw_dchc_code(name), Some(0), "{name}");
            assert!(generation_reads_attribute(name), "{name}");
            assert!(!attribute_is_metadata_only(name), "{name}");
        }
        for name in [
            "DIAM", "POS", "ORI", "SPRE", "HEIG", "HPOS", "LHEA", "TEMP", "STEX",
        ] {
            assert_ne!(raw_dchc_code(name), Some(0), "{name}");
            assert!(!attribute_is_metadata_only(name), "{name}");
        }
        // 字典没投票（快照里没有）：不放行。`UDA:<id>`、伪属性、结构属性、写错的长名同理。
        for name in [
            "UDA:42",
            "OWNER",
            "FUNCTION",
            "NO_SUCH_ATTR",
            "REDRAW",
            "INTUBE",
        ] {
            assert_ne!(raw_dchc_code(name), Some(0), "{name}");
            assert!(!attribute_is_cache_stamp(name), "{name}");
            assert!(!attribute_is_metadata_only(name), "{name}");
        }
        // 戳（Q6，2026-09-17）：字典按构造收不到 `CACHID`（项目 UDA），第一票由 e3d-model 的戳表给、
        for stamp in e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES {
            assert_eq!(raw_dchc_code(stamp), None, "{stamp} 进了字典快照？那就不该再走戳这条例外");
            assert!(attribute_is_cache_stamp(stamp), "{stamp}");
            assert!(attribute_is_cache_stamp(&stamp.to_ascii_lowercase()), "{stamp}");
            assert!(!generation_reads_attribute(stamp), "{stamp} 是戳却在读取集合里");
            assert!(attribute_is_metadata_only(stamp), "{stamp}");
            assert!(!attribute_is_curated_metadata(stamp), "{stamp}");
            assert_eq!(classify_attribute_effect(stamp), AttributeEffect::DataOnly, "{stamp}");
        }
        let mut stamps: Vec<&str> = e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES.to_vec();
        stamps.sort_unstable();
        assert_eq!(stamps, ["CACHID", "SPAMAP"]);
        assert!(!attribute_is_cache_stamp("NAME") && !attribute_is_cache_stamp("POS"));
        let curated: Vec<&str> = DATA_ONLY_ATTR_NAMES
            .iter()
            .copied()
            .filter(|name| attribute_is_curated_metadata(name))
            .collect();
        assert_eq!(curated, vec!["NAME", "DESC", "PURP", "FUNC", "LCHKDA"]);
        for name in curated {
            assert!(attribute_is_metadata_only(name), "{name} 老名单必须是新门的子集");
        }
        // 第十二到十五个是 AMS 九库收口带进的 `HREF` / `HSPE` / `PSPE` / `TREF`，第十六个是
        // 找中性轴线的 `NARE`，第十九个是 2026-11-11 支撑件找被支撑构件的 `COMPRE`——e3d-io 目录求值在设计件上
        // 随 e3d-model main 重生成带进的 `CLGREF`、`NBORE` / `PDAREF` / `WTHREF`、`SWING`、宽收的 `RESTRI` 与 `ROUTND`），
        let zero: Vec<&String> = dchc_change_classes()
            .iter()
            .filter(|(_, code)| **code == 0)
            .map(|(name, _)| name)
            .collect();
        assert_eq!(zero.len(), 3941, "字典 DCHC=0 条数漂移");
        let admitted = zero
            .iter()
            .filter(|name| attribute_is_metadata_only(name))
            .count();
        assert_eq!(admitted, 3941 - 27, "放行数 = DCHC=0 − 读取集合里的 DCHC=0 成员");
    }

    #[test]
    fn cable_property_inputs_are_not_metadata_only_even_when_dchc_is_zero() {
        for name in ["CMPR", "OUTD", "MINBEN"] {
            assert_eq!(raw_dchc_code(name), Some(0));
            assert!(generation_reads_attribute(name));
            assert!(!attribute_is_metadata_only(name));
            assert_eq!(metadata_only_tier([name]), None);
            assert_eq!(metadata_only_tier(["NAME", name]), None);
        }
    }

    /// GitHub #132：支撑件（`ANCI` 一族）的管外径是 e3d-io 的目录求值环境替生成器读出来的——设计件自己没有
    /// `LSTU` 时经它的 `COMPRE` 找到被支撑的构件，再走那只构件的 `LSTU` / `HSTU` 到管子的目录件取 `PARA[2]`
    /// （`ATTRIB POD`，e3d-io `db_param_env.rs`，`03414fd`）。`COMPRE` 字典 DCHC = 0，又不在 e3d-model 与本仓
    /// 模型面那两半的扫描里：只靠那两半它两票都拿得到，被元数据门放行，只改 `COMPRE` 的支撑件停在旧外径上。
    /// 它是在**设计元素**上读的，所以进第二票（`generation_read_set.json` 的
    #[test]
    fn a_support_whose_component_reference_alone_changed_is_not_let_through_the_metadata_gate() {
        use crate::fast_model::window_root_plan::{
            change_is_metadata_only, change_metadata_tier, metadata_only_change_seeds_no_root,
        };
        assert_eq!(raw_dchc_code("COMPRE"), Some(0));
        assert!(generation_reads_attribute("COMPRE"));
        for name in ["COMPRE", "compre", "att.COMPRE"] {
            assert!(!attribute_is_metadata_only(name), "{name}");
        }
        assert!(!attribute_is_curated_metadata("COMPRE"));
        assert_eq!(metadata_only_tier(["COMPRE"]), None);
        assert_eq!(metadata_only_tier(["NAME", "COMPRE"]), None);
        assert_eq!(metadata_only_tier(["DUTY", "COMPRE"]), None);
        assert_eq!(metadata_only_tier(["CACHID", "COMPRE"]), None);
        // 窗口规划器的元数据门（`plan_update_with` 收的那条谓词）：一只 ANCI 只改了 COMPRE，不放行，
        let support = |attributes: &[&str]| e3d_model::element_diff::ElementDiff {
            refno: "2013286648/1256".into(),
            noun: "ANCI".into(),
            type_changed: None,
            owner_changed: None,
            members: None,
            attributes: attributes.iter().map(|name| name.to_string()).collect(),
            opaque: false,
        };
        assert_eq!(change_metadata_tier(&support(&["COMPRE"])), None);
        assert!(!change_is_metadata_only(&support(&["COMPRE"])));
        assert!(!metadata_only_change_seeds_no_root(&support(&["COMPRE"])));
        assert_eq!(change_metadata_tier(&support(&["NAME", "COMPRE"])), None);
        let mut op = modified_operation("COMPRE");
        set_operation_noun(&mut op, "ANCI");
        let summary = classify_operation_effects(fixture_dictionary(), &op);
        assert_eq!(summary.impact(), OperationImpact::Regen);
        assert_eq!(summary.effects, vec![AttributeEffect::DependencyCascade]);
        // 对照：同一只支撑件只改名，门照旧放行——收紧的是 `COMPRE` 这一格，不是把门关上。
        assert_eq!(change_metadata_tier(&support(&["NAME"])), Some(NoModelTier::MetadataOnly));
        assert!(metadata_only_change_seeds_no_root(&support(&["NAME"])));
    }

    /// 就是 `UnreadAttribute`（与顺序无关）；一个没拿到两票、或一个属性都没有 → `None`。
    #[test]
    fn the_metadata_tier_is_curated_only_when_every_name_is_on_the_old_list() {
        let tier = |names: &[&str]| metadata_only_tier(names.iter().copied());
        assert_eq!(tier(&["NAME"]), Some(NoModelTier::MetadataOnly));
        assert_eq!(tier(&["DESC", "NAME", "PURP", "FUNC", "LCHKDA"]), Some(NoModelTier::MetadataOnly));
        assert_eq!(tier(&["DUTY"]), Some(NoModelTier::UnreadAttribute));
        assert_eq!(tier(&["SCREF"]), Some(NoModelTier::UnreadAttribute));
        assert_eq!(tier(&["NAME", "DUTY"]), Some(NoModelTier::UnreadAttribute));
        assert_eq!(tier(&["DUTY", "NAME"]), Some(NoModelTier::UnreadAttribute));
        assert_eq!(tier(&["NAME", "DIR"]), None);
        assert_eq!(tier(&["NAME", "DIAM"]), None);
        assert_eq!(tier(&["UDA:42"]), None);
        assert_eq!(tier(&[]), None);
        // 戳：单独跳是第三档；跟着谁就记谁的档；跟着没拿到两票的名字照旧 `None`。
        assert_eq!(tier(&["CACHID"]), Some(NoModelTier::CacheStamp));
        assert_eq!(tier(&["cachid"]), Some(NoModelTier::CacheStamp));
        assert_eq!(tier(&["NAME", "CACHID"]), Some(NoModelTier::MetadataOnly));
        assert_eq!(tier(&["CACHID", "NAME"]), Some(NoModelTier::MetadataOnly));
        assert_eq!(tier(&["DUTY", "CACHID"]), Some(NoModelTier::UnreadAttribute));
        assert_eq!(tier(&["CACHID", "NAME", "DUTY"]), Some(NoModelTier::UnreadAttribute));
        assert_eq!(tier(&["POS", "CACHID"]), None, "只动了摆放是锚点，不是元数据");
        assert_eq!(tier(&["CACHID", "DIR"]), None);
        assert_eq!(tier(&["CACHID", "DIAM"]), None);
        assert_eq!(tier(&["CACHID", "UDA:42"]), None);
        assert_eq!(tier(&["SPAMAP"]), Some(NoModelTier::CacheStamp));
        assert_eq!(tier(&["spamap"]), Some(NoModelTier::CacheStamp));
        assert_eq!(tier(&["CACHID", "SPAMAP"]), Some(NoModelTier::CacheStamp));
        assert_eq!(tier(&["NAME", "SPAMAP"]), Some(NoModelTier::MetadataOnly));
        assert_eq!(tier(&["SPAMAP", "DUTY", "CACHID"]), Some(NoModelTier::UnreadAttribute));
        assert_eq!(tier(&["POS", "SPAMAP"]), None);
        assert_eq!(tier(&["SPAMAP", "DIAM"]), None);
    }

    /// 2026-09-27 少了 `NGMR`（e3d-model 宿主 FIXING 扫描读目录件的负体集）；2026-11-04 又少了
    /// `HREF` / `PSPE` / `TREF`（本次 AMS 九库收口：route 的跨管分支点接管判据读 `HREF`/`TREF`，
    /// （e3d-model `222a0ef` 的 SJOI 梁认领门读它），12 → 11。
    #[test]
    fn the_two_votes_override_the_hand_tables_for_exactly_eleven_names() {
        let mut overridden: Vec<&str> = ATTRIBUTE_EFFECT_TABLES
            .iter()
            .filter(|(_, effect)| *effect != AttributeEffect::DataOnly)
            .flat_map(|(names, _)| names.iter().copied())
            .filter(|name| attribute_is_metadata_only(name))
            .collect();
        overridden.sort_unstable();
        assert_eq!(overridden, ["CURD", "DDPR", "DKEY", "FSPREF", "MAXA", "ORRF", "PTOF", "PTYP", "SCREF", "SIZE", "STYP",]);
        for name in &overridden {
            assert_eq!(raw_dchc_code(name), Some(0), "{name}");
            assert!(!generation_reads_attribute(name), "{name}");
            assert!(classify_attribute_effect(name).affects_model(), "{name} 手写表那一格没动");
            assert_eq!(classify_operation_impact(&modified_operation(name)), OperationImpact::Skip, "{name}");
        }
        for (name, _) in dictionary_change_class_attr_names().entries() {
            assert!(!attribute_is_metadata_only(name), "{name}");
        }
    }

    /// 工作」这句承诺，判据必须与 direct 窗口规划器的元数据门逐名一致——两边共问
    #[test]
    fn the_skip_verdict_uses_the_same_double_vote_as_the_window_metadata_gate() {
        for name in DATA_ONLY_ATTR_NAMES {
            let expected = if attribute_is_metadata_only(name) {
                OperationImpact::Skip
            } else {
                OperationImpact::Regen
            };
            assert_eq!(classify_operation_impact(&modified_operation(name)), expected, "{name}");
        }
        assert_eq!(classify_operation_impact(&modified_operation_with_attrs(&["NAME", "CACHID"])), OperationImpact::Skip);
        assert_eq!(classify_operation_impact(&modified_operation("CACHID")), OperationImpact::Skip);
        assert_eq!(metadata_only_tier(["CACHID"]), Some(NoModelTier::CacheStamp));
        assert_eq!(classify_operation_impact(&modified_operation_with_attrs(&["CACHID", "DIR"])), OperationImpact::Regen);
        assert_eq!(classify_operation_impact(&modified_operation_with_attrs(&["NAME", "DESC"])), OperationImpact::Skip);
        let mixed = classify_operation_effects(fixture_dictionary(), &modified_operation_with_attrs(&["NAME", "DUTY"]));
        assert_eq!(mixed.impact(), OperationImpact::Skip);
        assert_eq!(mixed.effects, vec![AttributeEffect::DataOnly]);
        assert_eq!(classify_operation_impact(&modified_operation_with_attrs(&["NAME", "DIR"])), OperationImpact::Regen);
        assert_eq!(metadata_only_tier(["NAME", "DUTY"]), Some(NoModelTier::UnreadAttribute));
        let gate = include_str!("../fast_model/window_root_plan.rs");
        assert!(gate.contains("model_impact::metadata_only_tier"), "元数据门必须共用 metadata_only_tier");
        assert!(gate.contains("model_impact::attribute_is_metadata_only"), "元数据门文档必须指回 attribute_is_metadata_only");
    }

    #[test]
    fn element_reference_meta_upgrades_unknown_to_cascade() {
        assert_eq!(classify_attribute_effect_with_meta("SOME_WEIRD_REF", true), AttributeEffect::DependencyCascade);
        assert_eq!(classify_attribute_effect_with_meta("SOME_WEIRD_X", false), AttributeEffect::Unknown);
        assert_eq!(classify_attribute_effect_with_meta("NAME", true), AttributeEffect::DataOnly);
        assert_eq!(classify_attribute_effect_with_meta("DIAM", true), AttributeEffect::DirectGeometry);
        assert_eq!(classify_attribute_effect_with_meta("POS", true), AttributeEffect::TransformOnly);
        assert_eq!(classify_attribute_effect_with_meta("CATR", false), AttributeEffect::DependencyCascade);
        assert_eq!(classify_attribute_effect_with_meta("OWNER", true), AttributeEffect::StructuralMembership);
    }

    #[test]
    fn att_meta_all_attributes_classify_and_references_affect_model() {
        let attrs = aios_e3d_record::attr_types::all_attr_types(fixture_dictionary());
        let mut total = 0usize;
        let mut refs = 0usize;
        for name in attrs.keys() {
            if name.is_empty() {
                continue;
            }
            let is_ref = attribute_is_reference(fixture_dictionary(), name);
            let eff = classify_attribute_effect_with_meta(name, is_ref);
            total += 1;
            if is_ref {
                refs += 1;
                assert_ne!(eff, AttributeEffect::Unknown, "引用属性 {name} 仍 Unknown");
                assert!(eff.affects_model(), "引用属性 {name} 不影响模型: {eff:?}");
            }
        }
        assert!(total > 100, "att_meta 属性过少: {total}");
        assert!(refs > 0, "未发现 ELEMENT 引用属性");
        println!("att_meta 覆盖：共 {total} 属性，引用类 {refs} 个，全部有判定且引用类均影响模型");
    }

    /// 数值型 UDA（REAL/INT，如目录表达式可读的 `:HXYsize`）、未知 UDA、无字典及旧式 `UDA:<id>` 一律保守拒绝。
    #[test]
    fn non_numeric_uda_passes_metadata_tier_while_numeric_and_unknown_stay_conservative() {
        use e3d_io::RefNo;
        use e3d_io::uda_catalog::{UdaCatalog, UdaDefinition};
        let def = |key: u32, name: &str, vt: &str| UdaDefinition {
            refno: RefNo::new(7006, key),
            owner: RefNo::new(7006, 1),
            key,
            old_key: None,
            element_name: format!("/UDA/{name}"),
            name: name.to_string(),
            dynamic_name: false,
            is_pseudo: false,
            value_type_hash: 0,
            value_type: Some(vt.to_string()),
            length: 1,
            applicable_nouns: vec![],
            default_is_defined: false,
            default_type: None,
            default_mode: 0,
            default_text: None,
            default_real: None,
            default_location: None,
            default_attribute: None,
            default_expression: None,
        };
        let catalog = UdaCatalog::from_definitions(vec![
            def(1, "EQNA", "TEXT"),
            def(2, "MDSComment", "TEXT"),
            def(3, "G_ICS", "TEXT"),
            def(4, "FABTARGET", "WORD"),
            def(5, "FLAG", "LOG"),
            def(6, "HXYsize", "REAL"),
            def(7, "COUNT", "INT"),
            def(8, "MIXED", "TEXT"),
            def(9, "MIXED", "REAL"),
        ]);
        for safe in [":EQNA", ":eqna", ":MDSComment", ":G_ICS", ":FABTARGET", ":FLAG"] {
            assert_eq!(
                metadata_only_tier_with_uda([safe], Some(&catalog)),
                Some(NoModelTier::UnreadAttribute),
                "{safe} 是非数值型 UDA，应放行进 UnreadAttribute"
            );
        }
        assert_eq!(
            metadata_only_tier_with_uda(["NAME", ":EQNA", "CACHID"], Some(&catalog)),
            Some(NoModelTier::UnreadAttribute)
        );
        for unsafe_attr in [":HXYsize", ":COUNT", ":MIXED", ":NOT_IN_DICT", "UDA:42"] {
            assert_eq!(metadata_only_tier_with_uda([unsafe_attr], Some(&catalog)), None, "{unsafe_attr} 必须保守拒绝");
        }
        assert_eq!(metadata_only_tier_with_uda([":EQNA"], None), None, "无 UDA 字典时必须保守拒绝");
        assert_eq!(metadata_only_tier_with_uda([":EQNA", "POS"], Some(&catalog)), None, "混入几何/摆放属性时必须保守拒绝");
    }

    #[test]
    fn ref_list_attributes_take_the_ordinary_classification_path() {
        for name in ["CONNRE", "ACRLI", "COCORE", "DCRFA", "DMFA"] {
            assert!(attribute_is_reference(fixture_dictionary(), name), "{name}");
            assert!(attribute_is_metadata_only(name), "{name}");
            assert_eq!(classify_operation_impact(&modified_operation(name)), OperationImpact::Skip, "{name}");
        }
        for name in ["CRFA", "CFRA"] {
            assert!(attribute_is_reference(fixture_dictionary(), name), "{name}");
            assert!(!attribute_is_metadata_only(name), "{name}");
            assert_eq!(
                classify_attribute_effect_with_meta(name, attribute_is_reference(fixture_dictionary(), name)),
                AttributeEffect::DependencyCascade,
                "{name}"
            );
            assert_eq!(classify_operation_impact(&modified_operation(name)), OperationImpact::Regen, "{name}");
        }
    }

    #[test]
    fn rule_written_attributes_are_ordinary_attribute_changes() {
        for name in ["PRTREF", "DESP", "SPRE"] {
            assert!(!attribute_is_metadata_only(name), "{name}");
            assert_eq!(classify_operation_impact(&modified_operation(name)), OperationImpact::Regen, "{name}");
        }
        assert!(attribute_is_metadata_only("DKEY"));
        assert_eq!(classify_operation_impact(&modified_operation("DKEY")), OperationImpact::Skip);
        // 没拿到两票的回写名（`PRTREF`）照样 `None`，门上卷。
        assert_eq!(metadata_only_tier(["NAME", "DKEY"]), Some(NoModelTier::UnreadAttribute));
        assert_eq!(metadata_only_tier(["PRTREF"]), None);
    }
}
