//! 空间规则规格、内置规则目录与响应 JSON 契约（从 crate 根拆分）。

use aios_core::RefU64;
use parry3d::bounding_volume::Aabb;
use parry3d::math::Point;
use serde::Serialize;

use crate::{UNIT, precise, precise_refinable, types};

// 规则定义（表驱动）

/// 隔热层过滤策略：复用 `ElementAttributes::attr_string_of(..., "INSU")`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, std::hash::Hash)]
pub enum InsulationFilter {
    /// 不按有无隔热层过滤。
    Any,
    /// 仅裸管（无 `INSU` 或厚度 ≤ 0）。
    BareOnly,
    /// 仅带隔热层管道（`INSU` > 0 mm）。
    InsulatedOnly,
}

/// 物项名称/编码过滤谓词（大小写不敏感）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, std::hash::Hash)]
pub enum NamePredicate {
    /// 不按名称/编码过滤。
    Any,
    /// 仅匹配元素 `NAME`（避免单字符如 `"E"` 误命中 `SPREF` 中的 `"SPEC"`）。
    NameContains(&'static str),
    /// 仅对指定 noun 子集要求元素 `NAME` 含关键字，其它白名单 noun 直接放行（布置#6：PCOM/FLBI 含 KD 为法兰）。
    NameContainsWhenNoun { nouns: &'static [&'static str], needle: &'static str, },
    /// 匹配元素 `NAME` / `SPREF` / `STEXT` / `DESC` 任一字段（用于 `CPK00492`、`ZV`、`VAF`、`VAI` 等）。
    NameOrSpecContains(&'static str),
    /// 匹配元素任意指定属性（如 `[":YKSX", "YKSX"]`）含关键字（布置#22–#25 仪控管座识别）。
    AttrContains { keys: &'static [&'static str], needle: &'static str, },
    /// 匹配元素 `NAME` 以任一后缀结尾（大小写不敏感，用于开关柜 `RD`/`DL`/`TB`）。
    NameEndsWithAny(&'static [&'static str]),
    /// 排除指定所属专业值（复用 `ElementAttributes::spec_value_of`，如蓄电池周界排查非电气专业工艺设备）。
    ExcludeSpecValues(&'static [i64]),
    /// 仪控仪表本体（仪控#1：`INSTHB` 结尾 `SITE` 下 `INST`，或 `ZONE` 名含 `INST` 下 `EQUI/EQUIP`）。
    InstrumentDevice,
    /// 仪表管线 `ITUB`（仪控#4/#5/#7–#10/#12/#21：`INSTHB` 结尾 `SITE` 下以 `ITUB` 结尾 `ZONE` 内的管件/管身）。
    InstrumentTubing,
    /// 非 `ITUB` 仪表管的普通工艺管道（仪控#10 区分保温工艺管与仪表管）。
    NonInstrumentTubing,
    /// 高能管道（仪控#1/#5：非仪表管，公称直径 `>25 mm` 且 `压力 > 2 MPa` 或 `温度 > 100℃`）。
    HighEnergyPipe,
    /// 匹配元素 `NAME`/`SPREF`/`STEXT`/`DESC` 含任一关键字（通风#11 空调机组）。
    NameOrSpecContainsAny(&'static [&'static str]),
    /// 液体介质取压根阀（布置#12：VALV 的 `:YKSX`/`YKSX` 非空且所属 BRAN 介质为液体）。
    LiquidRootValve,
    /// 电气/仪控机柜（电气#9：SITE 名含 `ELEC` 且 ZONE 名 `-` 后为 `EQUI`）。
    ElecOrInstCabinetZone,
    /// 挂墙式配电箱（电气#21：SITE 含 `ELEC`、ZONE 含 `CASE` 且类型/命名含 `CR`/`AR`/`BE`）。
    WallMountedCaseBox,
    /// 气体介质取压根阀（布置#13：VALV 的 `:YKSX`/`YKSX` 非空且所属 BRAN 介质为气体/蒸汽）。
    GasRootValve,
    /// 中/低压桥架（电气#3：BRAN/NAME 首 `-` 前为 `MV`/`LV`，或 BXT 编码第二位为 `W`/`X`）。
    TrayVoltageClassMvLv,
    /// 控制/测量桥架（电气#4：BRAN/NAME 首 `-` 前为 `C`/`M`，或 BXT 编码第二位为 `Y`/`Z`）。
    TrayVoltageClassCm,
    /// 位于命名含 `PATH` 的 SITE 下的通道对象（电气#11 桥架距通道上方距离）。
    UnderPathSite,
    /// 电气预埋件（电气#25：NAME/SPREF/STEXT/DESC 含埋件关键字 `EMBED`/`YMJ`/`EP`/`埋件`/`预埋`）。
    EmbeddedPlate,
    /// 管道法兰（布置#2 / 水工#1-3：排除 `HVAC` 属主下的风管法兰，#419）。
    PipeFlange,
    /// 风管法兰/接口（通风#2 / 通风#3：含 `SJOI`/`STIF`/`FLAN` 且排除 `PIPE` 属主下的工艺管道法兰，#419）。
    HvacFlange,
}

/// 一侧物项集的识别式。
/// - `include_tube_union`：把 `tubi_relate` 的按 BRAN 合并盒并进集合；
#[derive(Debug, Clone, Copy)]
pub struct SetSpec {
    pub nouns: &'static [&'static str],
    pub include_tube_union: bool,
    pub insulation_filter: InsulationFilter,
    pub expand_by_insulation: bool,
    pub name_predicate: NamePredicate,
    pub min_attr_f64: Option<(&'static str, f64)>,
}

impl SetSpec {
    const fn new(
        nouns: &'static [&'static str], include_tube_union: bool,
        insulation_filter: InsulationFilter, expand_by_insulation: bool,
        name_predicate: NamePredicate, min_attr_f64: Option<(&'static str, f64)>,
    ) -> Self {
        Self { nouns, include_tube_union, insulation_filter, expand_by_insulation, name_predicate, min_attr_f64 }
    }
    const fn basic(nouns: &'static [&'static str], include_tube_union: bool) -> Self {
        Self {
            nouns,
            include_tube_union,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        }
    }
}

/// 目标物项集：独立识别式、与源集相同、全空间树任意其他物项，或排除指定 noun 族的全物项。
#[derive(Debug, Clone, Copy)]
pub enum TargetSpec {
    Set(SetSpec),
    SameAsSource,
    AnyOther,
    AnyOtherExcept(&'static [&'static str]),
}

/// 机柜受检朝向面（电气#18 柜后 / 电气#19 侧面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CabinetFace {
    /// 柜背面（`-front_dir`）。
    Back,
    /// 柜左右两侧面（与 `front_dir` 水平正交的双侧）。
    Side,
}

/// 成对候选预过滤策略（在挑最近目标前执行，避免豁免邻件遮挡真违规）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairExclusion {
    /// 仅保留不同安全级/安全列/保护组（按 `:FUNCTION` 与 `PIPE` 名后缀判定；同 `PIPE` 或同组跳过，仪控#4）。
    RequireDifferentSafetyGroup,
    /// 跳过共用同一支架（`:NPHSasr`/`NPHSasr` 相同且非空）的管对（仪控#7 分别固定仪表管）。
    ExcludeSharedSupport,
    /// 跳过同 `PIPE`（成对敷设）及共用同一支架的管对（仪控#12 保温仪表管间距）。
    ExcludeSamePipeAndSharedSupport,
    /// 仪控#6：排除被测管道（HREF/CREF）、连接仪表/根阀（TREF）、同 PIPE 及自身支架（`:NPHSasr`）。
    ExcludeInstrumentOwnRelated,
    /// 仪控#11：仅保留成对敷设的仪表管（同 `PIPE` 且双方均有 `HREF` 连接工艺管）。
    RequirePairedItubSamePipeWithHref,
}

/// 距离度量口径。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MeasureMode {
    /// 三维 AABB 表面最近距（默认）。
    Surface3D,
    /// XY 投影重叠且目标位于源上方：测 `cand.mins.z - item.maxs.z`（≥0）；`search_mm` 为向上探针高度。
    VerticalAbove { search_mm: f32 },
    /// XY 投影重叠且目标位于源上方：测源底到目标底 `cand.mins.z - item.mins.z`（电气#7 桥架底到上层楼板底）。
    VerticalBottomToAboveBottom { search_mm: f32 },
    /// XY 投影重叠且目标位于源下方：测 `item.mins.z - cand.maxs.z`（≥0）；`search_mm` 为向下探针深度。
    VerticalBelow { search_mm: f32 },
    /// 对墙体测 3D 表面距，对楼板仅测 XY 重叠且位于源上方的上层楼板底垂直距（忽略下方地面楼板）。
    WallOrUpperSlab { search_mm: f32 },
    /// 沿物项指定方向（优先 `P1`/`P2` 坐标差 `P1→P2`，其次 `dir_attrs` 方向向量/PDMS 轴向词，
    DirectedClearance {
        dir_attrs: &'static [&'static str],
        default_dir: [f32; 3],
    },
    /// 水平主轴夹角 `≤ max_angle_deg`（平行）时的 3D 表面最近距（电气#1 桥架与保温高温管平行净距）。
    ParallelSurface3D { max_angle_deg: f32 },
    /// 水平主轴夹角 `> min_angle_deg`、XY 投影交叉且 Z 标高不同的竖向净距（电气#2 桥架↔保温管交叉 / 电气#5 桥架交叉顶到底）。
    CrossingVertical { min_angle_deg: f32, search_mm: f32 },
    /// 水平主轴夹角 `≤ max_angle_deg`、Z 标高重叠且沿主轴投影有重叠（并排）时的水平侧边净距（电气#6 桥架平行侧边净距）。
    ParallelHorizontalSide { max_angle_deg: f32 },
    /// 靠墙布置机柜指定面（背面或侧面）距墙净距：仅当面距 `< max_wall_mounted_mm`（判为靠墙）时纳入校验（电气#18/#19）。
    CabinetWallFace { face: CabinetFace, dir_attrs: &'static [&'static str], max_wall_mounted_mm: f32, },
    /// 沿墙敷设且不穿墙的 3D 表面距：自动排除穿墙管（标记穿墙或几何贯通墙体薄向两侧，仪控#8）。
    AlongWallNonPenetrating,
    /// 带成对预过滤策略的 3D 表面距（仪控#4 跨安全列 / 仪控#6/#7/#11/#12）。
    Surface3DWithPairFilter(PairExclusion),
    /// XY 外扩 `expand_xy_mm` 后位于源上方的垂直高差（覆盖正上方与斜上方，电气#9 机柜上方桥架高差）。
    VerticalAboveExpandedXY { expand_xy_mm: f32, search_mm: f32 },
    /// XY 外扩 `expand_xy_mm` 后位于源正下方的非电气物项竖向净距（电气#61 EE 孔洞外扩 100 下方 1 m 敷设空间）。
    BelowExpandedXYNonElec { expand_xy_mm: f32, search_mm: f32 },
    /// XY 重叠且标高不同的多层桥架底到底高差 `|target.mins.z - source.mins.z|`（电气#3/#4）。
    VerticalBottomToBottom { search_mm: f32 },
}

/// 阈值比较方向：`Gt`、`Gte`、`Lte`、`Eq`、`Range`（闭区间）、`OneOf`（离散允许值集合）、
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CmpOp {
    Gt,
    Gte,
    Lte,
    Eq { tol_mm: f64, },
    Range { min_mm: f64, max_mm: f64, },
    OneOf { values_mm: &'static [f64], tol_mm: f64, },
    /// 禁区开区间：`measured ≤ min_exclusive_mm`（视作同排并柜）或 `measured ≥ max_exclusive_mm` 均通过；
    OutsideForbiddenRange { min_exclusive_mm: f64, max_exclusive_mm: f64, },
    /// 动态下限：`measured ≥ attr_f64(item, attr).unwrap_or(max_axis_span(item.aabb)) + rule.threshold_mm`。
    GteSourceAttrOrSpanPlus { attr: &'static str, },
}

#[derive(Debug, Clone, Copy)]
pub struct RuleSpec {
    /// 规则 id：对外接口与追踪表用。
    pub id: &'static str,
    /// 对应 GitHub 规则工单号（样板规则为 175）。
    pub issue: u32,
    /// 专业（布置 / 仪控 / 电气 / 通风 / 水工）。
    pub discipline: &'static str,
    /// 源表规范条目原文（缩写）。
    pub title: &'static str,
    /// 源表规范要求原文。
    pub requirement: &'static str,
    pub source: SetSpec,
    pub target: TargetSpec,
    pub measure: MeasureMode,
    pub threshold_mm: f64,
    pub op: CmpOp,
    /// 排除与源同一 BRAN 的目标（管-管净空类：同一根管道不算）。最小净距规则（`Gt` / `Gte`）同时排除
    pub exclude_same_bran: bool,
    /// 物项互检时把 (a,b) 与 (b,a) 折成一条。
    pub dedup_pairs: bool,
}

impl RuleSpec {
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        id: &'static str, issue: u32, discipline: &'static str, title: &'static str, requirement: &'static str,
        source: SetSpec, target: TargetSpec, measure: MeasureMode, threshold_mm: f64, op: CmpOp,
        exclude_same_bran: bool, dedup_pairs: bool,
    ) -> Self {
        Self { id, issue, discipline, title, requirement, source, target, measure, threshold_mm, op, exclude_same_bran, dedup_pairs }
    }
}

/// 结构目标集（墙 / 楼板 / 柱 / 梁）。
pub(crate) const STRUCTURE_NOUNS: &[&str] = &[
    "WALL", "GWALL", "CWALL", "STWALL", "PANE", "FLOOR", "COLU", "SCTN", "GENSEC", "BEAM",
];

/// 纯墙体目标集（水工#4-1 洒水喷头与墙距离）。
pub(crate) const WALL_NOUNS: &[&str] = &["WALL", "GWALL", "CWALL", "STWALL"];

/// 楼板目标集（水工#4-2 上层楼板底 / 水工#5 下方楼板顶）。
pub(crate) const FLOOR_NOUNS: &[&str] = &["FLOOR", "PANE"];

/// 墙与楼板目标集（水工#2-2 焊缝与墙、板净空）。
pub(crate) const WALL_FLOOR_NOUNS: &[&str] = &["WALL", "GWALL", "CWALL", "STWALL", "PANE", "FLOOR"];

/// 管道全部件（BRAN 下所有带几何的元件）。
pub(crate) const PIPE_NOUNS: &[&str] = &[
    "TUBE", "ELBO", "BEND", "TEE", "REDU", "OLET", "CAP", "WELD", "PCOM", "SPBL", "FLAN", "FLANGE",
    "FBLI", "FLBI", "VALV", "GASK", "ATTA", "VTEX", "FIXI", "SEAM", "SCOM",
];

/// 管身口径（不含法兰和阀门）。
pub(crate) const PIPE_BODY_NOUNS: &[&str] = &[
    "TUBE", "ELBO", "BEND", "TEE", "REDU", "OLET", "CAP", "WELD", "PCOM", "SPBL", "SEAM", "SCOM",
];

/// 法兰类元件 noun（水工#1-1 / #1-3）。
pub(crate) const FLANGE_NOUNS: &[&str] = &["FLAN", "FLANGE", "FBLI", "FLBI"];
/// 通风风管法兰与插条/加固接口 noun（通风#2 / #3）。
pub(crate) const HVAC_FLANGE_NOUNS: &[&str] = &["FLAN", "FLANGE", "FBLI", "FLBI", "SJOI", "STIF"];

/// 阀门类元件 noun（水工#3-1 阀门手轮外缘净距）。
pub(crate) const VALVE_NOUNS: &[&str] = &["VALV"];

/// 洒水喷头可能落入的元件 noun（再经 `name_contains: Some("CPK00492")` 精确筛出）。
pub(crate) const SPRINKLER_NOUNS: &[&str] = &["INST", "PCOM", "NOZZ", "EQUI", "VALV", "FITT", "FIXI", "ATTA", "SCOM", "SUBE",];

/// 焊缝元件 noun（水工#2-1 / #2-2）。
pub(crate) const WELD_NOUNS: &[&str] = &["WELD"];

/// 支吊架类元件 noun（水工#2-1）。
pub(crate) const SUPPORT_NOUNS: &[&str] = &["SUPP", "HANG", "HANGER", "ANCI", "REST", "ATTA", "FIXI"];

/// 通风排风口/风口 noun（通风#5）。
pub(crate) const GRIL_NOUNS: &[&str] = &["GRIL"];

/// 防火阀 / 风阀 noun（通风#7 / #9）。
pub(crate) const DAMP_NOUNS: &[&str] = &["DAMP"];

/// 防火阀与电动隔离阀（通风#14 / #15：DAMP 或 VALV，再经 VAF/VAI 关键字筛选）。
pub(crate) const DAMPER_VALVE_NOUNS: &[&str] = &["DAMP", "VALV"];

/// 孔洞类元件 noun（通风#9 / #10）。
pub(crate) const OPENING_NOUNS: &[&str] = &["HOLE", "OPEN", "SLH", "FITT", "FIXI", "NBOX", "NCYL"];

/// 管道与风管合集（通风#10 管道与孔洞四周净距）。
pub(crate) const PIPE_AND_DUCT_NOUNS: &[&str] = &[
    "TUBE", "ELBO", "BEND", "TEE", "REDU", "OLET", "CAP", "WELD", "PCOM", "SPBL", "FLAN", "FLANGE",
    "FBLI", "FLBI", "VALV", "GASK", "ATTA", "VTEX", "FIXI", "SEAM", "SCOM", "STRT", "TAPE", "TRNS",
    "BRCO", "OFST", "THRE", "MESH",
];

/// 设备 noun（通风#12 风机：含 ZV 关键字的 EQUI/EQUIP）。
pub(crate) const EQUI_NOUNS: &[&str] = &["EQUI", "EQUIP"];

/// 通风#7 防火阀允许入墙距离（mm）。
pub(crate) const FIRE_DAMPER_WALL_DIST_MM: &[f64] = &[175.0, 225.0];

/// 通风风管元件 noun（通风#1 两风管净距）。
pub(crate) const DUCT_NOUNS: &[&str] = &[
    "STRT", "TAPE", "TRNS", "BRCO", "OFST", "THRE", "BEND", "ELBO", "TEE", "REDU", "CAP", "MESH",
];

/// 电缆桥架元件 noun（含 `FTUB`/`FTUBE`，覆盖电气#1/#2/#5/#6/#7/#8/#62）。
pub(crate) const CABLE_TRAY_NOUNS: &[&str] = &["CTRAY", "FTUB", "FTUBE", "CABLE", "TRYB", "TRYS"];

/// 布置#6 法兰集：`FLAN`/`FLANGE` 全收，`PCOM`/`FBLI`/`FLBI` 仅收命名含 `KD` 者。
pub(crate) const LAYOUT_FLANGE_NOUNS: &[&str] = &["FLAN", "FLANGE", "PCOM", "FBLI", "FLBI"];
pub(crate) const LAYOUT_FLANGE_KD_ONLY_NOUNS: &[&str] = &["PCOM", "FBLI", "FLBI"];

/// 仪表元件 noun（仪控#17 带毛细管通风温度开关：INST 名含 ST）。
pub(crate) const INST_NOUNS: &[&str] = &["INST"];

/// 执行机构与阀门远传 noun（布置#19：VALV 全收，QUIP/EQUI/EQUIP 仅收命名含 `-YC` 者）。
pub(crate) const ACTUATOR_NOUNS: &[&str] = &["VALV", "QUIP", "EQUI", "EQUIP"];
pub(crate) const REMOTE_ACTUATOR_NOUNS: &[&str] = &["QUIP", "EQUI", "EQUIP"];

/// 仪控管座 noun（布置#22–#25：OLET 的 `:YKSX`/`YKSX` 含仪表位号）。
pub(crate) const OLET_NOUNS: &[&str] = &["OLET"];
pub(crate) const YKSX_ATTR_KEYS: &[&str] = &[":YKSX", "YKSX"];
pub(crate) const OLET_DIR_ATTR_KEYS: &[&str] = &["P1_P2_DIR", "P2_DIR", "DIR", "SPSP", ":MDSComment", "ORI"];

/// 配电开关柜命名后缀（电气#17/#18/#19/#B35：EQUI NAME 以 RD/DL/TB 结尾）。
pub(crate) const CABINET_SUFFIXES: &[&str] = &["RD", "DL", "TB"];
pub(crate) const CABINET_DIR_ATTR_KEYS: &[&str] = &["FRONT_DIR", "DIR", "ORI"];

/// 电气专业 `spec_value`（与 `options::default_spec_value_rules` 的 `ELEC/DIANQI/电气 => 2` 一致）。
pub(crate) const ELEC_SPEC_VALUES: &[i64] = &[2];

/// 仪表本体及仪控设备 noun 合集（仪控#1/#2：`INST` 与 `EQUI/EQUIP`）。
pub(crate) const INST_AND_EQUI_NOUNS: &[&str] = &["INST", "EQUI", "EQUIP"];

/// 墙体与板墙目标集（仪控#8 保温仪表管沿墙敷设且不穿墙）。
pub(crate) const WALL_AND_PANE_NOUNS: &[&str] = &["WALL", "GWALL", "CWALL", "STWALL", "PANE"];

/// 安全级属性键（仪控#2/#4：`:FUNCTION` / `FUNCTION`）。
pub(crate) const FUNCTION_ATTR_KEYS: &[&str] = &[":FUNCTION", "FUNCTION"];

/// 空调机组识别关键字（通风#11）。
pub(crate) const AHU_KEYWORDS: &[&str] = &["AHU", "ACU", "CLG", "空调"];

/// TB 后缀配电柜（电气#20 开关柜侧面非靠墙布置）。
pub(crate) const TB_CABINET_SUFFIXES: &[&str] = &["TB"];

/// 人员通道包络盒 noun（电气#11）。
pub(crate) const BOX_NOUNS: &[&str] = &["BOX"];

/// 配电变压器命名后缀（电气#14/#16：EQUI NAME 以 TR 结尾）。
pub(crate) const TRANSFORMER_SUFFIXES: &[&str] = &["TR"];

/// 电气预埋件可能落入的 noun 与墙/孔洞目标集（电气#25）。
pub(crate) const EMBEDDED_PLATE_NOUNS: &[&str] = &["PANE", "BOX", "FIXI", "FITT", "EQUI", "SCOM", "SUBE"];
pub(crate) const WALL_AND_OPENING_NOUNS: &[&str] = &["WALL", "GWALL", "CWALL", "STWALL", "HOLE", "OPEN", "SLH", "NBOX", "NCYL",];

/// 内置规则表：新规则在这里加一行，执行器不用动。
pub static RULES: &[RuleSpec] = &[
    RuleSpec::new("layout-001", 178, "布置", "管道与墙、柱、梁、下方楼板顶净距", "≥100mm",
        SetSpec::basic(PIPE_NOUNS, true), TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        MeasureMode::Surface3D, 100.0, CmpOp::Gte, false, false),
    RuleSpec::new("layout-005", 182, "布置", "两管道净空距离（不考虑法兰和阀门，需考虑保温和伴热）", "≥50mm",
        SetSpec::new(PIPE_BODY_NOUNS, true, InsulationFilter::Any, true, NamePredicate::Any, None), TargetSpec::SameAsSource,
        MeasureMode::Surface3D, 50.0, CmpOp::Gte, true, true),
    RuleSpec::new("hyd-001-1", 307, "水工", "有法兰裸管：管外壁至邻管法兰外缘净距", "＞25 mm",
        SetSpec::new(PIPE_BODY_NOUNS, true, InsulationFilter::BareOnly, false, NamePredicate::Any, None), TargetSpec::Set(SetSpec::basic(FLANGE_NOUNS, false)),
        MeasureMode::Surface3D, 25.0, CmpOp::Gt, true, false),
    RuleSpec::new("hyd-001-2", 308, "水工", "管道外表面或隔热层外表面与柱、梁、墙、板最小净距", "＞100 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, true, NamePredicate::Any, None), TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        MeasureMode::Surface3D, 100.0, CmpOp::Gt, false, false),
    RuleSpec::new("hyd-001-3", 309, "水工", "法兰外缘与柱、梁、墙、板最小净距", "＞50 mm",
        SetSpec { name_predicate: NamePredicate::PipeFlange,..SetSpec::basic(FLANGE_NOUNS, false) }, TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        MeasureMode::Surface3D, 50.0, CmpOp::Gt, false, false),
    RuleSpec::new("hyd-001-4", 310, "水工", "无法兰裸管管外壁间净距", "＞50 mm",
        SetSpec::new(PIPE_BODY_NOUNS, true, InsulationFilter::BareOnly, false, NamePredicate::Any, None), TargetSpec::SameAsSource,
        MeasureMode::Surface3D, 50.0, CmpOp::Gt, true, true),
    RuleSpec::new("hyd-001-5", 311, "水工", "无法兰有隔热层管与邻管（隔热层）外表面净距", "＞50 mm",
        SetSpec::new(PIPE_BODY_NOUNS, true, InsulationFilter::InsulatedOnly, true, NamePredicate::Any, None), TargetSpec::Set(SetSpec::new(PIPE_BODY_NOUNS, true, InsulationFilter::Any, true, NamePredicate::Any, None)),
        MeasureMode::Surface3D, 50.0, CmpOp::Gt, true, true),
    RuleSpec::new("hyd-002-1", 312, "水工", "管道环焊缝 WELD 与支吊架边缘净距", "≥50 mm",
        SetSpec::basic(WELD_NOUNS, false), TargetSpec::Set(SetSpec::basic(SUPPORT_NOUNS, false)),
        MeasureMode::Surface3D, 50.0, CmpOp::Gte, false, false),
    RuleSpec::new("hyd-002-2", 313, "水工", "焊缝与墙、板净空", "≥100 mm",
        SetSpec::basic(WELD_NOUNS, false), TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        MeasureMode::Surface3D, 100.0, CmpOp::Gte, false, false),
    RuleSpec::new("hyd-003-1", 316, "水工", "阀门手轮外缘之间净距", "＞100 mm",
        SetSpec::basic(VALVE_NOUNS, false), TargetSpec::SameAsSource,
        MeasureMode::Surface3D, 100.0, CmpOp::Gt, false, true),
    RuleSpec::new("hyd-004-1", 317, "水工", "直立/下垂型标准覆盖面积洒水喷头与墙距离", "≥100 mm",
        SetSpec::new(SPRINKLER_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameOrSpecContains("CPK00492"), None), TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        MeasureMode::Surface3D, 100.0, CmpOp::Gte, false, false),
    RuleSpec::new("hyd-004-2", 318, "水工", "直立/下垂标准覆盖及扩大覆盖喷头溅水盘与上层楼板底距离", "75~150 mm",
        SetSpec::new(SPRINKLER_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameOrSpecContains("CPK00492"), None), TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        MeasureMode::VerticalAbove { search_mm: 5000.0 }, 75.0, CmpOp::Range { min_mm: 75.0, max_mm: 150.0, }, false, false),
    RuleSpec::new("hyd-005", 319, "水工", "管道与楼板顶部（下方）净空", "≥200 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, true, NamePredicate::Any, None), TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        MeasureMode::VerticalBelow { search_mm: 500.0 }, 200.0, CmpOp::Gte, false, false),
    RuleSpec::new("hvac-005", 291, "通风", "蓄电池间排风口（字符 E）上边缘与上层楼板距离", "≤100 mm",
        SetSpec::new(GRIL_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameContains("E"), None), TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        MeasureMode::VerticalAbove { search_mm: 5000.0 }, 100.0, CmpOp::Lte, false, false),
    RuleSpec::new("hvac-007", 293, "通风", "防火阀入墙距离", "=175 或 225 mm",
        SetSpec::basic(DAMP_NOUNS, false), TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        MeasureMode::Surface3D, 175.0, CmpOp::OneOf { values_mm: FIRE_DAMPER_WALL_DIST_MM, tol_mm: 5.0, }, false, false),
    RuleSpec::new("hvac-009", 295, "通风", "防火阀与孔洞四周净距", "≥150 mm",
        SetSpec::basic(DAMP_NOUNS, false), TargetSpec::Set(SetSpec::basic(OPENING_NOUNS, false)),
        MeasureMode::Surface3D, 150.0, CmpOp::Gte, false, false),
    RuleSpec::new("hvac-010", 296, "通风", "管道与孔洞四周净距", "≥100 mm",
        SetSpec::basic(PIPE_AND_DUCT_NOUNS, true), TargetSpec::Set(SetSpec::basic(OPENING_NOUNS, false)),
        MeasureMode::Surface3D, 100.0, CmpOp::Gte, false, false),
    RuleSpec::new("hvac-012", 298, "通风", "风机与其他物项净距", "≥800 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameOrSpecContains("ZV"), None), TargetSpec::AnyOther,
        MeasureMode::Surface3D, 800.0, CmpOp::Gte, false, false),
    RuleSpec::new("hvac-014", 299, "通风", "防火阀（VAF）执行机构侧与其他物项净距", "≥350 mm",
        SetSpec::new(DAMPER_VALVE_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameOrSpecContains("VAF"), None), TargetSpec::AnyOther,
        MeasureMode::Surface3D, 350.0, CmpOp::Gte, true, false),
    RuleSpec::new("hvac-015", 300, "通风", "电动隔离阀（VAI）执行机构侧与其他物项净距", "≥700 mm",
        SetSpec::new(DAMPER_VALVE_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameOrSpecContains("VAI"), None), TargetSpec::AnyOther,
        MeasureMode::Surface3D, 700.0, CmpOp::Gte, true, false),
    RuleSpec::new("hvac-001", 287, "通风", "两风管净距", "≥100 mm",
        SetSpec::basic(DUCT_NOUNS, false), TargetSpec::SameAsSource,
        MeasureMode::Surface3D, 100.0, CmpOp::Gte, true, true),
    RuleSpec::new("hvac-002", 288, "通风", "法兰管件外缘与墙、柱、梁、板净距", "≥50 mm",
        SetSpec { name_predicate: NamePredicate::HvacFlange,..SetSpec::basic(HVAC_FLANGE_NOUNS, false) }, TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        MeasureMode::Surface3D, 50.0, CmpOp::Gte, false, false),
    RuleSpec::new("hvac-003", 289, "通风", "两法兰突出外缘净距（平行布置时）", "≥25 mm",
        SetSpec { name_predicate: NamePredicate::HvacFlange,..SetSpec::basic(HVAC_FLANGE_NOUNS, false) }, TargetSpec::SameAsSource,
        MeasureMode::Surface3D, 25.0, CmpOp::Gte, true, true),
    RuleSpec::new("hvac-004", 290, "通风", "风阀（TYPE:DAMP）执行机构净空净距", "≥100 mm",
        SetSpec::basic(DAMP_NOUNS, false), TargetSpec::AnyOther,
        MeasureMode::Surface3D, 100.0, CmpOp::Gte, true, false),
    RuleSpec::new("elec-062", 286, "电气", "桥架 BRANCH 周围高温管道检查（≥60℃ 无保温）", "≥1000 mm",
        SetSpec::basic(CABLE_TRAY_NOUNS, false), TargetSpec::Set(SetSpec::new(PIPE_NOUNS, true, InsulationFilter::BareOnly, false, NamePredicate::Any, Some(("TEMP", 60.0)))),
        MeasureMode::Surface3D, 1000.0, CmpOp::Gte, false, false),
    RuleSpec::new("elec-039", 279, "电气", "电气贯穿件周围净空（除所穿墙体）", "≥800 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameOrSpecContains("ZZZL"), None), TargetSpec::AnyOtherExcept(WALL_NOUNS),
        MeasureMode::Surface3D, 800.0, CmpOp::Gte, false, false),
    RuleSpec::new("elec-041", 281, "电气", "电气贯穿件距地面高度", "≥1500 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameOrSpecContains("ZZZL"), None), TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        MeasureMode::VerticalBelow { search_mm: 2000.0 }, 1500.0, CmpOp::Gte, false, false),
    RuleSpec::new("layout-002", 179, "布置", "法兰等管件外缘与墙、柱、梁、下方楼板顶净距", "≥50 mm",
        SetSpec { name_predicate: NamePredicate::PipeFlange,..SetSpec::basic(FLANGE_NOUNS, false) }, TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        MeasureMode::Surface3D, 50.0, CmpOp::Gte, false, false),
    RuleSpec::new("layout-003", 180, "布置", "阀门手轮与墙、柱、梁、下方楼板顶净距", "≥100 mm",
        SetSpec::basic(VALVE_NOUNS, false), TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        MeasureMode::Surface3D, 100.0, CmpOp::Gte, false, false),
    RuleSpec::new("layout-004", 181, "布置", "管道与上方楼板底部净空", "≥300 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, true, NamePredicate::Any, None), TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        MeasureMode::VerticalAbove { search_mm: 5000.0 }, 300.0, CmpOp::Gte, false, false),
    RuleSpec::new("layout-006", 183, "布置", "法兰突出外缘与管道净距", "≥25 mm",
        SetSpec { nouns: LAYOUT_FLANGE_NOUNS, include_tube_union: false, insulation_filter: InsulationFilter::Any, expand_by_insulation: false, name_predicate: NamePredicate::NameContainsWhenNoun { nouns: LAYOUT_FLANGE_KD_ONLY_NOUNS, needle: "KD", }, min_attr_f64: None, }, TargetSpec::Set(SetSpec::basic(PIPE_BODY_NOUNS, true)),
        MeasureMode::Surface3D, 25.0, CmpOp::Gte, true, false),
    RuleSpec::new("layout-007", 184, "布置", "阀门手轮（含检修空间）上方净空", "≥100 mm",
        SetSpec::basic(VALVE_NOUNS, false), TargetSpec::AnyOther,
        MeasureMode::VerticalAbove { search_mm: 500.0 }, 100.0, CmpOp::Gte, true, false),
    RuleSpec::new("layout-008", 185, "布置", "平行布置阀门整体的净距离", "≥100 mm",
        SetSpec::basic(VALVE_NOUNS, false), TargetSpec::SameAsSource,
        MeasureMode::Surface3D, 100.0, CmpOp::Gte, true, true),
    RuleSpec::new("elec-007", 238, "电气", "水平电缆桥架底距上层地板底部距离", "≥300 mm",
        SetSpec::basic(CABLE_TRAY_NOUNS, false), TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        MeasureMode::VerticalBottomToAboveBottom { search_mm: 5000.0 }, 300.0, CmpOp::Gte, false, false),
    RuleSpec::new("elec-008", 239, "电气", "电缆桥架侧边距墙体最小距离", "≥50 mm",
        SetSpec::basic(CABLE_TRAY_NOUNS, false), TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        MeasureMode::Surface3D, 50.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-013", 213, "仪控", "湿度传感器（EQUIP，名含 MZ）与墙或上层楼板底最小距离", "≥300 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameContains("MZ"), None), TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        MeasureMode::WallOrUpperSlab { search_mm: 5000.0 }, 300.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-014", 214, "仪控", "湿度开关（EQUIP，名含 SZ）与墙或上层楼板底最小距离", "≥250 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameContains("SZ"), None), TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        MeasureMode::WallOrUpperSlab { search_mm: 5000.0 }, 250.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-015", 215, "仪控", "通风流量开关（EQUIP，名含 SD）与墙或上层楼板底最小距离", "≥300 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameContains("SD"), None), TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        MeasureMode::WallOrUpperSlab { search_mm: 5000.0 }, 300.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-016", 216, "仪控", "通风温度开关（EQUIP，名含 ST）与墙或上层楼板底最小距离", "≥300 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameContains("ST"), None), TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        MeasureMode::WallOrUpperSlab { search_mm: 5000.0 }, 300.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-017", 217, "仪控", "通风温度开关带毛细管（INST，名含 ST）与墙或上层楼板底最小距离", "≥150 mm",
        SetSpec::new(INST_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameContains("ST"), None), TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        MeasureMode::WallOrUpperSlab { search_mm: 5000.0 }, 150.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-018", 218, "仪控", "通风温度传感器（EQUIP，名含 MT）与墙或上层楼板底最小距离", "≥插入深度+表头长度(按50mm) mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameContains("MT"), None), TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        MeasureMode::WallOrUpperSlab { search_mm: 5000.0 }, 50.0, CmpOp::GteSourceAttrOrSpanPlus { attr: "INSDEPTH" }, false, false),
    RuleSpec::new("inst-019", 219, "仪控", "R134a 泄漏探测仪（EQUIP,MZ）安装与地面距离", "≤500 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameContains("MZ"), None), TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        MeasureMode::VerticalBelow { search_mm: 5000.0 }, 500.0, CmpOp::Lte, false, false),
    RuleSpec::new("layout-019", 190, "布置", "执行机构边缘（阀门、阀门远传 -YC）与周围物体净空", "≥200 mm",
        SetSpec { nouns: ACTUATOR_NOUNS, include_tube_union: false, insulation_filter: InsulationFilter::Any, expand_by_insulation: false, name_predicate: NamePredicate::NameContainsWhenNoun { nouns: REMOTE_ACTUATOR_NOUNS, needle: "-YC", }, min_attr_f64: None, }, TargetSpec::AnyOther,
        MeasureMode::Surface3D, 200.0, CmpOp::Gte, true, false),
    RuleSpec::new("layout-022", 192, "布置", "双金属温度计（编号 LT）管座上方最小安装空间", "≥插入深度L1+67mm+表头(按100mm) mm",
        SetSpec { nouns: OLET_NOUNS, include_tube_union: false, insulation_filter: InsulationFilter::Any, expand_by_insulation: false, name_predicate: NamePredicate::AttrContains { keys: YKSX_ATTR_KEYS, needle: "LT", }, min_attr_f64: None, }, TargetSpec::AnyOther,
        MeasureMode::DirectedClearance { dir_attrs: OLET_DIR_ATTR_KEYS, default_dir: [0.0, 0.0, 1.0], }, 167.0, CmpOp::GteSourceAttrOrSpanPlus { attr: "INSDEPTH" }, true, false),
    RuleSpec::new("layout-023", 193, "布置", "压力式温度计（编号 LT）管座上方最小安装空间", "≥插入深度L1+67mm+表头或毛细管弯曲空间(按100mm) mm",
        SetSpec { nouns: OLET_NOUNS, include_tube_union: false, insulation_filter: InsulationFilter::Any, expand_by_insulation: false, name_predicate: NamePredicate::AttrContains { keys: YKSX_ATTR_KEYS, needle: "LT", }, min_attr_f64: None, }, TargetSpec::AnyOther,
        MeasureMode::DirectedClearance { dir_attrs: OLET_DIR_ATTR_KEYS, default_dir: [0.0, 0.0, 1.0], }, 167.0, CmpOp::GteSourceAttrOrSpanPlus { attr: "INSDEPTH" }, true, false),
    RuleSpec::new("layout-024", 194, "布置", "温度开关（编号 ST）管座上方最小安装空间", "≥插入深度L1+67mm+毛细管弯曲半径(按100mm) mm",
        SetSpec { nouns: OLET_NOUNS, include_tube_union: false, insulation_filter: InsulationFilter::Any, expand_by_insulation: false, name_predicate: NamePredicate::AttrContains { keys: YKSX_ATTR_KEYS, needle: "ST", }, min_attr_f64: None, }, TargetSpec::AnyOther,
        MeasureMode::DirectedClearance { dir_attrs: OLET_DIR_ATTR_KEYS, default_dir: [0.0, 0.0, 1.0], }, 167.0, CmpOp::GteSourceAttrOrSpanPlus { attr: "INSDEPTH" }, true, false),
    RuleSpec::new("layout-025", 195, "布置", "试验仪表（编号 YT）管座上方最小安装空间", "≥67mm+表头(按100mm)+插入深度L1+延长段(按110mm) mm",
        SetSpec { nouns: OLET_NOUNS, include_tube_union: false, insulation_filter: InsulationFilter::Any, expand_by_insulation: false, name_predicate: NamePredicate::AttrContains { keys: YKSX_ATTR_KEYS, needle: "YT", }, min_attr_f64: None, }, TargetSpec::AnyOther,
        MeasureMode::DirectedClearance { dir_attrs: OLET_DIR_ATTR_KEYS, default_dir: [0.0, 0.0, 1.0], }, 277.0, CmpOp::GteSourceAttrOrSpanPlus { attr: "INSDEPTH" }, true, false),
    RuleSpec::new("elec-001", 232, "电气", "桥架与保温层管道之间的平行净距（夹角≤5°）", "≥500 mm",
        SetSpec::basic(CABLE_TRAY_NOUNS, false), TargetSpec::Set(SetSpec::new(PIPE_NOUNS, true, InsulationFilter::InsulatedOnly, true, NamePredicate::Any, Some(("TEMP", 60.0)))),
        MeasureMode::ParallelSurface3D { max_angle_deg: 5.0 }, 500.0, CmpOp::Gte, false, false),
    RuleSpec::new("elec-002", 233, "电气", "桥架与保温层管道之间的交叉净距（夹角>5°）", "≥300 mm",
        SetSpec::basic(CABLE_TRAY_NOUNS, false), TargetSpec::Set(SetSpec::new(PIPE_NOUNS, true, InsulationFilter::InsulatedOnly, true, NamePredicate::Any, None)),
        MeasureMode::CrossingVertical { min_angle_deg: 5.0, search_mm: 500.0, }, 300.0, CmpOp::Gte, false, false),
    RuleSpec::new("elec-005", 236, "电气", "电缆桥架交叉放置时顶到底最小距离", "≥100 mm",
        SetSpec::basic(CABLE_TRAY_NOUNS, false), TargetSpec::SameAsSource,
        MeasureMode::CrossingVertical { min_angle_deg: 5.0, search_mm: 500.0, }, 100.0, CmpOp::Gte, true, true),
    RuleSpec::new("elec-006", 237, "电气", "电缆桥架平行放置时侧边最小距离", "≥100 mm",
        SetSpec::basic(CABLE_TRAY_NOUNS, false), TargetSpec::SameAsSource,
        MeasureMode::ParallelHorizontalSide { max_angle_deg: 5.0 }, 100.0, CmpOp::Gte, true, true),
    RuleSpec::new("elec-017", 246, "电气", "中压柜底标高与地板顶面净空", "=10 mm（大于和小于均报错）",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameEndsWithAny(CABINET_SUFFIXES), None), TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        MeasureMode::VerticalBelow { search_mm: 500.0 }, 10.0, CmpOp::Eq { tol_mm: 1.0 }, false, false),
    RuleSpec::new("elec-018", 247, "电气", "固定式开关柜靠墙布置时柜后与墙净距", "＞200 mm（距墙<400mm 判为靠墙布置）",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameEndsWithAny(CABINET_SUFFIXES), None), TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        MeasureMode::CabinetWallFace { face: CabinetFace::Back, dir_attrs: CABINET_DIR_ATTR_KEYS, max_wall_mounted_mm: 400.0, }, 200.0, CmpOp::Gt, false, false),
    RuleSpec::new("elec-019", 248, "电气", "固定式开关柜靠墙布置时侧面与墙净距", "＞200 mm（距墙<400mm 判为靠墙布置）",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameEndsWithAny(CABINET_SUFFIXES), None), TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        MeasureMode::CabinetWallFace { face: CabinetFace::Side, dir_attrs: CABINET_DIR_ATTR_KEYS, max_wall_mounted_mm: 400.0, }, 200.0, CmpOp::Gt, false, false),
    RuleSpec::new("elec-b35", 263, "电气", "两机柜间距判定（>200mm 视为独立柜须 ≥800mm）", "≤200 mm 或 ≥800 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameEndsWithAny(CABINET_SUFFIXES), None), TargetSpec::SameAsSource,
        MeasureMode::Surface3D, 800.0, CmpOp::OutsideForbiddenRange { min_exclusive_mm: 200.0, max_exclusive_mm: 800.0, }, false, true),
    RuleSpec::new("elec-024", 267, "电气", "蓄电池组周围无其他工艺设备的范围", "≥750 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameContains("BT"), None), TargetSpec::Set(SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::ExcludeSpecValues(ELEC_SPEC_VALUES), None)),
        MeasureMode::Surface3D, 750.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-001", 202, "仪控", "仪表安装位置与高能管道最小间距", "≥3000 mm（DN>25 且 press>2MPa 或 TEMP>100℃）",
        SetSpec::new(INST_AND_EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::InstrumentDevice, None), TargetSpec::Set(SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, false, NamePredicate::HighEnergyPipe, None)),
        MeasureMode::Surface3D, 3000.0, CmpOp::Gte, true, false),
    RuleSpec::new("inst-002", 203, "仪控", "不同安全级仪表（1E 与 NC）安装距离", "≥1000 mm",
        SetSpec { nouns: INST_AND_EQUI_NOUNS, include_tube_union: false, insulation_filter: InsulationFilter::Any, expand_by_insulation: false, name_predicate: NamePredicate::AttrContains { keys: FUNCTION_ATTR_KEYS, needle: "1E", }, min_attr_f64: None, }, TargetSpec::Set(SetSpec { nouns: INST_AND_EQUI_NOUNS, include_tube_union: false, insulation_filter: InsulationFilter::Any, expand_by_insulation: false, name_predicate: NamePredicate::AttrContains { keys: FUNCTION_ATTR_KEYS, needle: "NC", }, min_attr_f64: None, }),
        MeasureMode::Surface3D, 1000.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-004", 204, "仪控", "不同安全级、安全列、保护组的仪表管最小间距", "≥500 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, false, NamePredicate::InstrumentTubing, None), TargetSpec::SameAsSource,
        MeasureMode::Surface3DWithPairFilter(PairExclusion::RequireDifferentSafetyGroup), 500.0, CmpOp::Gte, true, true),
    RuleSpec::new("inst-005", 205, "仪控", "仪表管道与高能管道最小间距", "≥500 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, false, NamePredicate::InstrumentTubing, None), TargetSpec::Set(SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, false, NamePredicate::HighEnergyPipe, None)),
        MeasureMode::Surface3D, 500.0, CmpOp::Gte, true, false),
    RuleSpec::new("inst-007", 207, "仪控", "两个分别固定的仪表管之间的最小间距", "≥30 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, false, NamePredicate::InstrumentTubing, None), TargetSpec::SameAsSource,
        MeasureMode::Surface3DWithPairFilter(PairExclusion::ExcludeSharedSupport), 30.0, CmpOp::Gte, true, true),
    RuleSpec::new("inst-008", 208, "仪控", "保温仪表管道沿墙敷设且不穿墙的最小间距", "≥130 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::InsulatedOnly, true, NamePredicate::InstrumentTubing, None), TargetSpec::Set(SetSpec::basic(WALL_AND_PANE_NOUNS, false)),
        MeasureMode::AlongWallNonPenetrating, 130.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-009", 209, "仪控", "仪表管道与有保温层设备的最小距离", "≥600 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, false, NamePredicate::InstrumentTubing, None), TargetSpec::Set(SetSpec::new(EQUI_NOUNS, false, InsulationFilter::InsulatedOnly, true, NamePredicate::Any, None)),
        MeasureMode::Surface3D, 600.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-010", 210, "仪控", "仪表管道与有保温层工艺管道的最小距离", "≥300 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, false, NamePredicate::InstrumentTubing, None), TargetSpec::Set(SetSpec::new(PIPE_NOUNS, true, InsulationFilter::InsulatedOnly, true, NamePredicate::NonInstrumentTubing, None)),
        MeasureMode::Surface3D, 300.0, CmpOp::Gte, true, false),
    RuleSpec::new("inst-012", 212, "仪控", "相邻需保温仪表管线间最小距离（成对除外，除共用支架）", "≥120 mm（保温厚度按 40 mm）",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::InsulatedOnly, true, NamePredicate::InstrumentTubing, None), TargetSpec::SameAsSource,
        MeasureMode::Surface3DWithPairFilter(PairExclusion::ExcludeSamePipeAndSharedSupport), 120.0, CmpOp::Gte, true, true),
    RuleSpec::new("inst-021", 221, "仪控", "保温仪表管线周围的预留空间最小距离", "≥60 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::InsulatedOnly, true, NamePredicate::InstrumentTubing, None), TargetSpec::AnyOther,
        MeasureMode::Surface3D, 60.0, CmpOp::Gte, true, false),
    RuleSpec::new("hvac-011", 297, "通风", "空调机组操作面与其他物项净距", "≥2000 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameOrSpecContainsAny(AHU_KEYWORDS), None), TargetSpec::AnyOther,
        MeasureMode::DirectedClearance { dir_attrs: CABINET_DIR_ATTR_KEYS, default_dir: [0.0, -1.0, 0.0], }, 2000.0, CmpOp::Gte, false, false),
    RuleSpec::new("layout-012", 186, "布置", "测量液体取压口与地面的最小距离", "≥1000 mm",
        SetSpec::new(VALVE_NOUNS, false, InsulationFilter::Any, false, NamePredicate::LiquidRootValve, None), TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        MeasureMode::VerticalBelow { search_mm: 2000.0 }, 1000.0, CmpOp::Gte, false, false),
    RuleSpec::new("inst-006", 206, "仪控", "仪表管道与无关设备的最小间距", "≥50 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, false, NamePredicate::InstrumentTubing, None), TargetSpec::AnyOther,
        MeasureMode::Surface3DWithPairFilter(PairExclusion::ExcludeInstrumentOwnRelated), 50.0, CmpOp::Gte, true, false),
    RuleSpec::new("inst-011", 211, "仪控", "成对出现的仪表管道（差压引压管）最大间距", "≤60 mm",
        SetSpec::new(PIPE_NOUNS, true, InsulationFilter::Any, false, NamePredicate::InstrumentTubing, None), TargetSpec::SameAsSource,
        MeasureMode::Surface3DWithPairFilter(PairExclusion::RequirePairedItubSamePipeWithHref), 60.0, CmpOp::Lte, true, true),
    RuleSpec::new("elec-009", 240, "电气", "位于电气和仪控机柜正/斜上方的桥架与机柜垂直高差", "≥300 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::ElecOrInstCabinetZone, None), TargetSpec::Set(SetSpec::basic(CABLE_TRAY_NOUNS, false)),
        MeasureMode::VerticalAboveExpandedXY { expand_xy_mm: 500.0, search_mm: 1000.0, }, 300.0, CmpOp::Gte, false, false),
    RuleSpec::new("elec-020", 249, "电气", "开关柜（TB）侧面非靠墙布置时的通道要求", "距墙＞400 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameEndsWithAny(TB_CABINET_SUFFIXES), None), TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        MeasureMode::CabinetWallFace { face: CabinetFace::Side, dir_attrs: CABINET_DIR_ATTR_KEYS, max_wall_mounted_mm: 401.0, }, 400.0, CmpOp::Gt, false, false),
    RuleSpec::new("elec-021", 264, "电气", "挂墙式配电箱箱前操作通道宽度", "≥配电箱门宽度 + 600 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::WallMountedCaseBox, None), TargetSpec::AnyOther,
        MeasureMode::DirectedClearance { dir_attrs: CABINET_DIR_ATTR_KEYS, default_dir: [0.0, -1.0, 0.0], }, 600.0, CmpOp::GteSourceAttrOrSpanPlus { attr: "DOORWIDTH" }, false, false),
    RuleSpec::new("elec-040", 280, "电气", "电气贯穿件两侧操作空间", "≥800 mm（水平径向两侧）",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameOrSpecContains("ZZZL"), None), TargetSpec::AnyOtherExcept(WALL_NOUNS),
        MeasureMode::CabinetWallFace { face: CabinetFace::Side, dir_attrs: CABINET_DIR_ATTR_KEYS, max_wall_mounted_mm: 801.0, }, 800.0, CmpOp::Gte, false, false),
    RuleSpec::new("elec-061", 285, "电气", "电气盘柜下进线电缆敷设空间", "楼板 EE 孔洞外扩 100 mm 正下方 ≥1000 mm 内无非电气物项",
        SetSpec::new(OPENING_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameOrSpecContains("EE"), None), TargetSpec::AnyOtherExcept(FLOOR_NOUNS),
        MeasureMode::BelowExpandedXYNonElec { expand_xy_mm: 100.0, search_mm: 1000.0, }, 1000.0, CmpOp::Gte, false, false),
    RuleSpec::new("layout-013", 187, "布置", "测量气体取压口与上层楼板底的最小距离", "≥2000 mm",
        SetSpec::new(VALVE_NOUNS, false, InsulationFilter::Any, false, NamePredicate::GasRootValve, None), TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        MeasureMode::VerticalAbove { search_mm: 5000.0 }, 2000.0, CmpOp::Gte, false, false),
    RuleSpec::new("elec-003", 234, "电气", "中压、低压电缆桥架底到底最小距离（高差）", "≥250 mm",
        SetSpec::new(CABLE_TRAY_NOUNS, false, InsulationFilter::Any, false, NamePredicate::TrayVoltageClassMvLv, None), TargetSpec::SameAsSource,
        MeasureMode::VerticalBottomToBottom { search_mm: 1000.0 }, 250.0, CmpOp::Gte, true, true),
    RuleSpec::new("elec-004", 235, "电气", "控制、测量电缆桥架底到底最小距离（高差）", "≥200 mm",
        SetSpec::new(CABLE_TRAY_NOUNS, false, InsulationFilter::Any, false, NamePredicate::TrayVoltageClassCm, None), TargetSpec::SameAsSource,
        MeasureMode::VerticalBottomToBottom { search_mm: 1000.0 }, 200.0, CmpOp::Gte, true, true),
    RuleSpec::new("elec-011", 241, "电气", "电缆桥架底部距人员通行通道上方距离", "≥200 mm",
        SetSpec::basic(CABLE_TRAY_NOUNS, false), TargetSpec::Set(SetSpec::new(BOX_NOUNS, false, InsulationFilter::Any, false, NamePredicate::UnderPathSite, None)),
        MeasureMode::VerticalBelow { search_mm: 1000.0 }, 200.0, CmpOp::Gte, false, false),
    RuleSpec::new("elec-014", 244, "电气", "中/低压配电变压器外壳与后壁侧壁净距", "≥800 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameEndsWithAny(TRANSFORMER_SUFFIXES), None), TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        MeasureMode::Surface3D, 800.0, CmpOp::Gte, false, false),
    RuleSpec::new("elec-016", 245, "电气", "同房间多台变压器侧面金属外壳最小净距", "≥800 mm",
        SetSpec::new(EQUI_NOUNS, false, InsulationFilter::Any, false, NamePredicate::NameEndsWithAny(TRANSFORMER_SUFFIXES), None), TargetSpec::SameAsSource,
        MeasureMode::Surface3D, 800.0, CmpOp::Gte, false, true),
    RuleSpec::new("elec-025", 268, "电气", "电气设备预埋件距墙边缘和孔洞边缘距离", "≥150 mm",
        SetSpec::new(EMBEDDED_PLATE_NOUNS, false, InsulationFilter::Any, false, NamePredicate::EmbeddedPlate, None), TargetSpec::Set(SetSpec::basic(WALL_AND_OPENING_NOUNS, false)),
        MeasureMode::Surface3D, 150.0, CmpOp::Gte, false, false),
];

/// 规则间等价或跨专业对应关系元数据（GitHub #419）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RuleRelationJson {
    /// `"exact"` 表示执行器识别条件与阈值 100% 等价；`"related"` 表示跨专业对应但含隔热或开闭区间差异。
    pub kind: &'static str,
    pub peer_id: &'static str,
    /// 完全等价对同时运行时的次要条目（前端默认可折叠重报）。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_secondary: bool,
    pub note: &'static str,
}

pub(crate) fn rule_relation_of(id: &str) -> Option<RuleRelationJson> {
    match id {
        "layout-022" => Some(RuleRelationJson {
            kind: "exact",
            peer_id: "layout-023",
            is_secondary: false,
            note: "与 layout-023 执行器口径完全等价（源表分列双金属/压力式温度计，模型均按 :YKSX=LT 与 L1+167 mm 判定）",
        }),
        "layout-023" => Some(RuleRelationJson {
            kind: "exact",
            peer_id: "layout-022",
            is_secondary: true,
            note: "与 layout-022 执行器口径完全等价（同批运行时面板默认合并至 layout-022）",
        }),
        "layout-001" => Some(RuleRelationJson {
            kind: "related",
            peer_id: "hyd-001-2",
            is_secondary: false,
            note: "对应水工 hyd-001-2（水工项另计隔热层外扩且按 >100 mm 严判；本条按 ≥100 mm 判）",
        }),
        "hyd-001-2" => Some(RuleRelationJson {
            kind: "related",
            peer_id: "layout-001",
            is_secondary: false,
            note: "对应布置 layout-001（本条计入隔热层外扩且按 >100 mm 严判；布置项按裸管 ≥100 mm 判）",
        }),
        "layout-005" => Some(RuleRelationJson {
            kind: "related",
            peer_id: "hyd-001-4",
            is_secondary: false,
            note: "对应水工 hyd-001-4 / hyd-001-5（水工拆裸管与保温管且按 >50 mm 严判；本条合并判定 ≥50 mm）",
        }),
        "hyd-001-4" => Some(RuleRelationJson {
            kind: "related",
            peer_id: "layout-005",
            is_secondary: false,
            note: "对应布置 layout-005（本条仅查裸管且按 >50 mm 严判，保温管归 hyd-001-5）",
        }),
        "layout-002" => Some(RuleRelationJson {
            kind: "related",
            peer_id: "hyd-001-3",
            is_secondary: false,
            note: "对应水工 hyd-001-3（水工项按 >50 mm 严判；本条按 ≥50 mm 判）",
        }),
        "hyd-001-3" => Some(RuleRelationJson {
            kind: "related",
            peer_id: "layout-002",
            is_secondary: false,
            note: "对应布置 layout-002（本条按 >50 mm 严判；布置项按 ≥50 mm 判）",
        }),
        _ => None,
    }
}

/// `GET /api/v1/rule-check/rules` 的目录行。
#[derive(Debug, Serialize)]
pub struct RuleCatalogRow {
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub threshold_mm: f64,
    pub unit: &'static str,
    /// 能否用 `run?precise=1` 做精确外表面距复核（见 [`precise_refinable`]）。
    pub precise_refinable: bool,
    /// 等价或跨专业对应规则说明（#419）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation: Option<RuleRelationJson>,
}

/// 该空间规则是否支持单阈值 `threshold_mm` 覆盖（排除 `Range` / `OneOf` / `OutsideForbiddenRange`）。
pub(crate) fn rule_supports_threshold_override(rule: &RuleSpec) -> bool {
    matches!(
        rule.op,
        CmpOp::Gt | CmpOp::Gte | CmpOp::Lte | CmpOp::Eq { .. } | CmpOp::GteSourceAttrOrSpanPlus { .. }
    )
}

/// 各向异性脏锥外扩半径（mm）：分离水平 `xy` 与竖向 `z`，避免竖向规则（如 `layout-004` 5m 净高）把水平方向盲目扩成 12m 立方体。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ConeExpansionRadii {
    pub xy_mm: f32,
    pub z_pos_mm: f32,
    pub z_neg_mm: f32,
}

impl ConeExpansionRadii {
    pub fn max_axis_mm(self) -> f32 { self.xy_mm.max(self.z_pos_mm).max(self.z_neg_mm) }

    pub fn merge_max(self, other: Self) -> Self {
        Self {
            xy_mm: self.xy_mm.max(other.xy_mm),
            z_pos_mm: self.z_pos_mm.max(other.z_pos_mm),
            z_neg_mm: self.z_neg_mm.max(other.z_neg_mm),
        }
    }

    pub fn add_isotropic(self, slack_mm: f32) -> Self {
        let s = slack_mm.max(0.0);
        Self { xy_mm: self.xy_mm + s, z_pos_mm: self.z_pos_mm + s, z_neg_mm: self.z_neg_mm + s, }
    }
}

/// 规则是否支持纯空间脏锥增量收窄：
/// 在增量重算时仍跑完整 scope 并按规则 ID 整规则替换，确保与全量 100% 指纹等价。
pub(crate) fn rule_supports_dirty_cone_filter(rule: &RuleSpec) -> bool { matches!(rule.op, CmpOp::Gt | CmpOp::Gte) }

/// 规则源集或目标集是否按隔热层厚度外扩包围盒。
pub(crate) fn rule_uses_insulation_expansion(rule: &RuleSpec) -> bool {
    let target_expands = matches!(
        rule.target,
        TargetSpec::Set(spec) if spec.expand_by_insulation
    ) || (matches!(rule.target, TargetSpec::SameAsSource)
        && rule.source.expand_by_insulation);
    rule.source.expand_by_insulation || target_expands
}

/// 单条单调空间规则在给定有效阈值下，脏锥外扩所需的各向异性半径（不含动态隔热层外扩）。
pub(crate) fn rule_cone_radii_mm(rule: &RuleSpec, effective_threshold: f64) -> ConeExpansionRadii {
    let base = (effective_threshold.max(0.0) as f32) + 1.0;
    match rule.measure {
        MeasureMode::Surface3D
        | MeasureMode::ParallelSurface3D { .. }
        | MeasureMode::AlongWallNonPenetrating
        | MeasureMode::Surface3DWithPairFilter(_)
        | MeasureMode::DirectedClearance { .. } => ConeExpansionRadii {
            xy_mm: base,
            z_pos_mm: base,
            z_neg_mm: base,
        },
        MeasureMode::ParallelHorizontalSide { .. } => ConeExpansionRadii {
            xy_mm: base,
            z_pos_mm: 1.0,
            z_neg_mm: 1.0,
        },
        MeasureMode::CabinetWallFace {
            max_wall_mounted_mm,
            ..
        } => ConeExpansionRadii {
            xy_mm: base.max(max_wall_mounted_mm),
            z_pos_mm: 1.0,
            z_neg_mm: 1.0,
        },
        MeasureMode::VerticalAbove { search_mm }
        | MeasureMode::VerticalBottomToAboveBottom { search_mm }
        | MeasureMode::VerticalBelow { search_mm }
        | MeasureMode::CrossingVertical { search_mm, .. }
        | MeasureMode::VerticalBottomToBottom { search_mm } => {
            let reach = base.max(search_mm);
            ConeExpansionRadii { xy_mm: 1.0, z_pos_mm: reach, z_neg_mm: reach, }
        }
        MeasureMode::WallOrUpperSlab { search_mm } => {
            let z_reach = base.max(search_mm);
            ConeExpansionRadii { xy_mm: base, z_pos_mm: z_reach, z_neg_mm: z_reach, }
        }
        MeasureMode::VerticalAboveExpandedXY { expand_xy_mm, search_mm, }
        | MeasureMode::BelowExpandedXYNonElec {
            expand_xy_mm,
            search_mm,
        } => {
            let z_reach = base.max(search_mm);
            ConeExpansionRadii { xy_mm: expand_xy_mm.max(1.0), z_pos_mm: z_reach, z_neg_mm: z_reach, }
        }
    }
}

pub(crate) fn expand_anisotropic(aabb: &Aabb, radii: ConeExpansionRadii) -> Aabb {
    Aabb::new(
        Point::new(aabb.mins.x - radii.xy_mm, aabb.mins.y - radii.xy_mm, aabb.mins.z - radii.z_neg_mm),
        Point::new(aabb.maxs.x + radii.xy_mm, aabb.maxs.y + radii.xy_mm, aabb.maxs.z + radii.z_pos_mm),
    )
}

/// 规则目录（对外可见的表驱动清单本身）。
pub fn rules_catalog() -> Vec<RuleCatalogRow> {
    RULES
        .iter()
        .map(|r| RuleCatalogRow {
            id: r.id,
            issue: r.issue,
            discipline: r.discipline,
            title: r.title,
            requirement: r.requirement,
            threshold_mm: r.threshold_mm,
            unit: UNIT,
            precise_refinable: precise_refinable(r),
            relation: rule_relation_of(r.id),
        })
        .collect()
}

/// 按 id 选规则；`None`/空列表 = 全部内置规则。未知 id 单独返回交给上层报 400。
pub(crate) fn select_rules(ids: Option<&[String]>) -> (Vec<&'static RuleSpec>, Vec<String>) {
    types::select_rules_by_id(RULES, ids, |r| r.id)
}

// 响应 JSON

#[derive(Debug, Serialize)]
pub struct ItemJson {
    pub refno: RefU64,
    pub noun: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct WitnessJson {
    pub source_point: [f32; 3],
    pub target_point: [f32; 3],
    pub intersects: bool,
    pub method: &'static str,
}

impl From<precise::ExactWitness> for WitnessJson {
    fn from(w: precise::ExactWitness) -> Self {
        Self {
            source_point: w.source_point,
            target_point: w.target_point,
            intersects: w.intersects,
            method: w.method,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ViolationJson {
    pub source: ItemJson,
    pub target: ItemJson,
    /// 实测值（mm），口径见 `accuracy`。
    pub measured_mm: f32,
    pub threshold_mm: f64,
    /// `measured - threshold`：负值即缺口量（`Gt` 规则下 `0.0` 也违规）。
    pub margin_mm: f32,
    /// 供前端模型高亮定位的 `a_b` refno 列表。
    pub highlight_refnos: Vec<String>,
    /// `measured_mm` 的口径：`aabb`（AABB 盒距，真实外表面距的下界）或 `exact-surface`
    /// （真实三角网格外表面距，已扣隔热层外扩）。
    pub accuracy: &'static str,
    /// 精确外表面距（mm，未扣隔热层），只在 `precise=1` 且两侧都有网格时给出。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact_surface_mm: Option<f32>,
    /// 精确复核下的两侧几何见证点（世界 mm 坐标），只在 `precise=1` 且命中真实表面时给出。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub witness: Option<WitnessJson>,
    /// 源或目标（或其所在 BRAN / PIPE）叫 E3D 复制名 `Copy-of-…` / `Copy-(n)-of-…`：多半是复制后
    /// 没挪开、与原件重叠的副本。只做标记，不影响判定。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub copy_named: bool,
}

#[derive(Debug, Serialize)]
pub struct RuleResultJson {
    #[serde(flatten)]
    pub assessment: crate::coverage::Assessment,
    pub pending_reviews: Vec<crate::coverage::PendingReview>,
    pub id: &'static str,
    pub issue: u32,
    pub discipline: &'static str,
    pub title: &'static str,
    pub requirement: &'static str,
    pub unit: &'static str,
    /// 参与校验的源/目标物项数。
    pub source_items: usize,
    pub target_items: usize,
    /// 全量违规数（不受返回截断影响）。
    pub violation_total: usize,
    pub violations: Vec<ViolationJson>,
    pub truncated: bool,
    /// `precise=1` 时的复核统计；缺省 AABB 口径不出这格。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precise: Option<PreciseStatsJson>,
    /// 等价或跨专业对应规则说明（#419）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation: Option<RuleRelationJson>,
}

/// `precise=1` 时每条规则的复核统计。
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct PreciseStatsJson {
    /// 规则能否复核（[`precise_refinable`]）；不能复核的规则结果与 AABB 口径相同。
    pub refinable: bool,
    /// AABB 口径下有违规的源物项数（复核前）。
    pub aabb_findings: usize,
    /// 参与复核的（源, 目标）候选数。
    pub candidates: usize,
    /// 拿到精确结论的候选数。
    pub exact: usize,
    /// 任一侧缺网格、按 AABB 口径保留的候选数。
    pub unavailable: usize,
    /// 因超过 `MAX_PRECISE_PAIRS` 未精算、按 AABB 口径保留的候选数。
    pub capped: usize,
    /// 复核后全部候选都过了阈值、整条清掉的源物项数。
    pub cleared: usize,
    /// 互检规则两个方向折成一条时合并掉的源物项数。
    pub dedup_merged: usize,
    /// 最终保留的检出数（等于 `violation_total`）。
    pub kept: usize,
}

fn is_zero_usize(v: &usize) -> bool { *v == 0 }

#[derive(Debug, Serialize)]
pub struct RuleCheckResponse {
    /// 全局空间树状态（非 Ready 时结果为空并在 warnings 说明）。
    pub tree_state: String,
    /// 是否做了精确外表面距复核（`precise=1` 且全量或部分精算成功）。
    pub precise: bool,
    /// `precise=1` 时的执行状态：`full` 全量精算、`partial` 超上限部分精算、`failed` 任务异常未执行。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub precise_status: Option<&'static str>,
    /// `precise=1` 时归并去重后的无序候选对总数。
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub precise_pairs_total: usize,
    /// `precise=1` 时因超过 `MAX_PRECISE_PAIRS` 未精算的无序候选对数。
    #[serde(skip_serializing_if = "is_zero_usize")]
    pub precise_pairs_capped: usize,
    pub rules_run: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_applied: Option<Vec<String>>,
    pub results: Vec<RuleResultJson>,
    pub elapsed_ms: u128,
    pub warnings: Vec<String>,
}
