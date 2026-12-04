//! 三维模型规则校验引擎骨架（GitHub #175）。
//!
//! 一条规则 = 物项识别集（noun 白名单 ± 隐式管身并集盒）+ 度量（最近净距）+ 阈值 + 排除项，
//! 全部落在 [`RuleSpec`] 数据表里，加规则不改执行器。识别谓词后续按工单扩展
//! （NAME 模式 / attmap 属性谓词）。度量缺省走 AABB 盒距；`run?precise=1` 时净距类规则
//! 再按 `surface_clearance` 的真实网格外表面距复核（[`precise`]）。
//! 本骨架带两条样板规则端到端走通：
//!
//! - `layout-001` 布置#1：管道与墙、柱、梁、下方楼板顶（装修层）净距 ≥100mm
//! - `layout-005` 布置#5：两管道净空距离 ≥50mm（不含法兰与阀门）
//!
//! 入口 `GET /api/v1/rule-check/run`（handler 仿 `spatial_nearest_clearance`）。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

use aios_core::accel_tree::acceleration_tree::{AccelerationTree, RStarBoundingBox};
use aios_core::room::room::GLOBAL_AABB_TREE;
use aios_core::{RefU64, SUL_DB};
use parry3d::bounding_volume::Aabb;
use parry3d::math::{Point, Vector};
use serde::{Deserialize, Serialize};

use crate::fast_model::spatial_query::{self, ElementAttributes};
use crate::fast_model::{spatial_state, spatial_tube_index};

/// BRAN 拓扑原语（GitHub #176）：成员序列/流向/焊缝定位/前后直管段测量，
/// 直管段、坡度、流向、焊缝间距类规则（S3 族）共用。
pub mod bran;

/// 表驱动 BRAN 拓扑校验规则（S3 族，GitHub #320 / #314）。
pub mod bran_rules;

/// 房间/区域语义原语（GitHub #177）：room_no、房间块、`:Firezone`、区域 SITE 发现，
/// 电气房间矩阵、火灾分区、室内无关管道类规则（S6 族）共用。
pub mod room;

/// 表驱动房间语义校验规则（S6 族，配电室通道矩阵、蓄电池通道与出口数，GitHub #250–#262 / #265–#266 / #271–#273）。
pub mod room_rules;

/// 属性 / 命名 / 人员通道 / 桥架分层序列 / 火灾分区规则（S4/S5/S6/S8 族，GitHub #191–#284）。
pub mod attr_rules;

/// 净距类规则的精确外表面距复核（`run?precise=1`）：AABB 口径不过阈值的候选再按真实网格求距。
pub mod precise;

/// 规则校验数据就绪度自检（GitHub #513 M3-1，`GET /api/v1/rule-check/readiness-audit`）。
pub mod readiness;

/// 统一 CheckRun 与归一化违规项 SurrealDB 持久化层（GitHub #513）。
pub mod store;

/// 统一异步规则校验编排器（GitHub #513，`POST /api/v1/rule-check/runs`）。
pub mod orchestrator;

/// 规则校验豁免库（Waiver DB，#513 M2-2）与 BCF 3D 视点构造（M2-4）。
pub mod waiver;

/// 项目级版本化规则包治理（#513 M2-3：`enabled` / `threshold_mm` / `severity` + CAS 回滚）。
pub mod governance;

/// 增量局部重算（#513 M3-2：`POST /api/v1/rule-check/run-delta` 脏锥扩圈、补丁合并与全量等价对拍）。
pub mod delta;

pub const UNIT: &str = "mm";
/// 每条规则最多回报多少条违规（再多的截断，由 `truncated` 标记说明）。
pub const MAX_VIOLATIONS_PER_RULE: usize = 500;
/// `ViolationJson::accuracy`：AABB 盒距（真实外表面距的下界）。
pub const ACCURACY_AABB: &str = "aabb";
/// `ViolationJson::accuracy`：真实三角网格外表面距（已扣隔热层外扩）。
pub const ACCURACY_EXACT_SURFACE: &str =
    crate::fast_model::surface_clearance::ACCURACY_EXACT_SURFACE;
/// 精确复核上界的余量（mm）：落在阈值附近的候选也拿到精确值再比。
const PRECISE_BOUND_SLACK_MM: f32 = 1.0;
/// 一次 `run` 最多精确复核的候选对数；超过时整批按 AABB 口径出结果并在 warnings 说明。
pub const MAX_PRECISE_PAIRS: usize = 300_000;
/// 全量枚举条目用的世界探针：够大就行，树条目都落在 E3D 模型毫米坐标里。
const WORLD_EXTENT: f32 = 1.0e9;

// ---------------------------------------------------------------------------
// 规则定义（表驱动）
// ---------------------------------------------------------------------------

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
    NameContainsWhenNoun {
        nouns: &'static [&'static str],
        needle: &'static str,
    },
    /// 匹配元素 `NAME` / `SPREF` / `STEXT` / `DESC` 任一字段（用于 `CPK00492`、`ZV`、`VAF`、`VAI` 等）。
    NameOrSpecContains(&'static str),
    /// 匹配元素任意指定属性（如 `[":YKSX", "YKSX"]`）含关键字（布置#22–#25 仪控管座识别）。
    AttrContains {
        keys: &'static [&'static str],
        needle: &'static str,
    },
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
/// - `nouns`：noun 白名单；
/// - `include_tube_union`：把 `tubi_relate` 的按 BRAN 合并盒并进集合；
/// - `insulation_filter`：按 `INSU` 过滤裸管 / 隔热层管；
/// - `expand_by_insulation`：按 `INSU` 厚度（mm）外扩 AABB，模拟隔热层外表面；
/// - `name_predicate`：名称/编码匹配谓词；
/// - `min_attr_f64`：数值属性下限过滤（如 `("TEMP", 60.0)` 筛 ≥60℃ 高温管，支持 BRAN 继承）。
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
    /// 缺省回退 `default_dir`）的定向安装走廊净距：基于 Minkowski 差射线–AABB 求交（布置#22–#25 管座上方空间）。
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
    CabinetWallFace {
        face: CabinetFace,
        dir_attrs: &'static [&'static str],
        max_wall_mounted_mm: f32,
    },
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
/// 禁区开区间 `OutsideForbiddenRange` 以及动态叠加基准值的 `GteSourceAttrOrSpanPlus`。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CmpOp {
    Gt,
    Gte,
    Lte,
    Eq {
        tol_mm: f64,
    },
    Range {
        min_mm: f64,
        max_mm: f64,
    },
    OneOf {
        values_mm: &'static [f64],
        tol_mm: f64,
    },
    /// 禁区开区间：`measured ≤ min_exclusive_mm`（视作同排并柜）或 `measured ≥ max_exclusive_mm` 均通过；
    /// 落入 `(min_exclusive_mm, max_exclusive_mm)` 判违规（电气#B35：>200 mm 视为不同柜须 ≥800 mm）。
    OutsideForbiddenRange {
        min_exclusive_mm: f64,
        max_exclusive_mm: f64,
    },
    /// 动态下限：`measured ≥ attr_f64(item, attr).unwrap_or(max_axis_span(item.aabb)) + rule.threshold_mm`。
    GteSourceAttrOrSpanPlus {
        attr: &'static str,
    },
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
    /// 两侧 BRAN 头尾相连的不过阈值候选（见 [`brans_linked`]）。
    pub exclude_same_bran: bool,
    /// 物项互检时把 (a,b) 与 (b,a) 折成一条。
    pub dedup_pairs: bool,
}

/// 结构目标集（墙 / 楼板 / 柱 / 梁）。
const STRUCTURE_NOUNS: &[&str] = &[
    "WALL", "GWALL", "CWALL", "STWALL", "PANE", "FLOOR", "COLU", "SCTN", "GENSEC", "BEAM",
];

/// 纯墙体目标集（水工#4-1 洒水喷头与墙距离）。
const WALL_NOUNS: &[&str] = &["WALL", "GWALL", "CWALL", "STWALL"];

/// 楼板目标集（水工#4-2 上层楼板底 / 水工#5 下方楼板顶）。
const FLOOR_NOUNS: &[&str] = &["FLOOR", "PANE"];

/// 墙与楼板目标集（水工#2-2 焊缝与墙、板净空）。
const WALL_FLOOR_NOUNS: &[&str] = &["WALL", "GWALL", "CWALL", "STWALL", "PANE", "FLOOR"];

/// 管道全部件（BRAN 下所有带几何的元件）。
const PIPE_NOUNS: &[&str] = &[
    "TUBE", "ELBO", "BEND", "TEE", "REDU", "OLET", "CAP", "WELD", "PCOM", "SPBL", "FLAN", "FLANGE",
    "FBLI", "FLBI", "VALV", "GASK", "ATTA", "VTEX", "FIXI", "SEAM", "SCOM",
];

/// 管身口径（不含法兰和阀门）。
const PIPE_BODY_NOUNS: &[&str] = &[
    "TUBE", "ELBO", "BEND", "TEE", "REDU", "OLET", "CAP", "WELD", "PCOM", "SPBL", "SEAM", "SCOM",
];

/// 法兰类元件 noun（水工#1-1 / #1-3）。
const FLANGE_NOUNS: &[&str] = &["FLAN", "FLANGE", "FBLI", "FLBI"];
/// 通风风管法兰与插条/加固接口 noun（通风#2 / #3）。
const HVAC_FLANGE_NOUNS: &[&str] = &["FLAN", "FLANGE", "FBLI", "FLBI", "SJOI", "STIF"];

/// 阀门类元件 noun（水工#3-1 阀门手轮外缘净距）。
const VALVE_NOUNS: &[&str] = &["VALV"];

/// 洒水喷头可能落入的元件 noun（再经 `name_contains: Some("CPK00492")` 精确筛出）。
const SPRINKLER_NOUNS: &[&str] = &[
    "INST", "PCOM", "NOZZ", "EQUI", "VALV", "FITT", "FIXI", "ATTA", "SCOM", "SUBE",
];

/// 焊缝元件 noun（水工#2-1 / #2-2）。
const WELD_NOUNS: &[&str] = &["WELD"];

/// 支吊架类元件 noun（水工#2-1）。
const SUPPORT_NOUNS: &[&str] = &["SUPP", "HANG", "HANGER", "ANCI", "REST", "ATTA", "FIXI"];

/// 通风排风口/风口 noun（通风#5）。
const GRIL_NOUNS: &[&str] = &["GRIL"];

/// 防火阀 / 风阀 noun（通风#7 / #9）。
const DAMP_NOUNS: &[&str] = &["DAMP"];

/// 防火阀与电动隔离阀（通风#14 / #15：DAMP 或 VALV，再经 VAF/VAI 关键字筛选）。
const DAMPER_VALVE_NOUNS: &[&str] = &["DAMP", "VALV"];

/// 孔洞类元件 noun（通风#9 / #10）。
const OPENING_NOUNS: &[&str] = &["HOLE", "OPEN", "SLH", "FITT", "FIXI", "NBOX", "NCYL"];

/// 管道与风管合集（通风#10 管道与孔洞四周净距）。
const PIPE_AND_DUCT_NOUNS: &[&str] = &[
    "TUBE", "ELBO", "BEND", "TEE", "REDU", "OLET", "CAP", "WELD", "PCOM", "SPBL", "FLAN", "FLANGE",
    "FBLI", "FLBI", "VALV", "GASK", "ATTA", "VTEX", "FIXI", "SEAM", "SCOM", "STRT", "TAPE", "TRNS",
    "BRCO", "OFST", "THRE", "MESH",
];

/// 设备 noun（通风#12 风机：含 ZV 关键字的 EQUI/EQUIP）。
const EQUI_NOUNS: &[&str] = &["EQUI", "EQUIP"];

/// 通风#7 防火阀允许入墙距离（mm）。
const FIRE_DAMPER_WALL_DIST_MM: &[f64] = &[175.0, 225.0];

/// 通风风管元件 noun（通风#1 两风管净距）。
const DUCT_NOUNS: &[&str] = &[
    "STRT", "TAPE", "TRNS", "BRCO", "OFST", "THRE", "BEND", "ELBO", "TEE", "REDU", "CAP", "MESH",
];

/// 电缆桥架元件 noun（含 `FTUB`/`FTUBE`，覆盖电气#1/#2/#5/#6/#7/#8/#62）。
const CABLE_TRAY_NOUNS: &[&str] = &["CTRAY", "FTUB", "FTUBE", "CABLE", "TRYB", "TRYS"];

/// 布置#6 法兰集：`FLAN`/`FLANGE` 全收，`PCOM`/`FBLI`/`FLBI` 仅收命名含 `KD` 者。
const LAYOUT_FLANGE_NOUNS: &[&str] = &["FLAN", "FLANGE", "PCOM", "FBLI", "FLBI"];
const LAYOUT_FLANGE_KD_ONLY_NOUNS: &[&str] = &["PCOM", "FBLI", "FLBI"];

/// 仪表元件 noun（仪控#17 带毛细管通风温度开关：INST 名含 ST）。
const INST_NOUNS: &[&str] = &["INST"];

/// 执行机构与阀门远传 noun（布置#19：VALV 全收，QUIP/EQUI/EQUIP 仅收命名含 `-YC` 者）。
const ACTUATOR_NOUNS: &[&str] = &["VALV", "QUIP", "EQUI", "EQUIP"];
const REMOTE_ACTUATOR_NOUNS: &[&str] = &["QUIP", "EQUI", "EQUIP"];

/// 仪控管座 noun（布置#22–#25：OLET 的 `:YKSX`/`YKSX` 含仪表位号）。
const OLET_NOUNS: &[&str] = &["OLET"];
const YKSX_ATTR_KEYS: &[&str] = &[":YKSX", "YKSX"];
const OLET_DIR_ATTR_KEYS: &[&str] = &["P1_P2_DIR", "P2_DIR", "DIR", "SPSP", ":MDSComment", "ORI"];

/// 配电开关柜命名后缀（电气#17/#18/#19/#B35：EQUI NAME 以 RD/DL/TB 结尾）。
const CABINET_SUFFIXES: &[&str] = &["RD", "DL", "TB"];
const CABINET_DIR_ATTR_KEYS: &[&str] = &["FRONT_DIR", "DIR", "ORI"];

/// 电气专业 `spec_value`（与 `options::default_spec_value_rules` 的 `ELEC/DIANQI/电气 => 2` 一致）。
const ELEC_SPEC_VALUES: &[i64] = &[2];

/// 仪表本体及仪控设备 noun 合集（仪控#1/#2：`INST` 与 `EQUI/EQUIP`）。
const INST_AND_EQUI_NOUNS: &[&str] = &["INST", "EQUI", "EQUIP"];

/// 墙体与板墙目标集（仪控#8 保温仪表管沿墙敷设且不穿墙）。
const WALL_AND_PANE_NOUNS: &[&str] = &["WALL", "GWALL", "CWALL", "STWALL", "PANE"];

/// 安全级属性键（仪控#2/#4：`:FUNCTION` / `FUNCTION`）。
const FUNCTION_ATTR_KEYS: &[&str] = &[":FUNCTION", "FUNCTION"];

/// 空调机组识别关键字（通风#11）。
const AHU_KEYWORDS: &[&str] = &["AHU", "ACU", "CLG", "空调"];

/// TB 后缀配电柜（电气#20 开关柜侧面非靠墙布置）。
const TB_CABINET_SUFFIXES: &[&str] = &["TB"];

/// 人员通道包络盒 noun（电气#11）。
const BOX_NOUNS: &[&str] = &["BOX"];

/// 配电变压器命名后缀（电气#14/#16：EQUI NAME 以 TR 结尾）。
const TRANSFORMER_SUFFIXES: &[&str] = &["TR"];

/// 电气预埋件可能落入的 noun 与墙/孔洞目标集（电气#25）。
const EMBEDDED_PLATE_NOUNS: &[&str] = &["PANE", "BOX", "FIXI", "FITT", "EQUI", "SCOM", "SUBE"];
const WALL_AND_OPENING_NOUNS: &[&str] = &[
    "WALL", "GWALL", "CWALL", "STWALL", "HOLE", "OPEN", "SLH", "NBOX", "NCYL",
];

/// 内置规则表：新规则在这里加一行，执行器不用动。
pub static RULES: &[RuleSpec] = &[
    RuleSpec {
        id: "layout-001",
        issue: 178,
        discipline: "布置",
        title: "管道与墙、柱、梁、下方楼板顶净距",
        requirement: "≥100mm",
        source: SetSpec::basic(PIPE_NOUNS, true),
        target: TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-005",
        issue: 182,
        discipline: "布置",
        title: "两管道净空距离（不考虑法兰和阀门，需考虑保温和伴热）",
        requirement: "≥50mm",
        source: SetSpec {
            nouns: PIPE_BODY_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: true,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3D,
        threshold_mm: 50.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "hyd-001-1",
        issue: 307,
        discipline: "水工",
        title: "有法兰裸管：管外壁至邻管法兰外缘净距",
        requirement: "＞25 mm",
        source: SetSpec {
            nouns: PIPE_BODY_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::BareOnly,
            expand_by_insulation: false,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(FLANGE_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 25.0,
        op: CmpOp::Gt,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hyd-001-2",
        issue: 308,
        discipline: "水工",
        title: "管道外表面或隔热层外表面与柱、梁、墙、板最小净距",
        requirement: "＞100 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: true,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 100.0,
        op: CmpOp::Gt,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hyd-001-3",
        issue: 309,
        discipline: "水工",
        title: "法兰外缘与柱、梁、墙、板最小净距",
        requirement: "＞50 mm",
        source: SetSpec {
            name_predicate: NamePredicate::PipeFlange,
            ..SetSpec::basic(FLANGE_NOUNS, false)
        },
        target: TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 50.0,
        op: CmpOp::Gt,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hyd-001-4",
        issue: 310,
        discipline: "水工",
        title: "无法兰裸管管外壁间净距",
        requirement: "＞50 mm",
        source: SetSpec {
            nouns: PIPE_BODY_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::BareOnly,
            expand_by_insulation: false,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3D,
        threshold_mm: 50.0,
        op: CmpOp::Gt,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "hyd-001-5",
        issue: 311,
        discipline: "水工",
        title: "无法兰有隔热层管与邻管（隔热层）外表面净距",
        requirement: "＞50 mm",
        source: SetSpec {
            nouns: PIPE_BODY_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::InsulatedOnly,
            expand_by_insulation: true,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec {
            nouns: PIPE_BODY_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: true,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        }),
        measure: MeasureMode::Surface3D,
        threshold_mm: 50.0,
        op: CmpOp::Gt,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "hyd-002-1",
        issue: 312,
        discipline: "水工",
        title: "管道环焊缝 WELD 与支吊架边缘净距",
        requirement: "≥50 mm",
        source: SetSpec::basic(WELD_NOUNS, false),
        target: TargetSpec::Set(SetSpec::basic(SUPPORT_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 50.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hyd-002-2",
        issue: 313,
        discipline: "水工",
        title: "焊缝与墙、板净空",
        requirement: "≥100 mm",
        source: SetSpec::basic(WELD_NOUNS, false),
        target: TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hyd-003-1",
        issue: 316,
        discipline: "水工",
        title: "阀门手轮外缘之间净距",
        requirement: "＞100 mm",
        source: SetSpec::basic(VALVE_NOUNS, false),
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3D,
        threshold_mm: 100.0,
        op: CmpOp::Gt,
        exclude_same_bran: false,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "hyd-004-1",
        issue: 317,
        discipline: "水工",
        title: "直立/下垂型标准覆盖面积洒水喷头与墙距离",
        requirement: "≥100 mm",
        source: SetSpec {
            nouns: SPRINKLER_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameOrSpecContains("CPK00492"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hyd-004-2",
        issue: 318,
        discipline: "水工",
        title: "直立/下垂标准覆盖及扩大覆盖喷头溅水盘与上层楼板底距离",
        requirement: "75~150 mm",
        source: SetSpec {
            nouns: SPRINKLER_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameOrSpecContains("CPK00492"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        measure: MeasureMode::VerticalAbove { search_mm: 5000.0 },
        threshold_mm: 75.0,
        op: CmpOp::Range {
            min_mm: 75.0,
            max_mm: 150.0,
        },
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hyd-005",
        issue: 319,
        discipline: "水工",
        title: "管道与楼板顶部（下方）净空",
        requirement: "≥200 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: true,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        measure: MeasureMode::VerticalBelow { search_mm: 500.0 },
        threshold_mm: 200.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hvac-005",
        issue: 291,
        discipline: "通风",
        title: "蓄电池间排风口（字符 E）上边缘与上层楼板距离",
        requirement: "≤100 mm",
        source: SetSpec {
            nouns: GRIL_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContains("E"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        measure: MeasureMode::VerticalAbove { search_mm: 5000.0 },
        threshold_mm: 100.0,
        op: CmpOp::Lte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hvac-007",
        issue: 293,
        discipline: "通风",
        title: "防火阀入墙距离",
        requirement: "=175 或 225 mm",
        source: SetSpec::basic(DAMP_NOUNS, false),
        target: TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 175.0,
        op: CmpOp::OneOf {
            values_mm: FIRE_DAMPER_WALL_DIST_MM,
            tol_mm: 5.0,
        },
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hvac-009",
        issue: 295,
        discipline: "通风",
        title: "防火阀与孔洞四周净距",
        requirement: "≥150 mm",
        source: SetSpec::basic(DAMP_NOUNS, false),
        target: TargetSpec::Set(SetSpec::basic(OPENING_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 150.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hvac-010",
        issue: 296,
        discipline: "通风",
        title: "管道与孔洞四周净距",
        requirement: "≥100 mm",
        source: SetSpec::basic(PIPE_AND_DUCT_NOUNS, true),
        target: TargetSpec::Set(SetSpec::basic(OPENING_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hvac-012",
        issue: 298,
        discipline: "通风",
        title: "风机与其他物项净距",
        requirement: "≥800 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameOrSpecContains("ZV"),
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::Surface3D,
        threshold_mm: 800.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hvac-014",
        issue: 299,
        discipline: "通风",
        title: "防火阀（VAF）执行机构侧与其他物项净距",
        requirement: "≥350 mm",
        source: SetSpec {
            nouns: DAMPER_VALVE_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameOrSpecContains("VAF"),
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::Surface3D,
        threshold_mm: 350.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hvac-015",
        issue: 300,
        discipline: "通风",
        title: "电动隔离阀（VAI）执行机构侧与其他物项净距",
        requirement: "≥700 mm",
        source: SetSpec {
            nouns: DAMPER_VALVE_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameOrSpecContains("VAI"),
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::Surface3D,
        threshold_mm: 700.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hvac-001",
        issue: 287,
        discipline: "通风",
        title: "两风管净距",
        requirement: "≥100 mm",
        source: SetSpec::basic(DUCT_NOUNS, false),
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3D,
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "hvac-002",
        issue: 288,
        discipline: "通风",
        title: "法兰管件外缘与墙、柱、梁、板净距",
        requirement: "≥50 mm",
        source: SetSpec {
            name_predicate: NamePredicate::HvacFlange,
            ..SetSpec::basic(HVAC_FLANGE_NOUNS, false)
        },
        target: TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 50.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hvac-003",
        issue: 289,
        discipline: "通风",
        title: "两法兰突出外缘净距（平行布置时）",
        requirement: "≥25 mm",
        source: SetSpec {
            name_predicate: NamePredicate::HvacFlange,
            ..SetSpec::basic(HVAC_FLANGE_NOUNS, false)
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3D,
        threshold_mm: 25.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "hvac-004",
        issue: 290,
        discipline: "通风",
        title: "风阀（TYPE:DAMP）执行机构净空净距",
        requirement: "≥100 mm",
        source: SetSpec::basic(DAMP_NOUNS, false),
        target: TargetSpec::AnyOther,
        measure: MeasureMode::Surface3D,
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-062",
        issue: 286,
        discipline: "电气",
        title: "桥架 BRANCH 周围高温管道检查（≥60℃ 无保温）",
        requirement: "≥1000 mm",
        source: SetSpec::basic(CABLE_TRAY_NOUNS, false),
        target: TargetSpec::Set(SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::BareOnly,
            expand_by_insulation: false,
            name_predicate: NamePredicate::Any,
            min_attr_f64: Some(("TEMP", 60.0)),
        }),
        measure: MeasureMode::Surface3D,
        threshold_mm: 1000.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-039",
        issue: 279,
        discipline: "电气",
        title: "电气贯穿件周围净空（除所穿墙体）",
        requirement: "≥800 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameOrSpecContains("ZZZL"),
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOtherExcept(WALL_NOUNS),
        measure: MeasureMode::Surface3D,
        threshold_mm: 800.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-041",
        issue: 281,
        discipline: "电气",
        title: "电气贯穿件距地面高度",
        requirement: "≥1500 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameOrSpecContains("ZZZL"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        measure: MeasureMode::VerticalBelow { search_mm: 2000.0 },
        threshold_mm: 1500.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-002",
        issue: 179,
        discipline: "布置",
        title: "法兰等管件外缘与墙、柱、梁、下方楼板顶净距",
        requirement: "≥50 mm",
        source: SetSpec {
            name_predicate: NamePredicate::PipeFlange,
            ..SetSpec::basic(FLANGE_NOUNS, false)
        },
        target: TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 50.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-003",
        issue: 180,
        discipline: "布置",
        title: "阀门手轮与墙、柱、梁、下方楼板顶净距",
        requirement: "≥100 mm",
        source: SetSpec::basic(VALVE_NOUNS, false),
        target: TargetSpec::Set(SetSpec::basic(STRUCTURE_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-004",
        issue: 181,
        discipline: "布置",
        title: "管道与上方楼板底部净空",
        requirement: "≥300 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: true,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        measure: MeasureMode::VerticalAbove { search_mm: 5000.0 },
        threshold_mm: 300.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-006",
        issue: 183,
        discipline: "布置",
        title: "法兰突出外缘与管道净距",
        requirement: "≥25 mm",
        source: SetSpec {
            nouns: LAYOUT_FLANGE_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContainsWhenNoun {
                nouns: LAYOUT_FLANGE_KD_ONLY_NOUNS,
                needle: "KD",
            },
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(PIPE_BODY_NOUNS, true)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 25.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-007",
        issue: 184,
        discipline: "布置",
        title: "阀门手轮（含检修空间）上方净空",
        requirement: "≥100 mm",
        source: SetSpec::basic(VALVE_NOUNS, false),
        target: TargetSpec::AnyOther,
        measure: MeasureMode::VerticalAbove { search_mm: 500.0 },
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-008",
        issue: 185,
        discipline: "布置",
        title: "平行布置阀门整体的净距离",
        requirement: "≥100 mm",
        source: SetSpec::basic(VALVE_NOUNS, false),
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3D,
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "elec-007",
        issue: 238,
        discipline: "电气",
        title: "水平电缆桥架底距上层地板底部距离",
        requirement: "≥300 mm",
        source: SetSpec::basic(CABLE_TRAY_NOUNS, false),
        target: TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        measure: MeasureMode::VerticalBottomToAboveBottom { search_mm: 5000.0 },
        threshold_mm: 300.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-008",
        issue: 239,
        discipline: "电气",
        title: "电缆桥架侧边距墙体最小距离",
        requirement: "≥50 mm",
        source: SetSpec::basic(CABLE_TRAY_NOUNS, false),
        target: TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 50.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-013",
        issue: 213,
        discipline: "仪控",
        title: "湿度传感器（EQUIP，名含 MZ）与墙或上层楼板底最小距离",
        requirement: "≥300 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContains("MZ"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        measure: MeasureMode::WallOrUpperSlab { search_mm: 5000.0 },
        threshold_mm: 300.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-014",
        issue: 214,
        discipline: "仪控",
        title: "湿度开关（EQUIP，名含 SZ）与墙或上层楼板底最小距离",
        requirement: "≥250 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContains("SZ"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        measure: MeasureMode::WallOrUpperSlab { search_mm: 5000.0 },
        threshold_mm: 250.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-015",
        issue: 215,
        discipline: "仪控",
        title: "通风流量开关（EQUIP，名含 SD）与墙或上层楼板底最小距离",
        requirement: "≥300 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContains("SD"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        measure: MeasureMode::WallOrUpperSlab { search_mm: 5000.0 },
        threshold_mm: 300.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-016",
        issue: 216,
        discipline: "仪控",
        title: "通风温度开关（EQUIP，名含 ST）与墙或上层楼板底最小距离",
        requirement: "≥300 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContains("ST"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        measure: MeasureMode::WallOrUpperSlab { search_mm: 5000.0 },
        threshold_mm: 300.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-017",
        issue: 217,
        discipline: "仪控",
        title: "通风温度开关带毛细管（INST，名含 ST）与墙或上层楼板底最小距离",
        requirement: "≥150 mm",
        source: SetSpec {
            nouns: INST_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContains("ST"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        measure: MeasureMode::WallOrUpperSlab { search_mm: 5000.0 },
        threshold_mm: 150.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-018",
        issue: 218,
        discipline: "仪控",
        title: "通风温度传感器（EQUIP，名含 MT）与墙或上层楼板底最小距离",
        requirement: "≥插入深度+表头长度(按50mm) mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContains("MT"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_FLOOR_NOUNS, false)),
        measure: MeasureMode::WallOrUpperSlab { search_mm: 5000.0 },
        threshold_mm: 50.0,
        op: CmpOp::GteSourceAttrOrSpanPlus { attr: "INSDEPTH" },
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-019",
        issue: 219,
        discipline: "仪控",
        title: "R134a 泄漏探测仪（EQUIP,MZ）安装与地面距离",
        requirement: "≤500 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContains("MZ"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        measure: MeasureMode::VerticalBelow { search_mm: 5000.0 },
        threshold_mm: 500.0,
        op: CmpOp::Lte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-019",
        issue: 190,
        discipline: "布置",
        title: "执行机构边缘（阀门、阀门远传 -YC）与周围物体净空",
        requirement: "≥200 mm",
        source: SetSpec {
            nouns: ACTUATOR_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContainsWhenNoun {
                nouns: REMOTE_ACTUATOR_NOUNS,
                needle: "-YC",
            },
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::Surface3D,
        threshold_mm: 200.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-022",
        issue: 192,
        discipline: "布置",
        title: "双金属温度计（编号 LT）管座上方最小安装空间",
        requirement: "≥插入深度L1+67mm+表头(按100mm) mm",
        source: SetSpec {
            nouns: OLET_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::AttrContains {
                keys: YKSX_ATTR_KEYS,
                needle: "LT",
            },
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::DirectedClearance {
            dir_attrs: OLET_DIR_ATTR_KEYS,
            default_dir: [0.0, 0.0, 1.0],
        },
        threshold_mm: 167.0,
        op: CmpOp::GteSourceAttrOrSpanPlus { attr: "INSDEPTH" },
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-023",
        issue: 193,
        discipline: "布置",
        title: "压力式温度计（编号 LT）管座上方最小安装空间",
        requirement: "≥插入深度L1+67mm+表头或毛细管弯曲空间(按100mm) mm",
        source: SetSpec {
            nouns: OLET_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::AttrContains {
                keys: YKSX_ATTR_KEYS,
                needle: "LT",
            },
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::DirectedClearance {
            dir_attrs: OLET_DIR_ATTR_KEYS,
            default_dir: [0.0, 0.0, 1.0],
        },
        threshold_mm: 167.0,
        op: CmpOp::GteSourceAttrOrSpanPlus { attr: "INSDEPTH" },
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-024",
        issue: 194,
        discipline: "布置",
        title: "温度开关（编号 ST）管座上方最小安装空间",
        requirement: "≥插入深度L1+67mm+毛细管弯曲半径(按100mm) mm",
        source: SetSpec {
            nouns: OLET_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::AttrContains {
                keys: YKSX_ATTR_KEYS,
                needle: "ST",
            },
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::DirectedClearance {
            dir_attrs: OLET_DIR_ATTR_KEYS,
            default_dir: [0.0, 0.0, 1.0],
        },
        threshold_mm: 167.0,
        op: CmpOp::GteSourceAttrOrSpanPlus { attr: "INSDEPTH" },
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-025",
        issue: 195,
        discipline: "布置",
        title: "试验仪表（编号 YT）管座上方最小安装空间",
        requirement: "≥67mm+表头(按100mm)+插入深度L1+延长段(按110mm) mm",
        source: SetSpec {
            nouns: OLET_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::AttrContains {
                keys: YKSX_ATTR_KEYS,
                needle: "YT",
            },
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::DirectedClearance {
            dir_attrs: OLET_DIR_ATTR_KEYS,
            default_dir: [0.0, 0.0, 1.0],
        },
        threshold_mm: 277.0,
        op: CmpOp::GteSourceAttrOrSpanPlus { attr: "INSDEPTH" },
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-001",
        issue: 232,
        discipline: "电气",
        title: "桥架与保温层管道之间的平行净距（夹角≤5°）",
        requirement: "≥500 mm",
        source: SetSpec::basic(CABLE_TRAY_NOUNS, false),
        target: TargetSpec::Set(SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::InsulatedOnly,
            expand_by_insulation: true,
            name_predicate: NamePredicate::Any,
            min_attr_f64: Some(("TEMP", 60.0)),
        }),
        measure: MeasureMode::ParallelSurface3D { max_angle_deg: 5.0 },
        threshold_mm: 500.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-002",
        issue: 233,
        discipline: "电气",
        title: "桥架与保温层管道之间的交叉净距（夹角>5°）",
        requirement: "≥300 mm",
        source: SetSpec::basic(CABLE_TRAY_NOUNS, false),
        target: TargetSpec::Set(SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::InsulatedOnly,
            expand_by_insulation: true,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        }),
        measure: MeasureMode::CrossingVertical {
            min_angle_deg: 5.0,
            search_mm: 500.0,
        },
        threshold_mm: 300.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-005",
        issue: 236,
        discipline: "电气",
        title: "电缆桥架交叉放置时顶到底最小距离",
        requirement: "≥100 mm",
        source: SetSpec::basic(CABLE_TRAY_NOUNS, false),
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::CrossingVertical {
            min_angle_deg: 5.0,
            search_mm: 500.0,
        },
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "elec-006",
        issue: 237,
        discipline: "电气",
        title: "电缆桥架平行放置时侧边最小距离",
        requirement: "≥100 mm",
        source: SetSpec::basic(CABLE_TRAY_NOUNS, false),
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::ParallelHorizontalSide { max_angle_deg: 5.0 },
        threshold_mm: 100.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "elec-017",
        issue: 246,
        discipline: "电气",
        title: "中压柜底标高与地板顶面净空",
        requirement: "=10 mm（大于和小于均报错）",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameEndsWithAny(CABINET_SUFFIXES),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        measure: MeasureMode::VerticalBelow { search_mm: 500.0 },
        threshold_mm: 10.0,
        op: CmpOp::Eq { tol_mm: 1.0 },
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-018",
        issue: 247,
        discipline: "电气",
        title: "固定式开关柜靠墙布置时柜后与墙净距",
        requirement: "＞200 mm（距墙<400mm 判为靠墙布置）",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameEndsWithAny(CABINET_SUFFIXES),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        measure: MeasureMode::CabinetWallFace {
            face: CabinetFace::Back,
            dir_attrs: CABINET_DIR_ATTR_KEYS,
            max_wall_mounted_mm: 400.0,
        },
        threshold_mm: 200.0,
        op: CmpOp::Gt,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-019",
        issue: 248,
        discipline: "电气",
        title: "固定式开关柜靠墙布置时侧面与墙净距",
        requirement: "＞200 mm（距墙<400mm 判为靠墙布置）",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameEndsWithAny(CABINET_SUFFIXES),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        measure: MeasureMode::CabinetWallFace {
            face: CabinetFace::Side,
            dir_attrs: CABINET_DIR_ATTR_KEYS,
            max_wall_mounted_mm: 400.0,
        },
        threshold_mm: 200.0,
        op: CmpOp::Gt,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-b35",
        issue: 263,
        discipline: "电气",
        title: "两机柜间距判定（>200mm 视为独立柜须 ≥800mm）",
        requirement: "≤200 mm 或 ≥800 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameEndsWithAny(CABINET_SUFFIXES),
            min_attr_f64: None,
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3D,
        threshold_mm: 800.0,
        op: CmpOp::OutsideForbiddenRange {
            min_exclusive_mm: 200.0,
            max_exclusive_mm: 800.0,
        },
        exclude_same_bran: false,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "elec-024",
        issue: 267,
        discipline: "电气",
        title: "蓄电池组周围无其他工艺设备的范围",
        requirement: "≥750 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameContains("BT"),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::ExcludeSpecValues(ELEC_SPEC_VALUES),
            min_attr_f64: None,
        }),
        measure: MeasureMode::Surface3D,
        threshold_mm: 750.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-001",
        issue: 202,
        discipline: "仪控",
        title: "仪表安装位置与高能管道最小间距",
        requirement: "≥3000 mm（DN>25 且 press>2MPa 或 TEMP>100℃）",
        source: SetSpec {
            nouns: INST_AND_EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::InstrumentDevice,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::HighEnergyPipe,
            min_attr_f64: None,
        }),
        measure: MeasureMode::Surface3D,
        threshold_mm: 3000.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-002",
        issue: 203,
        discipline: "仪控",
        title: "不同安全级仪表（1E 与 NC）安装距离",
        requirement: "≥1000 mm",
        source: SetSpec {
            nouns: INST_AND_EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::AttrContains {
                keys: FUNCTION_ATTR_KEYS,
                needle: "1E",
            },
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec {
            nouns: INST_AND_EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::AttrContains {
                keys: FUNCTION_ATTR_KEYS,
                needle: "NC",
            },
            min_attr_f64: None,
        }),
        measure: MeasureMode::Surface3D,
        threshold_mm: 1000.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-004",
        issue: 204,
        discipline: "仪控",
        title: "不同安全级、安全列、保护组的仪表管最小间距",
        requirement: "≥500 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::InstrumentTubing,
            min_attr_f64: None,
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3DWithPairFilter(PairExclusion::RequireDifferentSafetyGroup),
        threshold_mm: 500.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "inst-005",
        issue: 205,
        discipline: "仪控",
        title: "仪表管道与高能管道最小间距",
        requirement: "≥500 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::InstrumentTubing,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::HighEnergyPipe,
            min_attr_f64: None,
        }),
        measure: MeasureMode::Surface3D,
        threshold_mm: 500.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-007",
        issue: 207,
        discipline: "仪控",
        title: "两个分别固定的仪表管之间的最小间距",
        requirement: "≥30 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::InstrumentTubing,
            min_attr_f64: None,
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3DWithPairFilter(PairExclusion::ExcludeSharedSupport),
        threshold_mm: 30.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "inst-008",
        issue: 208,
        discipline: "仪控",
        title: "保温仪表管道沿墙敷设且不穿墙的最小间距",
        requirement: "≥130 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::InsulatedOnly,
            expand_by_insulation: true,
            name_predicate: NamePredicate::InstrumentTubing,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_AND_PANE_NOUNS, false)),
        measure: MeasureMode::AlongWallNonPenetrating,
        threshold_mm: 130.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-009",
        issue: 209,
        discipline: "仪控",
        title: "仪表管道与有保温层设备的最小距离",
        requirement: "≥600 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::InstrumentTubing,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::InsulatedOnly,
            expand_by_insulation: true,
            name_predicate: NamePredicate::Any,
            min_attr_f64: None,
        }),
        measure: MeasureMode::Surface3D,
        threshold_mm: 600.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-010",
        issue: 210,
        discipline: "仪控",
        title: "仪表管道与有保温层工艺管道的最小距离",
        requirement: "≥300 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::InstrumentTubing,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::InsulatedOnly,
            expand_by_insulation: true,
            name_predicate: NamePredicate::NonInstrumentTubing,
            min_attr_f64: None,
        }),
        measure: MeasureMode::Surface3D,
        threshold_mm: 300.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-012",
        issue: 212,
        discipline: "仪控",
        title: "相邻需保温仪表管线间最小距离（成对除外，除共用支架）",
        requirement: "≥120 mm（保温厚度按 40 mm）",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::InsulatedOnly,
            expand_by_insulation: true,
            name_predicate: NamePredicate::InstrumentTubing,
            min_attr_f64: None,
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3DWithPairFilter(
            PairExclusion::ExcludeSamePipeAndSharedSupport,
        ),
        threshold_mm: 120.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "inst-021",
        issue: 221,
        discipline: "仪控",
        title: "保温仪表管线周围的预留空间最小距离",
        requirement: "≥60 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::InsulatedOnly,
            expand_by_insulation: true,
            name_predicate: NamePredicate::InstrumentTubing,
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::Surface3D,
        threshold_mm: 60.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "hvac-011",
        issue: 297,
        discipline: "通风",
        title: "空调机组操作面与其他物项净距",
        requirement: "≥2000 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameOrSpecContainsAny(AHU_KEYWORDS),
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::DirectedClearance {
            dir_attrs: CABINET_DIR_ATTR_KEYS,
            default_dir: [0.0, -1.0, 0.0],
        },
        threshold_mm: 2000.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-012",
        issue: 186,
        discipline: "布置",
        title: "测量液体取压口与地面的最小距离",
        requirement: "≥1000 mm",
        source: SetSpec {
            nouns: VALVE_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::LiquidRootValve,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        measure: MeasureMode::VerticalBelow { search_mm: 2000.0 },
        threshold_mm: 1000.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-006",
        issue: 206,
        discipline: "仪控",
        title: "仪表管道与无关设备的最小间距",
        requirement: "≥50 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::InstrumentTubing,
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::Surface3DWithPairFilter(PairExclusion::ExcludeInstrumentOwnRelated),
        threshold_mm: 50.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "inst-011",
        issue: 211,
        discipline: "仪控",
        title: "成对出现的仪表管道（差压引压管）最大间距",
        requirement: "≤60 mm",
        source: SetSpec {
            nouns: PIPE_NOUNS,
            include_tube_union: true,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::InstrumentTubing,
            min_attr_f64: None,
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3DWithPairFilter(
            PairExclusion::RequirePairedItubSamePipeWithHref,
        ),
        threshold_mm: 60.0,
        op: CmpOp::Lte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "elec-009",
        issue: 240,
        discipline: "电气",
        title: "位于电气和仪控机柜正/斜上方的桥架与机柜垂直高差",
        requirement: "≥300 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::ElecOrInstCabinetZone,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(CABLE_TRAY_NOUNS, false)),
        measure: MeasureMode::VerticalAboveExpandedXY {
            expand_xy_mm: 500.0,
            search_mm: 1000.0,
        },
        threshold_mm: 300.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-020",
        issue: 249,
        discipline: "电气",
        title: "开关柜（TB）侧面非靠墙布置时的通道要求",
        requirement: "距墙＞400 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameEndsWithAny(TB_CABINET_SUFFIXES),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        measure: MeasureMode::CabinetWallFace {
            face: CabinetFace::Side,
            dir_attrs: CABINET_DIR_ATTR_KEYS,
            max_wall_mounted_mm: 401.0,
        },
        threshold_mm: 400.0,
        op: CmpOp::Gt,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-021",
        issue: 264,
        discipline: "电气",
        title: "挂墙式配电箱箱前操作通道宽度",
        requirement: "≥配电箱门宽度 + 600 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::WallMountedCaseBox,
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOther,
        measure: MeasureMode::DirectedClearance {
            dir_attrs: CABINET_DIR_ATTR_KEYS,
            default_dir: [0.0, -1.0, 0.0],
        },
        threshold_mm: 600.0,
        op: CmpOp::GteSourceAttrOrSpanPlus { attr: "DOORWIDTH" },
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-040",
        issue: 280,
        discipline: "电气",
        title: "电气贯穿件两侧操作空间",
        requirement: "≥800 mm（水平径向两侧）",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameOrSpecContains("ZZZL"),
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOtherExcept(WALL_NOUNS),
        measure: MeasureMode::CabinetWallFace {
            face: CabinetFace::Side,
            dir_attrs: CABINET_DIR_ATTR_KEYS,
            max_wall_mounted_mm: 801.0,
        },
        threshold_mm: 800.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-061",
        issue: 285,
        discipline: "电气",
        title: "电气盘柜下进线电缆敷设空间",
        requirement: "楼板 EE 孔洞外扩 100 mm 正下方 ≥1000 mm 内无非电气物项",
        source: SetSpec {
            nouns: OPENING_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameOrSpecContains("EE"),
            min_attr_f64: None,
        },
        target: TargetSpec::AnyOtherExcept(FLOOR_NOUNS),
        measure: MeasureMode::BelowExpandedXYNonElec {
            expand_xy_mm: 100.0,
            search_mm: 1000.0,
        },
        threshold_mm: 1000.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "layout-013",
        issue: 187,
        discipline: "布置",
        title: "测量气体取压口与上层楼板底的最小距离",
        requirement: "≥2000 mm",
        source: SetSpec {
            nouns: VALVE_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::GasRootValve,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(FLOOR_NOUNS, false)),
        measure: MeasureMode::VerticalAbove { search_mm: 5000.0 },
        threshold_mm: 2000.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-003",
        issue: 234,
        discipline: "电气",
        title: "中压、低压电缆桥架底到底最小距离（高差）",
        requirement: "≥250 mm",
        source: SetSpec {
            nouns: CABLE_TRAY_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::TrayVoltageClassMvLv,
            min_attr_f64: None,
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::VerticalBottomToBottom { search_mm: 1000.0 },
        threshold_mm: 250.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "elec-004",
        issue: 235,
        discipline: "电气",
        title: "控制、测量电缆桥架底到底最小距离（高差）",
        requirement: "≥200 mm",
        source: SetSpec {
            nouns: CABLE_TRAY_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::TrayVoltageClassCm,
            min_attr_f64: None,
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::VerticalBottomToBottom { search_mm: 1000.0 },
        threshold_mm: 200.0,
        op: CmpOp::Gte,
        exclude_same_bran: true,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "elec-011",
        issue: 241,
        discipline: "电气",
        title: "电缆桥架底部距人员通行通道上方距离",
        requirement: "≥200 mm",
        source: SetSpec::basic(CABLE_TRAY_NOUNS, false),
        target: TargetSpec::Set(SetSpec {
            nouns: BOX_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::UnderPathSite,
            min_attr_f64: None,
        }),
        measure: MeasureMode::VerticalBelow { search_mm: 1000.0 },
        threshold_mm: 200.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-014",
        issue: 244,
        discipline: "电气",
        title: "中/低压配电变压器外壳与后壁侧壁净距",
        requirement: "≥800 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameEndsWithAny(TRANSFORMER_SUFFIXES),
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 800.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
    RuleSpec {
        id: "elec-016",
        issue: 245,
        discipline: "电气",
        title: "同房间多台变压器侧面金属外壳最小净距",
        requirement: "≥800 mm",
        source: SetSpec {
            nouns: EQUI_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::NameEndsWithAny(TRANSFORMER_SUFFIXES),
            min_attr_f64: None,
        },
        target: TargetSpec::SameAsSource,
        measure: MeasureMode::Surface3D,
        threshold_mm: 800.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: true,
    },
    RuleSpec {
        id: "elec-025",
        issue: 268,
        discipline: "电气",
        title: "电气设备预埋件距墙边缘和孔洞边缘距离",
        requirement: "≥150 mm",
        source: SetSpec {
            nouns: EMBEDDED_PLATE_NOUNS,
            include_tube_union: false,
            insulation_filter: InsulationFilter::Any,
            expand_by_insulation: false,
            name_predicate: NamePredicate::EmbeddedPlate,
            min_attr_f64: None,
        },
        target: TargetSpec::Set(SetSpec::basic(WALL_AND_OPENING_NOUNS, false)),
        measure: MeasureMode::Surface3D,
        threshold_mm: 150.0,
        op: CmpOp::Gte,
        exclude_same_bran: false,
        dedup_pairs: false,
    },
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

pub fn rule_relation_of(id: &str) -> Option<RuleRelationJson> {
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
pub fn rule_supports_threshold_override(rule: &RuleSpec) -> bool {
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
    pub fn max_axis_mm(self) -> f32 {
        self.xy_mm.max(self.z_pos_mm).max(self.z_neg_mm)
    }

    pub fn merge_max(self, other: Self) -> Self {
        Self {
            xy_mm: self.xy_mm.max(other.xy_mm),
            z_pos_mm: self.z_pos_mm.max(other.z_pos_mm),
            z_neg_mm: self.z_neg_mm.max(other.z_neg_mm),
        }
    }

    pub fn add_isotropic(self, slack_mm: f32) -> Self {
        let s = slack_mm.max(0.0);
        Self {
            xy_mm: self.xy_mm + s,
            z_pos_mm: self.z_pos_mm + s,
            z_neg_mm: self.z_neg_mm + s,
        }
    }
}

/// 规则是否支持纯空间脏锥增量收窄：
/// 仅固定上限探针的单调下界（`Gt` / `Gte`）可按脏锥裁剪源集；
/// 动态依赖源尺寸（`GteSourceAttrOrSpanPlus`）或非单调规则（`Lte` / `Range` / `OneOf` / `Eq` / `OutsideForbiddenRange`）
/// 在增量重算时仍跑完整 scope 并按规则 ID 整规则替换，确保与全量 100% 指纹等价。
pub fn rule_supports_dirty_cone_filter(rule: &RuleSpec) -> bool {
    matches!(rule.op, CmpOp::Gt | CmpOp::Gte)
}

/// 规则源集或目标集是否按隔热层厚度外扩包围盒。
pub fn rule_uses_insulation_expansion(rule: &RuleSpec) -> bool {
    let target_expands = matches!(
        rule.target,
        TargetSpec::Set(spec) if spec.expand_by_insulation
    ) || (matches!(rule.target, TargetSpec::SameAsSource)
        && rule.source.expand_by_insulation);
    rule.source.expand_by_insulation || target_expands
}

/// 单条单调空间规则在给定有效阈值下，脏锥外扩所需的各向异性半径（不含动态隔热层外扩）。
/// 竖向规则对称外扩 `z_pos`/`z_neg`（同时覆盖 seed 作源与 seed 作目标两个方向），水平仅留 `1mm` 贴合余量。
pub fn rule_cone_radii_mm(rule: &RuleSpec, effective_threshold: f64) -> ConeExpansionRadii {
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
            ConeExpansionRadii {
                xy_mm: 1.0,
                z_pos_mm: reach,
                z_neg_mm: reach,
            }
        }
        MeasureMode::WallOrUpperSlab { search_mm } => {
            let z_reach = base.max(search_mm);
            ConeExpansionRadii {
                xy_mm: base,
                z_pos_mm: z_reach,
                z_neg_mm: z_reach,
            }
        }
        MeasureMode::VerticalAboveExpandedXY {
            expand_xy_mm,
            search_mm,
        }
        | MeasureMode::BelowExpandedXYNonElec {
            expand_xy_mm,
            search_mm,
        } => {
            let z_reach = base.max(search_mm);
            ConeExpansionRadii {
                xy_mm: expand_xy_mm.max(1.0),
                z_pos_mm: z_reach,
                z_neg_mm: z_reach,
            }
        }
    }
}

pub(crate) fn expand_anisotropic(aabb: &Aabb, radii: ConeExpansionRadii) -> Aabb {
    Aabb::new(
        Point::new(
            aabb.mins.x - radii.xy_mm,
            aabb.mins.y - radii.xy_mm,
            aabb.mins.z - radii.z_neg_mm,
        ),
        Point::new(
            aabb.maxs.x + radii.xy_mm,
            aabb.maxs.y + radii.xy_mm,
            aabb.maxs.z + radii.z_pos_mm,
        ),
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
pub fn select_rules(ids: Option<&[String]>) -> (Vec<&'static RuleSpec>, Vec<String>) {
    let Some(ids) = ids.filter(|ids| !ids.is_empty()) else {
        return (RULES.iter().collect(), Vec::new());
    };
    let mut rules = Vec::new();
    let mut unknown = Vec::new();
    for id in ids {
        match RULES.iter().find(|r| r.id == id) {
            Some(rule) => rules.push(rule),
            None => unknown.push(id.clone()),
        }
    }
    (rules, unknown)
}

// ---------------------------------------------------------------------------
// 响应 JSON
// ---------------------------------------------------------------------------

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
///
/// 对可复核规则恒满足 `aabb_findings == cleared + dedup_merged + kept`（`kept == violation_total`）。
#[derive(Debug, Default, Serialize)]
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

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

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

/// 空间规则与 `bran/run-all` 共用的 `SITE` / `ZONE` 范围解析结果（#415、#420）。
#[derive(Debug, Clone, Default)]
pub struct SiteZoneScope {
    pub sites: HashSet<RefU64>,
    pub zones: HashSet<RefU64>,
    pub applied: Vec<String>,
    pub warnings: Vec<String>,
}

/// 解析 query 里的 `scope=refno1,refno2`（支持 `a_b` 与 `a/b`）；空串返回 `Ok(None)`，非法格式返回 `Err`。
pub fn parse_scope_refnos(raw: Option<&str>) -> Result<Option<Vec<RefU64>>, String> {
    use std::str::FromStr;
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for token in raw
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let normalized = token.replace('_', "/");
        let parsed = RefU64::from_str(&normalized)
            .or_else(|_| RefU64::from_str(token))
            .ok()
            .filter(RefU64::is_valid)
            .ok_or_else(|| format!("scope 含非法 refno（应为 a_b 或 a/b）: {token}"))?;
        if !out.contains(&parsed) {
            out.push(parsed);
        }
    }
    Ok((!out.is_empty()).then_some(out))
}

/// 校验并归类 `SITE` / `ZONE` 范围 refno；非 `SITE`/`ZONE` 的条目记入 `warnings` 并跳过。
pub fn resolve_site_zone_scope(
    requested: &[RefU64],
    attrs: &dyn ElementAttributes,
) -> SiteZoneScope {
    let mut out = SiteZoneScope::default();
    for &refno in requested {
        let noun = attrs
            .noun_of(refno)
            .map(|n| n.trim().to_ascii_uppercase())
            .or_else(|| {
                if attrs
                    .ancestor_of_noun(refno, "SITE")
                    .is_some_and(|(r, _)| r == refno)
                {
                    Some("SITE".to_string())
                } else if attrs
                    .ancestor_of_noun(refno, "ZONE")
                    .is_some_and(|(r, _)| r == refno)
                {
                    Some("ZONE".to_string())
                } else {
                    None
                }
            });
        match noun.as_deref() {
            Some("SITE") => {
                if out.sites.insert(refno) {
                    out.applied.push(refno.to_pdms_str());
                }
            }
            Some("ZONE") => {
                if out.zones.insert(refno) {
                    out.applied.push(refno.to_pdms_str());
                }
            }
            Some(other) => {
                out.warnings.push(format!(
                    "范围节点 {} 类型为 {other}（仅支持 SITE / ZONE），已忽略",
                    refno.to_pdms_str()
                ));
            }
            None => {
                out.warnings.push(format!(
                    "范围节点 {} 不存在或读不出类型（仅支持 SITE / ZONE），已忽略",
                    refno.to_pdms_str()
                ));
            }
        }
    }
    out
}

/// 判断物项（或 BRAN）是否落在已解析的 `SITE` / `ZONE` 范围内。
pub fn in_site_zone_scope(
    refno: RefU64,
    scope: &SiteZoneScope,
    attrs: &dyn ElementAttributes,
) -> bool {
    if scope.sites.is_empty() && scope.zones.is_empty() {
        return false;
    }
    if scope.sites.contains(&refno) || scope.zones.contains(&refno) {
        return true;
    }
    if !scope.zones.is_empty()
        && attrs
            .ancestor_of_noun(refno, "ZONE")
            .is_some_and(|(z, _)| scope.zones.contains(&z))
    {
        return true;
    }
    if !scope.sites.is_empty()
        && attrs
            .ancestor_of_noun(refno, "SITE")
            .is_some_and(|(s, _)| scope.sites.contains(&s))
    {
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// 执行器
// ---------------------------------------------------------------------------

/// 一条待测物项：树上的条目或隐式管身并集盒。
#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub(crate) refno: RefU64,
    pub(crate) noun: String,
    pub(crate) aabb: Aabb,
    /// 隐式管身并集盒自带 BRAN refno；树条目为 None（走 attrs 解）。
    pub(crate) bran_hint: Option<RefU64>,
}

pub(crate) fn expand(aabb: &Aabb, d: f32) -> Aabb {
    Aabb::new(aabb.mins - Vector::repeat(d), aabb.maxs + Vector::repeat(d))
}

pub(crate) fn collect_tree_entries(tree: &AccelerationTree, nouns: Option<&HashSet<String>>) -> Vec<Item> {
    let probe = Aabb::new(
        Point::new(-WORLD_EXTENT, -WORLD_EXTENT, -WORLD_EXTENT),
        Point::new(WORLD_EXTENT, WORLD_EXTENT, WORLD_EXTENT),
    );
    tree.locate_intersecting_bounds(&probe)
        .filter(|e| nouns.is_none_or(|set| set.contains(e.noun.as_str())))
        .map(|e| Item {
            refno: e.refno,
            noun: e.noun.clone(),
            aabb: e.aabb,
            bran_hint: None,
        })
        .collect()
}

/// 返回本批规则需要捞取的 noun 白名单；任一规则含 `TargetSpec::AnyOther`、或要按设备合并名下基本体时
/// 返回 `None`（全量捞取）。
fn all_nouns(rules: &[&'static RuleSpec]) -> Option<HashSet<String>> {
    if rules.iter().any(|rule| rule_needs_equipment(rule)) {
        return None;
    }
    let mut set = HashSet::new();
    for rule in rules {
        set.extend(rule.source.nouns.iter().map(|s| s.to_string()));
        match rule.target {
            TargetSpec::Set(target) => {
                set.extend(target.nouns.iter().map(|s| s.to_string()));
            }
            TargetSpec::AnyOther | TargetSpec::AnyOtherExcept(_) => return None,
            TargetSpec::SameAsSource => {}
        }
    }
    Some(set)
}

fn is_equipment_set(spec: &SetSpec) -> bool {
    spec.nouns.iter().any(|noun| EQUI_NOUNS.contains(noun))
}

/// 规则的源集或目标集含设备（EQUI / EQUIP）。设备在空间树上没有自己的条目，几何挂在名下的基本体
/// （BOX / CYLI / NOZZ…）上，要按设备合并（[`equipment_unions`]）。
fn rule_needs_equipment(rule: &RuleSpec) -> bool {
    is_equipment_set(&rule.source)
        || matches!(rule.target, TargetSpec::Set(spec) if is_equipment_set(&spec))
}

fn aabb_union(a: &Aabb, b: &Aabb) -> Aabb {
    Aabb::new(
        Point::new(a.mins.x.min(b.mins.x), a.mins.y.min(b.mins.y), a.mins.z.min(b.mins.z)),
        Point::new(a.maxs.x.max(b.maxs.x), a.maxs.y.max(b.maxs.y), a.maxs.z.max(b.maxs.z)),
    )
}

/// 按所属设备合并树条目的盒：键是最近的 EQUI 祖先，值是名下全部条目盒的并集。管道、风管、桥架与
/// 结构类条目不会挂在设备下面，跳过以省掉祖先查找。
pub(crate) fn equipment_unions(entries: &[Item], attrs: &dyn ElementAttributes) -> HashMap<RefU64, Aabb> {
    equipment_unions_from(
        entries.iter().map(|e| (e.refno, e.noun.as_str(), e.aabb)),
        attrs,
    )
}

fn is_non_equipment_child_noun(noun: &str) -> bool {
    EQUI_NOUNS.contains(&noun)
        || noun == precise::TUBE_UNION_NOUN
        || PIPE_NOUNS.contains(&noun)
        || DUCT_NOUNS.contains(&noun)
        || CABLE_TRAY_NOUNS.contains(&noun)
        || STRUCTURE_NOUNS.contains(&noun)
}

/// 判断空间条目 `cand` 是否与合并后的设备 `item`（或反向）属于同一台 `EQUI`。
/// 设备在 `TargetSpec::AnyOther` / 全库树里会遇到自己名下的 `BOX`/`CYLI`/`NOZZ` 等基本体，
/// 合并盒包裹它们导致距离恒为 `0.0 mm`，必须在最近目标筛选前排除。
fn is_same_equipment_member(
    item: &Item,
    cand: &RStarBoundingBox,
    attrs: &dyn ElementAttributes,
) -> bool {
    if EQUI_NOUNS.contains(&item.noun.as_str()) && !is_non_equipment_child_noun(&cand.noun) {
        return attrs
            .ancestor_of_noun(cand.refno, "EQUI")
            .is_some_and(|(eq, _)| eq == item.refno);
    }
    if EQUI_NOUNS.contains(&cand.noun.as_str()) && !is_non_equipment_child_noun(&item.noun) {
        return attrs
            .ancestor_of_noun(item.refno, "EQUI")
            .is_some_and(|(eq, _)| eq == cand.refno);
    }
    false
}

/// [`equipment_unions`] 的通用形：房间规则的条目类型不同，也走这一份。
fn equipment_unions_from<'a>(
    entries: impl Iterator<Item = (RefU64, &'a str, Aabb)>,
    attrs: &dyn ElementAttributes,
) -> HashMap<RefU64, Aabb> {
    let mut unions: HashMap<RefU64, Aabb> = HashMap::new();
    for (refno, noun, aabb) in entries {
        if is_non_equipment_child_noun(noun) {
            continue;
        }
        let Some((equipment, _)) = attrs.ancestor_of_noun(refno, "EQUI") else {
            continue;
        };
        unions
            .entry(equipment)
            .and_modify(|merged| *merged = aabb_union(merged, &aabb))
            .or_insert(aabb);
    }
    unions
}

fn bran_of(item: &Item, attrs: &dyn ElementAttributes) -> Option<RefU64> {
    item.bran_hint.or_else(|| attrs.branch_root_of(item.refno))
}

/// 目标侧树条目的所属 BRAN：隐式管身并集盒的 `refno` 本身就是 BRAN refno，避免与同 BRAN 成员误判跨管违规。
fn target_bran_of(cand: &RStarBoundingBox, attrs: &dyn ElementAttributes) -> Option<RefU64> {
    if cand.noun == "TUBI" {
        Some(cand.refno)
    } else {
        attrs.branch_root_of(cand.refno)
    }
}

fn passes(op: CmpOp, measured: f32, threshold: f64) -> bool {
    let m = measured as f64;
    match op {
        CmpOp::Gt => m > threshold,
        CmpOp::Gte | CmpOp::GteSourceAttrOrSpanPlus { .. } => m >= threshold,
        CmpOp::Lte => m <= threshold,
        CmpOp::Eq { tol_mm } => (m - threshold).abs() <= tol_mm,
        CmpOp::Range { min_mm, max_mm } => m >= min_mm && m <= max_mm,
        CmpOp::OneOf { values_mm, tol_mm } => values_mm.iter().any(|&v| (m - v).abs() <= tol_mm),
        CmpOp::OutsideForbiddenRange {
            min_exclusive_mm,
            max_exclusive_mm,
        } => m <= min_exclusive_mm || m >= max_exclusive_mm,
    }
}

fn margin_for(op: CmpOp, measured: f32, threshold: f64) -> f32 {
    match op {
        CmpOp::Range { min_mm, max_mm } => {
            if (measured as f64) < min_mm {
                measured - min_mm as f32
            } else if (measured as f64) > max_mm {
                measured - max_mm as f32
            } else {
                0.0
            }
        }
        CmpOp::OneOf { values_mm, .. } => {
            let nearest = values_mm
                .iter()
                .copied()
                .min_by(|a, b| {
                    ((measured as f64) - *a)
                        .abs()
                        .total_cmp(&((measured as f64) - *b).abs())
                })
                .unwrap_or(threshold);
            measured - nearest as f32
        }
        CmpOp::OutsideForbiddenRange {
            max_exclusive_mm, ..
        } => measured - max_exclusive_mm as f32,
        _ => measured - threshold as f32,
    }
}

fn xy_overlaps(a: &Aabb, b: &Aabb) -> bool {
    a.mins.x <= b.maxs.x && a.maxs.x >= b.mins.x && a.mins.y <= b.maxs.y && a.maxs.y >= b.mins.y
}

fn xy_min_distance(a: &Aabb, b: &Aabb) -> f32 {
    let dx = (a.mins.x - b.maxs.x).max(b.mins.x - a.maxs.x).max(0.0);
    let dy = (a.mins.y - b.maxs.y).max(b.mins.y - a.maxs.y).max(0.0);
    dx.hypot(dy)
}

/// 成员水平主轴单位向量（XY 平面）：优先读 `AXIS`/`DIR`/`ORI` 属性，缺省取包围盒水平较长边。
fn horizontal_axis_xy(aabb: &Aabb, refno: RefU64, attrs: &dyn ElementAttributes) -> [f32; 2] {
    for key in ["AXIS", "DIR", "ORI"] {
        if let Some(raw) = attrs.attr_string_of(refno, key)
            && let Some(v) = if key.eq_ignore_ascii_case("ORI") {
                parse_cardinal_or_pdms_z_dir(&raw)
            } else {
                parse_dir_vec3(&raw)
            }
        {
            let h = v[0].hypot(v[1]);
            if h > 1.0e-4 {
                return [v[0] / h, v[1] / h];
            }
        }
    }
    let ext = aabb.extents();
    if ext.x >= ext.y {
        [1.0, 0.0]
    } else {
        [0.0, 1.0]
    }
}

/// 两水平无向轴线之间的锐夹角（度，落在 `[0, 90]`）。
fn xy_angle_deg(a: [f32; 2], b: [f32; 2]) -> f32 {
    let dot = (a[0] * b[0] + a[1] * b[1]).abs().clamp(0.0, 1.0);
    dot.acos().to_degrees()
}

/// 两个 AABB 在给定水平单位轴 `axis` 上的投影区间是否重叠（区分并排平行与首尾串联）。
fn proj_overlaps_along_xy(a: &Aabb, b: &Aabb, axis: [f32; 2]) -> bool {
    let proj = |box_: &Aabb| -> (f32, f32) {
        let min_x = if axis[0] >= 0.0 {
            box_.mins.x
        } else {
            box_.maxs.x
        };
        let max_x = if axis[0] >= 0.0 {
            box_.maxs.x
        } else {
            box_.mins.x
        };
        let min_y = if axis[1] >= 0.0 {
            box_.mins.y
        } else {
            box_.maxs.y
        };
        let max_y = if axis[1] >= 0.0 {
            box_.maxs.y
        } else {
            box_.mins.y
        };
        (
            min_x * axis[0] + min_y * axis[1],
            max_x * axis[0] + max_y * axis[1],
        )
    };
    let (a0, a1) = proj(a);
    let (b0, b1) = proj(b);
    a0 <= b1 && a1 >= b0
}

/// 机柜正面朝向（水平单位向量）：优先读 `dir_attrs`（如 `FRONT_DIR`/`DIR`/`ORI`），
/// 缺省取机柜进深方向（较短水平边），保证宽 > 深的标准开关柜正面/背面与侧面天然正交。
fn resolve_cabinet_front_xy(
    aabb: &Aabb,
    refno: RefU64,
    dir_attrs: &[&str],
    attrs: &dyn ElementAttributes,
) -> [f32; 2] {
    for &key in dir_attrs {
        if let Some(raw) = attrs.attr_string_of(refno, key)
            && let Some(v) = if key.eq_ignore_ascii_case("ORI") {
                parse_cardinal_or_pdms_z_dir(&raw)
            } else {
                parse_dir_vec3(&raw)
            }
        {
            let h = v[0].hypot(v[1]);
            if h > 1.0e-4 {
                return [v[0] / h, v[1] / h];
            }
        }
    }
    let ext = aabb.extents();
    if ext.x >= ext.y {
        [0.0, -1.0]
    } else {
        [-1.0, 0.0]
    }
}

/// 解析 3D 坐标/向量字符串（支持 `x,y,z`、`x y z`、`[x, y, z]`、`(x, y, z)`）。
fn parse_point_vec3(raw: &str) -> Option<[f32; 3]> {
    let trimmed = raw
        .trim()
        .trim_start_matches(['[', '('])
        .trim_end_matches([']', ')'])
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() != 3 {
        return None;
    }
    let x: f32 = parts[0].parse().ok()?;
    let y: f32 = parts[1].parse().ok()?;
    let z: f32 = parts[2].parse().ok()?;
    (x.is_finite() && y.is_finite() && z.is_finite()).then_some([x, y, z])
}

fn normalize_dir3(v: [f32; 3]) -> Option<[f32; 3]> {
    let len = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if !len.is_finite() || len <= 1.0e-6 {
        return None;
    }
    Some([v[0] / len, v[1] / len, v[2] / len])
}

/// 检查大写文本中是否含非字母数字边界的编码（如 `H2` 命中 `ZD_FLUID=H2`/`H2-HYDROGEN`，而不误命中 `H2O`）。
pub(crate) fn has_token_code(text_upper: &str, code_upper: &str) -> bool {
    let bytes = text_upper.as_bytes();
    let code_bytes = code_upper.as_bytes();
    if code_bytes.is_empty() || bytes.len() < code_bytes.len() {
        return false;
    }
    for start in 0..=bytes.len() - code_bytes.len() {
        if &bytes[start..start + code_bytes.len()] != code_bytes {
            continue;
        }
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let end = start + code_bytes.len();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
    }
    false
}

/// 检查大写文本中是否含非英文字母边界的编码（如 `KD` 命中 `-KD-` / `KD01` 而不误命中 `NOKD`）。
fn has_delimited_code(text_upper: &str, code_upper: &str) -> bool {
    let bytes = text_upper.as_bytes();
    let code_bytes = code_upper.as_bytes();
    if code_bytes.is_empty() || bytes.len() < code_bytes.len() {
        return false;
    }
    for start in 0..=bytes.len() - code_bytes.len() {
        if &bytes[start..start + code_bytes.len()] != code_bytes {
            continue;
        }
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphabetic();
        let end = start + code_bytes.len();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphabetic();
        if left_ok && right_ok {
            return true;
        }
    }
    false
}

/// 从 `KEY=VALUE;KEY2=VALUE2` 格式字符串中提取指定键的值（大小写不敏感）。
pub(crate) fn extract_kv_tag<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    for seg in raw.split([';', ',', '\n', '\r']) {
        for tok in seg.split_whitespace() {
            if let Some((k, v)) = tok.split_once('=')
                && k.trim().eq_ignore_ascii_case(key)
            {
                let cleaned = v.trim().trim_matches(&['\'', '"'][..]);
                if !cleaned.is_empty() {
                    return Some(cleaned);
                }
            }
        }
    }
    None
}

fn parse_cardinal_word(token: &str) -> Option<[f32; 3]> {
    match token.trim().to_ascii_uppercase().as_str() {
        "U" | "UP" | "+Z" | "Z" => Some([0.0, 0.0, 1.0]),
        "D" | "DOWN" | "-Z" => Some([0.0, 0.0, -1.0]),
        "E" | "EAST" | "+X" | "X" => Some([1.0, 0.0, 0.0]),
        "W" | "WEST" | "-X" => Some([-1.0, 0.0, 0.0]),
        "N" | "NORTH" | "+Y" | "Y" => Some([0.0, 1.0, 0.0]),
        "S" | "SOUTH" | "-Y" => Some([0.0, -1.0, 0.0]),
        _ => None,
    }
}

/// 仅从 PDMS 轴向词、`DIR=<轴向>` 或复合朝向串（如 `Y IS E AND Z IS N WRT /*`）解析方向，
/// 绝不把 Dabacon 三元欧拉角 `ORI`（`rx,ry,rz`）误当笛卡尔向量。
pub(crate) fn parse_cardinal_or_pdms_z_dir(raw: &str) -> Option<[f32; 3]> {
    let trimmed = raw.trim();
    if let Some(dir) = parse_cardinal_word(trimmed) {
        return Some(dir);
    }
    if let Some(kv) = extract_kv_tag(trimmed, "DIR")
        && let Some(dir) = parse_cardinal_word(kv)
    {
        return Some(dir);
    }
    let upper = trimmed.to_ascii_uppercase();
    if let Some(idx) = upper.find("Z IS ") {
        let rest = upper[idx + 5..].trim_start();
        let token = rest.split_whitespace().next()?;
        return parse_cardinal_word(token);
    }
    None
}

/// 解析方向字符串：支持 PDMS 轴向词（`U`/`D`/`E`/`W`/`N`/`S`/`+Z` 等）、`Z IS <dir>` 与显式三维向量。
pub(crate) fn parse_dir_vec3(raw: &str) -> Option<[f32; 3]> {
    if let Some(dir) = parse_cardinal_or_pdms_z_dir(raw) {
        return Some(dir);
    }
    parse_point_vec3(raw).and_then(normalize_dir3)
}

fn ori_rot_mat(ori_deg: [f32; 3]) -> glam::DMat3 {
    glam::DMat3::from_rotation_z((ori_deg[2] as f64).to_radians())
        * glam::DMat3::from_rotation_y((ori_deg[1] as f64).to_radians())
        * glam::DMat3::from_rotation_x((ori_deg[0] as f64).to_radians())
}

fn resolve_world_ori_dir(
    refno: RefU64,
    local_dir: [f32; 3],
    attrs: &dyn ElementAttributes,
) -> Option<[f32; 3]> {
    let mut chain: Vec<glam::DMat3> = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = Some(refno);
    let mut saw_euler = false;
    while let Some(r) = cur {
        if r.0 == 0 || !seen.insert(r) || chain.len() >= 64 {
            break;
        }
        if let Some(raw) = attrs.attr_string_of(r, "ORI")
            && let Some(ang) = parse_point_vec3(&raw)
        {
            saw_euler = true;
            chain.push(ori_rot_mat(ang));
        }
        cur = attrs.owner_of(r);
    }
    if !saw_euler {
        return None;
    }
    let mut rot = glam::DMat3::IDENTITY;
    for r in chain.iter().rev() {
        rot *= *r;
    }
    let v = rot * glam::DVec3::new(local_dir[0] as f64, local_dir[1] as f64, local_dir[2] as f64);
    normalize_dir3([v.x as f32, v.y as f32, v.z as f32])
}

/// 解析物项安装空间方向：优先 `P1`/`P2` 坐标差 `P1→P2`，其次 `dir_attrs`（区分 PDMS 文本与 Dabacon 欧拉 `ORI`），缺省回退 `default_dir`。
fn resolve_item_direction(
    item: &Item,
    dir_attrs: &[&str],
    default_dir: [f32; 3],
    attrs: &dyn ElementAttributes,
) -> [f32; 3] {
    let p1 = attrs
        .attr_string_of(item.refno, "P1")
        .or_else(|| attrs.attr_string_of(item.refno, ":P1"))
        .and_then(|s| parse_point_vec3(&s));
    let p2 = attrs
        .attr_string_of(item.refno, "P2")
        .or_else(|| attrs.attr_string_of(item.refno, ":P2"))
        .and_then(|s| parse_point_vec3(&s));
    if let (Some(a), Some(b)) = (p1, p2)
        && let Some(dir) = normalize_dir3([b[0] - a[0], b[1] - a[1], b[2] - a[2]])
    {
        return dir;
    }
    let mut wants_ori = false;
    for &key in dir_attrs {
        if key.eq_ignore_ascii_case("ORI") {
            wants_ori = true;
            if let Some(raw) = attrs.attr_string_of(item.refno, key)
                && let Some(dir) = parse_cardinal_or_pdms_z_dir(&raw)
            {
                return dir;
            }
            continue;
        }
        if key.eq_ignore_ascii_case("SPSP") || key.eq_ignore_ascii_case(":MDSComment") {
            if let Some(raw) = attrs.attr_string_of(item.refno, key)
                && let Some(dir_val) = extract_kv_tag(&raw, "DIR")
                && let Some(dir) = parse_dir_vec3(dir_val)
            {
                return dir;
            }
            continue;
        }
        if let Some(raw) = attrs.attr_string_of(item.refno, key)
            && let Some(dir) = parse_dir_vec3(&raw)
        {
            return dir;
        }
    }
    if wants_ori && let Some(dir) = resolve_world_ori_dir(item.refno, default_dir, attrs) {
        return dir;
    }
    normalize_dir3(default_dir).unwrap_or([0.0, 0.0, 1.0])
}

/// Minkowski 差射线–AABB 求交：求 `source` 沿单位方向 `dir` 平移至首次触碰 `target` 的距离 `t ≥ 0`。
/// 目标完全位于背面或侧向走廊外返回 `None`；背面贴靠（`t_exit ≤ 1e-4`）亦自动排除。
fn directed_clearance_along(source: &Aabb, target: &Aabb, dir: [f32; 3]) -> Option<f32> {
    let m_min = [
        target.mins.x - source.maxs.x,
        target.mins.y - source.maxs.y,
        target.mins.z - source.maxs.z,
    ];
    let m_max = [
        target.maxs.x - source.mins.x,
        target.maxs.y - source.mins.y,
        target.maxs.z - source.mins.z,
    ];
    let mut t_enter = f32::NEG_INFINITY;
    let mut t_exit = f32::INFINITY;
    for axis in 0..3 {
        let d = dir[axis];
        if d.abs() < 1.0e-6 {
            if m_min[axis] > 0.0 || m_max[axis] < 0.0 {
                return None;
            }
        } else {
            let t0 = m_min[axis] / d;
            let t1 = m_max[axis] / d;
            t_enter = t_enter.max(t0.min(t1));
            t_exit = t_exit.min(t0.max(t1));
        }
    }
    if t_enter <= t_exit && t_exit > 1.0e-4 {
        Some(t_enter.max(0.0))
    } else {
        None
    }
}

fn build_probe(aabb: &Aabb, mode: MeasureMode, probe_r: f32, dir: Option<[f32; 3]>) -> Aabb {
    match mode {
        MeasureMode::Surface3D
        | MeasureMode::ParallelSurface3D { .. }
        | MeasureMode::AlongWallNonPenetrating
        | MeasureMode::Surface3DWithPairFilter(_) => expand(aabb, probe_r),
        MeasureMode::VerticalAbove { search_mm }
        | MeasureMode::VerticalBottomToAboveBottom { search_mm } => Aabb::new(
            Point::new(aabb.mins.x, aabb.mins.y, aabb.maxs.z - 1.0e-3),
            Point::new(aabb.maxs.x, aabb.maxs.y, aabb.maxs.z + search_mm.max(probe_r)),
        ),
        MeasureMode::VerticalBelow { search_mm } => Aabb::new(
            Point::new(
                aabb.mins.x,
                aabb.mins.y,
                aabb.mins.z - search_mm.max(probe_r),
            ),
            Point::new(aabb.maxs.x, aabb.maxs.y, aabb.mins.z + 1.0e-3),
        ),
        MeasureMode::WallOrUpperSlab { search_mm } => Aabb::new(
            aabb.mins - Vector::repeat(probe_r),
            Point::new(
                aabb.maxs.x + probe_r,
                aabb.maxs.y + probe_r,
                aabb.maxs.z + search_mm.max(probe_r),
            ),
        ),
        MeasureMode::DirectedClearance { default_dir, .. } => {
            let d = dir.unwrap_or(default_dir);
            let reach = probe_r + 1.0e-3;
            let mut mins = aabb.mins;
            let mut maxs = aabb.maxs;
            for axis in 0..3 {
                let delta = d[axis] * reach;
                if delta >= 0.0 {
                    maxs[axis] += delta;
                } else {
                    mins[axis] += delta;
                }
            }
            Aabb::new(mins, maxs)
        }
        MeasureMode::CrossingVertical { search_mm, .. } => {
            let reach = search_mm.max(probe_r);
            Aabb::new(
                Point::new(aabb.mins.x, aabb.mins.y, aabb.mins.z - reach),
                Point::new(aabb.maxs.x, aabb.maxs.y, aabb.maxs.z + reach),
            )
        }
        MeasureMode::ParallelHorizontalSide { .. } => Aabb::new(
            Point::new(aabb.mins.x - probe_r, aabb.mins.y - probe_r, aabb.mins.z),
            Point::new(aabb.maxs.x + probe_r, aabb.maxs.y + probe_r, aabb.maxs.z),
        ),
        MeasureMode::CabinetWallFace {
            max_wall_mounted_mm,
            ..
        } => {
            let reach = max_wall_mounted_mm.max(probe_r);
            Aabb::new(
                Point::new(aabb.mins.x - reach, aabb.mins.y - reach, aabb.mins.z),
                Point::new(aabb.maxs.x + reach, aabb.maxs.y + reach, aabb.maxs.z),
            )
        }
        MeasureMode::VerticalAboveExpandedXY {
            expand_xy_mm,
            search_mm,
        } => Aabb::new(
            Point::new(
                aabb.mins.x - expand_xy_mm,
                aabb.mins.y - expand_xy_mm,
                aabb.maxs.z - 1.0e-3,
            ),
            Point::new(
                aabb.maxs.x + expand_xy_mm,
                aabb.maxs.y + expand_xy_mm,
                aabb.maxs.z + search_mm.max(probe_r),
            ),
        ),
        MeasureMode::BelowExpandedXYNonElec {
            expand_xy_mm,
            search_mm,
        } => Aabb::new(
            Point::new(
                aabb.mins.x - expand_xy_mm,
                aabb.mins.y - expand_xy_mm,
                aabb.mins.z - search_mm.max(probe_r),
            ),
            Point::new(
                aabb.maxs.x + expand_xy_mm,
                aabb.maxs.y + expand_xy_mm,
                aabb.mins.z + 1.0e-3,
            ),
        ),
        MeasureMode::VerticalBottomToBottom { search_mm } => {
            let reach = search_mm.max(probe_r);
            Aabb::new(
                Point::new(aabb.mins.x, aabb.mins.y, aabb.mins.z - reach),
                Point::new(aabb.maxs.x, aabb.maxs.y, aabb.maxs.z + reach),
            )
        }
    }
}

/// 解析公称直径（支持 `50`、`50mm`、`DN50`、`dn 25`）。
pub fn parse_bore_mm(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let upper = trimmed.to_ascii_uppercase();
    let without_prefix = upper.strip_prefix("DN").unwrap_or(&upper).trim();
    parse_attr_f64(without_prefix).filter(|v| *v > 0.0)
}

/// 解析压力（统一折算为 MPa，支持 `MPa`、`bar`、`kPa` 或纯数值默认 MPa）。
pub fn parse_pressure_mpa(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let upper = trimmed.to_ascii_uppercase();
    let (num_str, scale) = if let Some(s) = upper.strip_suffix("MPA") {
        (s.trim(), 1.0)
    } else if let Some(s) = upper.strip_suffix("KPA") {
        (s.trim(), 0.001)
    } else if let Some(s) = upper.strip_suffix("BAR") {
        (s.trim(), 0.1)
    } else {
        (upper.as_str(), 1.0)
    };
    let v: f64 = num_str.parse().ok()?;
    v.is_finite().then_some(v * scale)
}

fn ancestor_name_with_bran_fallback(
    refno: RefU64,
    bran: Option<RefU64>,
    noun: &str,
    attrs: &dyn ElementAttributes,
) -> Option<(RefU64, String)> {
    attrs.ancestor_of_noun(refno, noun).or_else(|| {
        bran.filter(|&b| b != refno)
            .and_then(|b| attrs.ancestor_of_noun(b, noun))
    })
}

fn attr_string_with_bran_fallback(
    refno: RefU64,
    bran: Option<RefU64>,
    keys: &[&str],
    attrs: &dyn ElementAttributes,
) -> Option<String> {
    for &key in keys {
        if let Some(v) = attrs.attr_string_of(refno, key)
            && !v.trim().is_empty()
        {
            return Some(v);
        }
    }
    if let Some(b) = bran
        && b != refno
    {
        for &key in keys {
            if let Some(v) = attrs.attr_string_of(b, key)
                && !v.trim().is_empty()
            {
                return Some(v);
            }
        }
    }
    None
}

/// 仪控/电气 `SITE` 与 `ZONE` 命名识别配置（`rule_check.toml` 的 `[scope_naming]` 段，#425）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeNamingConfig {
    /// 仪控专业 `SITE` 名称包含关键字（大小写不敏感，缺省兼容 `*INSTHB`、`*INST*`、`仪控*`）。
    #[serde(default = "default_instrument_site_keywords")]
    pub instrument_site_keywords: Vec<String>,
    /// 仪表管线 `ZONE` 名称包含关键字（大小写不敏感，缺省兼容 `*ITUB`、`*-ITUB-*`、`*-YK-TUBE`）。
    #[serde(default = "default_instrument_tubing_zone_keywords")]
    pub instrument_tubing_zone_keywords: Vec<String>,
    /// 仪控设备 `ZONE` 名称包含关键字（大小写不敏感，缺省兼容 `INST`、`仪表`、`NPIC-EM`、`传感器`、`温度计`）。
    #[serde(default = "default_instrument_device_zone_keywords")]
    pub instrument_device_zone_keywords: Vec<String>,
    /// 电气专业 `SITE` 名称包含关键字（大小写不敏感，缺省兼容 `ELECHB`、`ELEC`、`电气`）。
    #[serde(default = "default_electrical_site_keywords")]
    pub electrical_site_keywords: Vec<String>,
    /// 小三箱/转接盒 `ZONE` 名称包含关键字（大小写不敏感，缺省兼容 `YK`、`转接盒`、`JBOX`）。
    #[serde(default = "default_small_box_zone_keywords")]
    pub small_box_zone_keywords: Vec<String>,
}

fn default_instrument_site_keywords() -> Vec<String> {
    vec!["INSTHB".into(), "INST".into(), "仪控".into()]
}
fn default_instrument_tubing_zone_keywords() -> Vec<String> {
    vec!["ITUB".into(), "YK-TUBE".into()]
}
fn default_instrument_device_zone_keywords() -> Vec<String> {
    vec![
        "INST".into(),
        "仪表".into(),
        "NPIC-EM".into(),
        "传感器".into(),
        "温度计".into(),
    ]
}
fn default_electrical_site_keywords() -> Vec<String> {
    vec!["ELECHB".into(), "ELEC".into(), "电气".into()]
}
fn default_small_box_zone_keywords() -> Vec<String> {
    vec!["YK".into(), "转接盒".into(), "JBOX".into()]
}

impl Default for ScopeNamingConfig {
    fn default() -> Self {
        Self {
            instrument_site_keywords: default_instrument_site_keywords(),
            instrument_tubing_zone_keywords: default_instrument_tubing_zone_keywords(),
            instrument_device_zone_keywords: default_instrument_device_zone_keywords(),
            electrical_site_keywords: default_electrical_site_keywords(),
            small_box_zone_keywords: default_small_box_zone_keywords(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct ScopeNamingFileWrapper {
    #[serde(default)]
    scope_naming: Option<ScopeNamingConfig>,
}

pub fn load_scope_naming_config_from_path(
    path: &std::path::Path,
    require_exists: bool,
) -> (ScopeNamingConfig, Option<String>) {
    if !path.is_file() {
        if require_exists {
            return (
                ScopeNamingConfig::default(),
                Some(format!(
                    "规则配置文件 {} 不存在，已退回缺省区域命名识别配置",
                    path.display()
                )),
            );
        }
        return (ScopeNamingConfig::default(), None);
    }
    let built = config::Config::builder()
        .add_source(config::File::from(path).format(config::FileFormat::Toml))
        .build()
        .and_then(|c| c.try_deserialize::<ScopeNamingFileWrapper>());
    match built {
        Ok(file) => (file.scope_naming.unwrap_or_default(), None),
        Err(err) => (
            ScopeNamingConfig::default(),
            Some(format!(
                "规则配置文件 {} 解析失败，已退回缺省区域命名识别配置: {err}",
                path.display()
            )),
        ),
    }
}

pub(crate) fn resolve_rule_check_config_path_from(
    explicit_env: Option<&std::ffi::OsStr>,
    db_option_file: Option<&std::ffi::OsStr>,
    cwd: &std::path::Path,
) -> (std::path::PathBuf, bool) {
    if let Some(exp) = explicit_env.filter(|v| !v.is_empty()) {
        return (std::path::PathBuf::from(exp), true);
    }
    let mut candidates = Vec::new();
    if let Some(dir) = db_option_file
        .filter(|v| !v.is_empty())
        .and_then(|raw| std::path::Path::new(raw).parent())
        .filter(|dir| !dir.as_os_str().is_empty())
    {
        candidates.push(dir.join("rule_check.toml"));
    }
    candidates.push(cwd.join("rule_check.toml"));
    candidates.push(cwd.join("resource").join("rule_check.toml"));
    let chosen = candidates
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| cwd.join("rule_check.toml"));
    (chosen, false)
}

pub(crate) fn resolve_rule_check_config_path() -> (std::path::PathBuf, bool) {
    let explicit = std::env::var_os(room_rules::RULE_CHECK_CONFIG_ENV);
    let db_option = std::env::var_os("DB_OPTION_FILE");
    resolve_rule_check_config_path_from(
        explicit.as_deref(),
        db_option.as_deref(),
        std::path::Path::new("."),
    )
}

pub fn load_scope_naming_config_with_warning() -> (ScopeNamingConfig, Option<String>) {
    let (path, explicit) = resolve_rule_check_config_path();
    let mtime = std::fs::metadata(&path).ok().and_then(|m| m.modified().ok());
    static CACHE: std::sync::OnceLock<
        std::sync::RwLock<
            Option<(
                std::path::PathBuf,
                Option<std::time::SystemTime>,
                ScopeNamingConfig,
                Option<String>,
            )>,
        >,
    > = std::sync::OnceLock::new();
    let lock = CACHE.get_or_init(|| std::sync::RwLock::new(None));
    if let Ok(guard) = lock.read()
        && let Some((cached_path, cached_mtime, cached_cfg, cached_warn)) = guard.as_ref()
        && *cached_path == path
        && *cached_mtime == mtime
    {
        return (cached_cfg.clone(), cached_warn.clone());
    }
    let (cfg, warn) = load_scope_naming_config_from_path(&path, explicit);
    if let Ok(mut guard) = lock.write() {
        *guard = Some((path, mtime, cfg.clone(), warn.clone()));
    }
    (cfg, warn)
}

pub fn current_scope_naming_config() -> ScopeNamingConfig {
    static FAST_CACHE: std::sync::OnceLock<
        std::sync::RwLock<Option<(std::time::Instant, ScopeNamingConfig)>>,
    > = std::sync::OnceLock::new();
    let lock = FAST_CACHE.get_or_init(|| std::sync::RwLock::new(None));
    if let Ok(guard) = lock.read()
        && let Some((checked_at, cfg)) = guard.as_ref()
        && checked_at.elapsed() < std::time::Duration::from_secs(2)
    {
        return cfg.clone();
    }
    let (cfg, _) = load_scope_naming_config_with_warning();
    if let Ok(mut guard) = lock.write() {
        *guard = Some((std::time::Instant::now(), cfg.clone()));
    }
    cfg
}

fn name_matches_any_keyword(name: &str, keywords: &[String]) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return false;
    }
    let upper = trimmed.to_ascii_uppercase();
    keywords.iter().any(|kw| {
        let kw_trim = kw.trim();
        !kw_trim.is_empty() && upper.contains(&kw_trim.to_ascii_uppercase())
    })
}

/// 仪控仪表本体判定（#202 / #425）：仪控 `SITE` 下 `INST`，或仪控设备 `ZONE` 下 `INST`/`EQUI/EQUIP`。
fn is_instrument_device_with_config(
    item: &Item,
    attrs: &dyn ElementAttributes,
    cfg: &ScopeNamingConfig,
) -> bool {
    let bran = bran_of(item, attrs);
    let site_opt = ancestor_name_with_bran_fallback(item.refno, bran, "SITE", attrs);
    let site_is_inst = site_opt
        .as_ref()
        .is_some_and(|(_, sname)| name_matches_any_keyword(sname, &cfg.instrument_site_keywords));
    let zone_opt = ancestor_name_with_bran_fallback(item.refno, bran, "ZONE", attrs);
    let zone_has_ascii_inst = zone_opt
        .as_ref()
        .is_some_and(|(_, zname)| zname.trim().to_ascii_uppercase().contains("INST"));
    let zone_matches_inst = zone_opt.as_ref().is_some_and(|(_, zname)| {
        name_matches_any_keyword(zname, &cfg.instrument_device_zone_keywords)
    });
    if item.noun == "INST" {
        site_is_inst || zone_matches_inst
    } else if EQUI_NOUNS.contains(&item.noun.as_str()) {
        zone_has_ascii_inst || (zone_matches_inst && (site_opt.is_none() || site_is_inst))
    } else {
        false
    }
}

/// 仪控#20（#220 / #425）：仪表或小三箱检修空间受检对象判定，供 `attr_rules` 共用。
pub(crate) fn is_inst_or_small_box_item(
    refno: RefU64,
    noun: &str,
    attrs: &dyn ElementAttributes,
    cfg: &ScopeNamingConfig,
) -> bool {
    let site_opt = attrs.ancestor_of_noun(refno, "SITE");
    let zone_opt = attrs.ancestor_of_noun(refno, "ZONE");
    let site_is_inst = site_opt
        .as_ref()
        .is_some_and(|(_, sname)| name_matches_any_keyword(sname, &cfg.instrument_site_keywords));
    let site_is_elec = site_opt
        .as_ref()
        .is_some_and(|(_, sname)| name_matches_any_keyword(sname, &cfg.electrical_site_keywords));
    let zone_has_ascii_inst = zone_opt
        .as_ref()
        .is_some_and(|(_, zname)| zname.trim().to_ascii_uppercase().contains("INST"));
    let zone_matches_inst = zone_opt.as_ref().is_some_and(|(_, zname)| {
        name_matches_any_keyword(zname, &cfg.instrument_device_zone_keywords)
    });
    if noun == "INST" {
        site_is_inst || zone_matches_inst
    } else if EQUI_NOUNS.contains(&noun) {
        let inst_equi =
            zone_has_ascii_inst || (zone_matches_inst && (site_opt.is_none() || site_is_inst));
        let small_box = (site_is_elec || site_is_inst)
            && zone_opt.as_ref().is_some_and(|(_, zname)| {
                name_matches_any_keyword(zname, &cfg.small_box_zone_keywords)
            });
        inst_equi || small_box
    } else {
        false
    }
}

/// 仪表管 `ITUB` 判定（#204/#205/#207–#210/#212/#221 / #425）：
/// 按 `ScopeNamingConfig` 匹配仪表管 `ZONE`（缺省含 `ITUB` / `YK-TUBE`）且所属 `SITE`（若有）匹配仪控站点。
fn is_instrument_tubing_with_config(
    item: &Item,
    attrs: &dyn ElementAttributes,
    cfg: &ScopeNamingConfig,
) -> bool {
    is_instrument_tubing_refno_with_config(item.refno, bran_of(item, attrs), attrs, cfg)
}

/// BRAN 是否在仪表管线区里（口径同 [`is_instrument_tubing_with_config`]）。BRAN 拓扑规则里仪表管专用的几条按它
/// 圈定适用范围（[`bran_rules::BranScope`]）。
pub fn is_instrument_tubing_bran(bran: RefU64, attrs: &dyn ElementAttributes) -> bool {
    let cfg = current_scope_naming_config();
    is_instrument_tubing_refno_with_config(bran, Some(bran), attrs, &cfg)
}

pub fn is_instrument_tubing_refno_with_config(
    refno: RefU64,
    bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
    cfg: &ScopeNamingConfig,
) -> bool {
    let Some((_, zone_name)) = ancestor_name_with_bran_fallback(refno, bran, "ZONE", attrs) else {
        return false;
    };
    if !name_matches_any_keyword(&zone_name, &cfg.instrument_tubing_zone_keywords) {
        return false;
    }
    match ancestor_name_with_bran_fallback(refno, bran, "SITE", attrs) {
        Some((_, site_name)) => {
            name_matches_any_keyword(&site_name, &cfg.instrument_site_keywords)
        }
        None => true,
    }
}

/// 高能管道判定（#202/#205）：非仪表管，`DN > 25 mm` 且（`press > 2 MPa` 或 `TEMP > 100℃`）。
fn is_high_energy_pipe_with_config(
    item: &Item,
    attrs: &dyn ElementAttributes,
    cfg: &ScopeNamingConfig,
) -> bool {
    if is_instrument_tubing_with_config(item, attrs, cfg) {
        return false;
    }
    let bran = bran_of(item, attrs);
    let bore_mm = attr_string_with_bran_fallback(
        item.refno,
        bran,
        &["BORE", "HBOR", "TBOR", "ABORE", "LBORE", "DN"],
        attrs,
    )
    .and_then(|raw| parse_bore_mm(&raw));
    let Some(dn) = bore_mm else {
        return false;
    };
    if dn <= 25.0 {
        return false;
    }
    let press_mpa = attr_string_with_bran_fallback(
        item.refno,
        bran,
        &["press", "PRESS", "PRES", ":PRESS"],
        attrs,
    )
    .and_then(|raw| parse_pressure_mpa(&raw));
    let temp_c = attr_string_with_bran_fallback(
        item.refno,
        bran,
        &["TEMP", "temp", "DTEMP", ":TEMP"],
        attrs,
    )
    .and_then(|raw| parse_attr_f64(&raw));
    press_mpa.is_some_and(|p| p > 2.0) || temp_c.is_some_and(|t| t > 100.0)
}

/// 提取 `PIPE` 名称后缀（安全列/保护组标识，如 `/1RCP-ITUB-1A` → `1A`）。
fn pipe_name_suffix(name: &str) -> Option<String> {
    let trimmed = name.trim().trim_start_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let suffix = trimmed
        .rsplit(['-', '_'])
        .next()
        .unwrap_or(trimmed)
        .trim()
        .to_ascii_uppercase();
    (!suffix.is_empty()).then_some(suffix)
}

fn safety_group_key(
    refno: RefU64,
    bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
) -> Option<String> {
    let func = attr_string_with_bran_fallback(refno, bran, FUNCTION_ATTR_KEYS, attrs)
        .map(|s| s.trim().to_ascii_uppercase());
    let pipe_suffix = ancestor_name_with_bran_fallback(refno, bran, "PIPE", attrs)
        .and_then(|(_, name)| pipe_name_suffix(&name));
    match (func, pipe_suffix) {
        (Some(f), Some(p)) => Some(format!("{f}|{p}")),
        (Some(f), None) => Some(f),
        (None, Some(p)) => Some(p),
        (None, None) => None,
    }
}

fn support_tag_of(
    refno: RefU64,
    bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
) -> Option<String> {
    attr_string_with_bran_fallback(
        refno,
        bran,
        &[":NPHSASR", ":NPHSasr", "NPHSASR", "NPHSasr"],
        attrs,
    )
    .map(|s| s.trim().to_ascii_uppercase())
}

fn is_wall_penetrating(
    source_refno: RefU64,
    source_bran: Option<RefU64>,
    source: &Aabb,
    wall: &Aabb,
    attrs: &dyn ElementAttributes,
) -> bool {
    if let Some(flag) = attr_string_with_bran_fallback(
        source_refno,
        source_bran,
        &["THRUWALL", ":THRUWALL", "WALL_PENETRATION"],
        attrs,
    ) {
        let u = flag.trim().to_ascii_uppercase();
        if matches!(u.as_str(), "TRUE" | "1" | "Y" | "YES") {
            return true;
        }
    }
    let wall_ext = wall.extents();
    let (thin_axis, long_axis) = if wall_ext.x <= wall_ext.y {
        (0usize, 1usize)
    } else {
        (1usize, 0usize)
    };
    let crosses_thin = source.mins[thin_axis] < wall.mins[thin_axis]
        && source.maxs[thin_axis] > wall.maxs[thin_axis];
    let overlaps_long = source.mins[long_axis] <= wall.maxs[long_axis]
        && source.maxs[long_axis] >= wall.mins[long_axis];
    let overlaps_z = source.mins.z <= wall.maxs.z && source.maxs.z >= wall.mins.z;
    crosses_thin && overlaps_long && overlaps_z
}

/// 解析仪控位号标记（优先 `:YKSX`/`YKSX`，其次 `SPSP`/`:MDSComment` 中的 `YKSX=` 键值）。
pub(crate) fn resolve_yksx_tag(
    refno: RefU64,
    bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
) -> Option<String> {
    for &key in YKSX_ATTR_KEYS {
        if let Some(v) = attrs.attr_string_of(refno, key)
            && !v.trim().is_empty()
        {
            return Some(v.trim().to_string());
        }
    }
    for owner in std::iter::once(refno).chain(bran) {
        for key in ["SPSP", ":MDSComment"] {
            if let Some(raw) = attrs.attr_string_of(owner, key)
                && let Some(val) = extract_kv_tag(&raw, "YKSX")
            {
                return Some(val.to_string());
            }
        }
    }
    None
}

/// 解析管线流体介质（优先 `:ZD_FLUID`/`ZD_FLUID`/`FLUID`，其次 `SPSP`/`DESC`/`:MDSComment` 中 `ZD_FLUID=`，再回退 `BRAN`/`PIPE` 的 `FUNC`/`DUTY`）。
pub(crate) fn resolve_fluid_medium(
    refno: RefU64,
    bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
) -> Option<String> {
    let pipe = ancestor_name_with_bran_fallback(refno, bran, "PIPE", attrs).map(|(r, _)| r);
    let chain: Vec<RefU64> = std::iter::once(refno)
        .chain(bran)
        .chain(pipe)
        .collect();
    for &r in &chain {
        for key in [":ZD_FLUID", "ZD_FLUID", "FLUID"] {
            if let Some(v) = attrs.attr_string_of(r, key)
                && !v.trim().is_empty()
            {
                return Some(v.trim().to_string());
            }
        }
    }
    for &r in &chain {
        for key in ["SPSP", "DESC", ":MDSComment"] {
            if let Some(raw) = attrs.attr_string_of(r, key)
                && let Some(val) = extract_kv_tag(&raw, "ZD_FLUID")
            {
                return Some(val.to_string());
            }
        }
    }
    for r_opt in [bran, pipe] {
        if let Some(r) = r_opt {
            for key in ["FUNC", "DUTY"] {
                if let Some(v) = attrs.attr_string_of(r, key)
                    && !v.trim().is_empty()
                {
                    return Some(v.trim().to_string());
                }
            }
        }
    }
    None
}

fn is_gas_fluid_str(fluid: &str) -> bool {
    let u = fluid.to_ascii_uppercase();
    u.contains("GAS")
        || u.contains("AIR")
        || u.contains("STEAM")
        || has_token_code(&u, "H2")
        || has_token_code(&u, "N2")
        || fluid.contains('气')
        || fluid.contains('汽')
}

fn is_liquid_root_valve(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let bran = bran_of(item, attrs);
    if resolve_yksx_tag(item.refno, bran, attrs).is_none() {
        return false;
    }
    let Some(fluid) = resolve_fluid_medium(item.refno, bran, attrs) else {
        return false;
    };
    if is_gas_fluid_str(&fluid) {
        return false;
    }
    let u = fluid.to_ascii_uppercase();
    u.contains("WATER")
        || has_token_code(&u, "H2O")
        || u.contains("LIQ")
        || u.contains("OIL")
        || u.contains("COND")
        || u.contains("FEED")
        || fluid.contains('水')
        || fluid.contains('液')
        || fluid.contains('油')
}

fn is_elec_or_inst_cabinet_zone(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let bran = bran_of(item, attrs);
    let site_elec = ancestor_name_with_bran_fallback(item.refno, bran, "SITE", attrs)
        .is_some_and(|(_, name)| name.to_ascii_uppercase().contains("ELEC"));
    if !site_elec {
        return false;
    }
    ancestor_name_with_bran_fallback(item.refno, bran, "ZONE", attrs).is_some_and(|(_, name)| {
        let u = name.trim().to_ascii_uppercase();
        u.rsplit('-').next().is_some_and(|tail| tail == "EQUI")
    })
}

fn is_gas_root_valve(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let bran = bran_of(item, attrs);
    if resolve_yksx_tag(item.refno, bran, attrs).is_none() {
        return false;
    }
    let Some(fluid) = resolve_fluid_medium(item.refno, bran, attrs) else {
        return false;
    };
    is_gas_fluid_str(&fluid)
}

/// 桥架电压/类型等级识别（电气#3 MV/LV 或 BXT 二位 W/X；电气#4 C/M 或 BXT 二位 Y/Z）。
fn tray_matches_voltage_class(
    item: &Item,
    prefixes: &[&str],
    bxt_second_chars: &[char],
    attrs: &dyn ElementAttributes,
) -> bool {
    let bran = bran_of(item, attrs);
    let candidates = [
        attrs.name_of(item.refno),
        bran.and_then(|b| attrs.name_of(b)),
        attr_string_with_bran_fallback(item.refno, bran, &["BXT", ":BXT", "SPREF"], attrs),
    ];
    for raw in candidates.into_iter().flatten() {
        let trimmed = raw.trim().trim_start_matches('/').to_ascii_uppercase();
        if let Some(first) = trimmed.split('-').next()
            && prefixes.contains(&first)
        {
            return true;
        }
        // BXT 编码第二位（如 `1W...` / `BW...` 识别 W/X/Y/Z）
        let chars: Vec<char> = trimmed.chars().collect();
        if chars.len() >= 2 && bxt_second_chars.contains(&chars[1]) {
            return true;
        }
    }
    false
}

fn is_under_path_site(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let bran = bran_of(item, attrs);
    ancestor_name_with_bran_fallback(item.refno, bran, "SITE", attrs)
        .is_some_and(|(_, name)| name.to_ascii_uppercase().contains("PATH"))
}

fn is_embedded_plate(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let text = [
        attrs.name_of(item.refno),
        attrs.attr_string_of(item.refno, "SPREF"),
        attrs.attr_string_of(item.refno, "STEXT"),
        attrs.attr_string_of(item.refno, "DESC"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    let u = text.to_ascii_uppercase();
    text.contains("埋件")
        || text.contains("预埋")
        || u.contains("EMBED")
        || u.contains("YMJ")
        || u.contains("-EP")
        || u.contains("/EP")
}

fn is_wall_mounted_case_box(item: &Item, attrs: &dyn ElementAttributes) -> bool {
    let bran = bran_of(item, attrs);
    let site_elec = ancestor_name_with_bran_fallback(item.refno, bran, "SITE", attrs)
        .is_some_and(|(_, name)| name.to_ascii_uppercase().contains("ELEC"));
    let zone_case = ancestor_name_with_bran_fallback(item.refno, bran, "ZONE", attrs)
        .is_some_and(|(_, name)| name.to_ascii_uppercase().contains("CASE"));
    if !(site_elec && zone_case) {
        return false;
    }
    let text = [
        attrs.name_of(item.refno),
        attrs.attr_string_of(item.refno, "SPREF"),
        attrs.attr_string_of(item.refno, "STEXT"),
        attrs.attr_string_of(item.refno, "DESC"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
    .to_ascii_uppercase();
    ["CR", "AR", "BE"].iter().any(|code| text.contains(code))
}

/// 同属主（PIPE / HVAC）下两根不同 BRAN 在分支件接头处相碰免报的分支件类型与最大贴合距（#412）。
const JUNCTION_BRANCH_FITTING_NOUNS: &[&str] = &["BRCO", "TEE", "OLET", "THRE", "CROS"];
const JUNCTION_TOUCH_MAX_MM: f32 = 1.0;

fn is_junction_branch_fitting(noun: &str) -> bool {
    JUNCTION_BRANCH_FITTING_NOUNS
        .iter()
        .any(|n| n.eq_ignore_ascii_case(noun))
}

fn bran_route_owner(
    bran: RefU64,
    attrs: &dyn ElementAttributes,
    cache: &mut HashMap<RefU64, Option<RefU64>>,
) -> Option<RefU64> {
    *cache.entry(bran).or_insert_with(|| {
        attrs
            .ancestor_of_noun(bran, "PIPE")
            .or_else(|| attrs.ancestor_of_noun(bran, "HVAC"))
            .map(|(r, _)| r)
    })
}

fn is_same_owner_branch_fitting_pair(
    source_noun: &str,
    source_bran: Option<RefU64>,
    target_noun: &str,
    target_bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
    owner_cache: &mut HashMap<RefU64, Option<RefU64>>,
) -> bool {
    if !is_junction_branch_fitting(source_noun) && !is_junction_branch_fitting(target_noun) {
        return false;
    }
    let (Some(sb), Some(tb)) = (source_bran, target_bran) else {
        return false;
    };
    if sb == tb {
        return false;
    }
    let Some(so) = bran_route_owner(sb, attrs, owner_cache) else {
        return false;
    };
    Some(so) == bran_route_owner(tb, attrs, owner_cache)
}

/// 一根 BRAN 的 `HREF` / `TREF` 原文，按 BRAN 缓存：同一根管的成员会反复问到它。
fn bran_links<'c>(
    bran: RefU64,
    attrs: &dyn ElementAttributes,
    cache: &'c mut HashMap<RefU64, [Option<String>; 2]>,
) -> &'c [Option<String>; 2] {
    cache
        .entry(bran)
        .or_insert_with(|| [attrs.attr_string_of(bran, "HREF"), attrs.attr_string_of(bran, "TREF")])
}

/// 两物项所属 BRAN 头尾相连：一侧 BRAN 的 `HREF` / `TREF` 指向另一侧物项或它的 BRAN（支管接主管、
/// 管接管）。接口处两件贴合是连接而不是净距不足（#174 S2 族「HREF 相连件」排除项）。
fn brans_linked(
    source_refno: RefU64,
    source_bran: Option<RefU64>,
    target_refno: RefU64,
    target_bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
    cache: &mut HashMap<RefU64, [Option<String>; 2]>,
) -> bool {
    let mut links_to = |bran: Option<RefU64>, other: RefU64, other_bran: Option<RefU64>| {
        bran.is_some_and(|bran| {
            bran_links(bran, attrs, cache)
                .iter()
                .flatten()
                .any(|raw| refno_matches_attr_link(raw, other, other_bran))
        })
    };
    links_to(source_bran, target_refno, target_bran)
        || links_to(target_bran, source_refno, source_bran)
}

fn refno_matches_attr_link(raw: &str, target: RefU64, target_bran: Option<RefU64>) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed == target.to_pdms_str() {
        return true;
    }
    if let Some(tb) = target_bran
        && trimmed == tb.to_pdms_str()
    {
        return true;
    }
    if let Ok(parsed) = <RefU64 as std::str::FromStr>::from_str(trimmed) {
        return parsed == target || target_bran == Some(parsed);
    }
    false
}

fn passes_pair_exclusion(
    policy: PairExclusion,
    source_refno: RefU64,
    source_bran: Option<RefU64>,
    target_refno: RefU64,
    target_bran: Option<RefU64>,
    attrs: &dyn ElementAttributes,
) -> bool {
    match policy {
        PairExclusion::RequireDifferentSafetyGroup => {
            let pipe_a = ancestor_name_with_bran_fallback(source_refno, source_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            let pipe_b = ancestor_name_with_bran_fallback(target_refno, target_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            if pipe_a.is_some() && pipe_a == pipe_b {
                return false;
            }
            let ga = safety_group_key(source_refno, source_bran, attrs);
            let gb = safety_group_key(target_refno, target_bran, attrs);
            matches!((ga, gb), (Some(a), Some(b)) if a != b)
        }
        PairExclusion::ExcludeSharedSupport => {
            let sa = support_tag_of(source_refno, source_bran, attrs);
            let sb = support_tag_of(target_refno, target_bran, attrs);
            !(sa.is_some() && sa == sb)
        }
        PairExclusion::ExcludeSamePipeAndSharedSupport => {
            let pipe_a = ancestor_name_with_bran_fallback(source_refno, source_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            let pipe_b = ancestor_name_with_bran_fallback(target_refno, target_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            if pipe_a.is_some() && pipe_a == pipe_b {
                return false;
            }
            let sa = support_tag_of(source_refno, source_bran, attrs);
            let sb = support_tag_of(target_refno, target_bran, attrs);
            !(sa.is_some() && sa == sb)
        }
        PairExclusion::ExcludeInstrumentOwnRelated => {
            // 排除同 PIPE、HREF/CREF 所连被测管道、TREF 所连仪表/根阀以及自身支架（:NPHSasr 指向该目标）
            let pipe_a = ancestor_name_with_bran_fallback(source_refno, source_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            let pipe_b = ancestor_name_with_bran_fallback(target_refno, target_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            if pipe_a.is_some() && pipe_a == pipe_b {
                return false;
            }
            for key in ["HREF", "CREF", "TREF"] {
                if let Some(raw) =
                    attr_string_with_bran_fallback(source_refno, source_bran, &[key], attrs)
                    && refno_matches_attr_link(&raw, target_refno, target_bran)
                {
                    return false;
                }
            }
            if let Some(own_sup) = support_tag_of(source_refno, source_bran, attrs) {
                if refno_matches_attr_link(&own_sup, target_refno, target_bran) {
                    return false;
                }
                if attrs
                    .name_of(target_refno)
                    .is_some_and(|n| n.trim().to_ascii_uppercase() == own_sup)
                {
                    return false;
                }
            }
            true
        }
        PairExclusion::RequirePairedItubSamePipeWithHref => {
            let pipe_a = ancestor_name_with_bran_fallback(source_refno, source_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            let pipe_b = ancestor_name_with_bran_fallback(target_refno, target_bran, "PIPE", attrs)
                .map(|(r, _)| r);
            if pipe_a.is_none() || pipe_a != pipe_b {
                return false;
            }
            let href_a =
                attr_string_with_bran_fallback(source_refno, source_bran, &["HREF", "CREF"], attrs);
            let href_b =
                attr_string_with_bran_fallback(target_refno, target_bran, &["HREF", "CREF"], attrs);
            href_a.is_some() && href_b.is_some()
        }
    }
}

fn xy_overlaps_expanded(a: &Aabb, b: &Aabb, pad_xy: f32) -> bool {
    a.mins.x - pad_xy <= b.maxs.x
        && a.maxs.x + pad_xy >= b.mins.x
        && a.mins.y - pad_xy <= b.maxs.y
        && a.maxs.y + pad_xy >= b.mins.y
}

fn measure_clearance(
    mode: MeasureMode,
    source_refno: RefU64,
    source_bran: Option<RefU64>,
    source: &Aabb,
    target_refno: RefU64,
    target_bran: Option<RefU64>,
    target_noun: &str,
    target: &Aabb,
    dir: Option<[f32; 3]>,
    attrs: &dyn ElementAttributes,
) -> Option<f32> {
    match mode {
        MeasureMode::Surface3D => Some(spatial_query::aabb_min_distance(source, target)),
        MeasureMode::AlongWallNonPenetrating => {
            if is_wall_penetrating(source_refno, source_bran, source, target, attrs) {
                return None;
            }
            Some(spatial_query::aabb_min_distance(source, target))
        }
        MeasureMode::Surface3DWithPairFilter(policy) => {
            if !passes_pair_exclusion(
                policy,
                source_refno,
                source_bran,
                target_refno,
                target_bran,
                attrs,
            ) {
                return None;
            }
            Some(spatial_query::aabb_min_distance(source, target))
        }
        MeasureMode::VerticalAbove { .. } => {
            if !xy_overlaps(source, target) || target.maxs.z <= source.maxs.z {
                return None;
            }
            Some((target.mins.z - source.maxs.z).max(0.0))
        }
        MeasureMode::VerticalAboveExpandedXY { expand_xy_mm, .. } => {
            if !xy_overlaps_expanded(source, target, expand_xy_mm) || target.maxs.z <= source.maxs.z
            {
                return None;
            }
            Some((target.mins.z - source.maxs.z).max(0.0))
        }
        MeasureMode::VerticalBottomToAboveBottom { .. } => {
            if !xy_overlaps(source, target) || target.maxs.z <= source.maxs.z {
                return None;
            }
            Some((target.mins.z - source.mins.z).max(0.0))
        }
        MeasureMode::VerticalBottomToBottom { .. } => {
            if !xy_overlaps(source, target) {
                return None;
            }
            let dz = (target.mins.z - source.mins.z).abs();
            (dz > 1.0).then_some(dz)
        }
        MeasureMode::VerticalBelow { .. } => {
            if !xy_overlaps(source, target) || target.mins.z >= source.mins.z {
                return None;
            }
            Some((source.mins.z - target.maxs.z).max(0.0))
        }
        MeasureMode::BelowExpandedXYNonElec { expand_xy_mm, .. } => {
            if ELEC_SPEC_VALUES.contains(&attrs.spec_value_of(target_refno)) {
                return None;
            }
            if !xy_overlaps_expanded(source, target, expand_xy_mm) || target.mins.z >= source.mins.z
            {
                return None;
            }
            Some((source.mins.z - target.maxs.z).max(0.0))
        }
        MeasureMode::WallOrUpperSlab { .. } => {
            if FLOOR_NOUNS.contains(&target_noun) {
                if !xy_overlaps(source, target) || target.maxs.z <= source.maxs.z {
                    return None;
                }
                Some((target.mins.z - source.maxs.z).max(0.0))
            } else {
                Some(spatial_query::aabb_min_distance(source, target))
            }
        }
        MeasureMode::DirectedClearance { default_dir, .. } => {
            directed_clearance_along(source, target, dir.unwrap_or(default_dir))
        }
        MeasureMode::ParallelSurface3D { max_angle_deg } => {
            let a = horizontal_axis_xy(source, source_refno, attrs);
            let b = horizontal_axis_xy(target, target_refno, attrs);
            if xy_angle_deg(a, b) > max_angle_deg {
                return None;
            }
            Some(spatial_query::aabb_min_distance(source, target))
        }
        MeasureMode::CrossingVertical { min_angle_deg, .. } => {
            if !xy_overlaps(source, target) {
                return None;
            }
            let a = horizontal_axis_xy(source, source_refno, attrs);
            let b = horizontal_axis_xy(target, target_refno, attrs);
            if xy_angle_deg(a, b) <= min_angle_deg {
                return None;
            }
            if target.mins.z >= source.maxs.z {
                Some(target.mins.z - source.maxs.z)
            } else if source.mins.z >= target.maxs.z {
                Some(source.mins.z - target.maxs.z)
            } else if (source.center().z - target.center().z).abs() > 1.0e-3 {
                Some(0.0)
            } else {
                None
            }
        }
        MeasureMode::ParallelHorizontalSide { max_angle_deg } => {
            if source.mins.z > target.maxs.z || source.maxs.z < target.mins.z {
                return None;
            }
            let a = horizontal_axis_xy(source, source_refno, attrs);
            let b = horizontal_axis_xy(target, target_refno, attrs);
            if xy_angle_deg(a, b) > max_angle_deg {
                return None;
            }
            if !proj_overlaps_along_xy(source, target, a) {
                return None;
            }
            Some(xy_min_distance(source, target))
        }
        MeasureMode::CabinetWallFace {
            face,
            dir_attrs,
            max_wall_mounted_mm,
        } => {
            let front = resolve_cabinet_front_xy(source, source_refno, dir_attrs, attrs);
            let dist = match face {
                CabinetFace::Back => {
                    directed_clearance_along(source, target, [-front[0], -front[1], 0.0])
                }
                CabinetFace::Side => {
                    let left = directed_clearance_along(source, target, [-front[1], front[0], 0.0]);
                    let right =
                        directed_clearance_along(source, target, [front[1], -front[0], 0.0]);
                    match (left, right) {
                        (Some(l), Some(r)) => Some(l.min(r)),
                        (Some(l), None) => Some(l),
                        (None, Some(r)) => Some(r),
                        (None, None) => None,
                    }
                }
            }?;
            (dist < max_wall_mounted_mm).then_some(dist)
        }
    }
}

fn matches_name_predicate(
    item: &Item,
    predicate: NamePredicate,
    attrs: &dyn ElementAttributes,
    cfg: &ScopeNamingConfig,
) -> bool {
    let refno = item.refno;
    match predicate {
        NamePredicate::Any => true,
        NamePredicate::NameContains(needle) => {
            let upper = needle.to_ascii_uppercase();
            attrs
                .name_of(refno)
                .is_some_and(|n| n.to_ascii_uppercase().contains(&upper))
        }
        NamePredicate::NameContainsWhenNoun { nouns, needle } => {
            if !nouns.contains(&item.noun.as_str()) {
                return true;
            }
            let upper = needle.to_ascii_uppercase();
            attrs.name_of(refno).is_some_and(|n| {
                let nu = n.to_ascii_uppercase();
                if upper.bytes().all(|b| b.is_ascii_alphanumeric()) {
                    has_delimited_code(&nu, &upper)
                } else {
                    nu.contains(&upper)
                }
            })
        }
        NamePredicate::NameOrSpecContains(needle) => {
            let upper = needle.to_ascii_uppercase();
            if attrs
                .name_of(refno)
                .is_some_and(|n| n.to_ascii_uppercase().contains(&upper))
            {
                return true;
            }
            for key in ["SPREF", "STEXT", "DESC"] {
                if attrs
                    .attr_string_of(refno, key)
                    .is_some_and(|v| v.to_ascii_uppercase().contains(&upper))
                {
                    return true;
                }
            }
            false
        }
        NamePredicate::NameOrSpecContainsAny(needles) => needles.iter().any(|needle| {
            let upper = needle.to_ascii_uppercase();
            if attrs
                .name_of(refno)
                .is_some_and(|n| n.contains(needle) || n.to_ascii_uppercase().contains(&upper))
            {
                return true;
            }
            ["SPREF", "STEXT", "DESC"].iter().any(|key| {
                attrs
                    .attr_string_of(refno, key)
                    .is_some_and(|v| v.contains(needle) || v.to_ascii_uppercase().contains(&upper))
            })
        }),
        NamePredicate::AttrContains { keys, needle } => {
            let upper = needle.to_ascii_uppercase();
            let direct = keys.iter().any(|key| {
                attrs
                    .attr_string_of(refno, key)
                    .is_some_and(|v| v.to_ascii_uppercase().contains(&upper))
            });
            if direct {
                return true;
            }
            if *keys == *YKSX_ATTR_KEYS {
                return resolve_yksx_tag(refno, bran_of(item, attrs), attrs)
                    .is_some_and(|v| v.to_ascii_uppercase().contains(&upper));
            }
            false
        }
        NamePredicate::NameEndsWithAny(suffixes) => attrs.name_of(refno).is_some_and(|n| {
            let upper = n.trim().to_ascii_uppercase();
            suffixes
                .iter()
                .any(|s| upper.ends_with(&s.to_ascii_uppercase()))
        }),
        NamePredicate::ExcludeSpecValues(excluded) => {
            !excluded.contains(&attrs.spec_value_of(refno))
        }
        NamePredicate::InstrumentDevice => is_instrument_device_with_config(item, attrs, cfg),
        NamePredicate::InstrumentTubing => is_instrument_tubing_with_config(item, attrs, cfg),
        NamePredicate::NonInstrumentTubing => !is_instrument_tubing_with_config(item, attrs, cfg),
        NamePredicate::HighEnergyPipe => is_high_energy_pipe_with_config(item, attrs, cfg),
        NamePredicate::LiquidRootValve => is_liquid_root_valve(item, attrs),
        NamePredicate::ElecOrInstCabinetZone => is_elec_or_inst_cabinet_zone(item, attrs),
        NamePredicate::WallMountedCaseBox => is_wall_mounted_case_box(item, attrs),
        NamePredicate::GasRootValve => is_gas_root_valve(item, attrs),
        NamePredicate::TrayVoltageClassMvLv => {
            tray_matches_voltage_class(item, &["MV", "LV"], &['W', 'X'], attrs)
        }
        NamePredicate::TrayVoltageClassCm => {
            tray_matches_voltage_class(item, &["C", "M"], &['Y', 'Z'], attrs)
        }
        NamePredicate::UnderPathSite => is_under_path_site(item, attrs),
        NamePredicate::EmbeddedPlate => is_embedded_plate(item, attrs),
        NamePredicate::PipeFlange => {
            ancestor_name_with_bran_fallback(item.refno, bran_of(item, attrs), "HVAC", attrs)
                .is_none()
        }
        NamePredicate::HvacFlange => {
            ancestor_name_with_bran_fallback(item.refno, bran_of(item, attrs), "PIPE", attrs)
                .is_none()
        }
    }
}

/// 解析 `INSU` 属性里的隔热层厚度（mm）；空串、0、非数值（如 `NONE`）返回 `None`。
pub fn parse_insulation_mm(raw: &str) -> Option<f32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let numeric = trimmed
        .strip_suffix("mm")
        .or_else(|| trimmed.strip_suffix("MM"))
        .unwrap_or(trimmed)
        .trim();
    let v: f32 = numeric.parse().ok()?;
    (v.is_finite() && v > 0.0).then_some(v)
}

/// 物项或 `BRAN` 的有效隔热层径向厚度（mm，#426）：
/// 1. 优先读物项自身或所属 `BRAN` 的直读 `INSU` 属性；
/// 2. 直读为空或 0 时，若自身或所属 `BRAN` 带有非空 `ISPE`，按 `TEMP` 与管径（`PBOR`/`HBOR`）经 `ISPE` 选型树解析径向保温厚度。
pub fn resolve_effective_insulation_mm(
    refno: RefU64,
    bran_hint: Option<RefU64>,
    attrs: &dyn ElementAttributes,
) -> f32 {
    if let Some(raw) = attrs.attr_string_of(refno, "INSU")
        && let Some(mm) = parse_insulation_mm(&raw)
    {
        return mm;
    }
    let bran = bran_hint.or_else(|| attrs.branch_root_of(refno));
    if let Some(b) = bran
        && b != refno
        && let Some(raw) = attrs.attr_string_of(b, "INSU")
        && let Some(mm) = parse_insulation_mm(&raw)
    {
        return mm;
    }

    let parse_ref = |s: String| -> Option<RefU64> {
        std::str::FromStr::from_str(s.trim())
            .ok()
            .filter(|r: &RefU64| *r != RefU64(0))
    };
    let ispe = attrs
        .attr_string_of(refno, "ISPE")
        .and_then(parse_ref)
        .or_else(|| bran.and_then(|b| attrs.attr_string_of(b, "ISPE")).and_then(parse_ref));
    let Some(ispe_ref) = ispe else {
        return 0.0;
    };

    let temp_c = attrs
        .attr_string_of(refno, "TEMP")
        .and_then(|s| parse_attr_f64(&s))
        .filter(|v| *v > -9999.0)
        .or_else(|| {
            bran.and_then(|b| attrs.attr_string_of(b, "TEMP"))
                .and_then(|s| parse_attr_f64(&s))
                .filter(|v| *v > -9999.0)
        });
    let first_pos_bore = |r: RefU64, keys: &[&str]| -> Option<f64> {
        keys.iter().find_map(|k| {
            let raw = attrs.attr_string_of(r, k)?;
            raw.split([',', ' '])
                .map(str::trim)
                .find(|t| !t.is_empty())
                .and_then(parse_attr_f64)
                .filter(|v| *v > 0.0)
        })
    };
    let bore_mm = first_pos_bore(refno, &["PBOR", "ABORE", "LBORE", "HBOR", "TBOR"])
        .or_else(|| bran.and_then(|b| first_pos_bore(b, &["HBOR", "TBOR", "PBOR"])));

    attrs.resolve_ispe_mm(ispe_ref, temp_c, bore_mm).unwrap_or(0.0)
}

/// 物项的有效隔热层厚度（mm）：先读 `INSU`，回退解析 `ISPE`（#426）。
fn insulation_mm_of(item: &Item, attrs: &dyn ElementAttributes) -> f32 {
    resolve_effective_insulation_mm(item.refno, item.bran_hint, attrs)
}

/// 解析属性里的数值（支持 `60`、`85.5C`、`85℃`、`120 degC`、`250mm` 等常见后缀）。
pub fn parse_attr_f64(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let numeric = trimmed
        .strip_suffix("mm")
        .or_else(|| trimmed.strip_suffix("MM"))
        .unwrap_or(trimmed)
        .trim()
        .trim_end_matches(['℃', '°', 'C', 'c', ' '])
        .trim_end_matches("deg")
        .trim();
    let v: f64 = numeric.parse().ok()?;
    v.is_finite().then_some(v)
}

/// 读取物项数值属性（先读自身，缺省回退至所属 `BRAN`）。
fn attr_f64_of(item: &Item, key: &str, attrs: &dyn ElementAttributes) -> Option<f64> {
    if let Some(raw) = attrs.attr_string_of(item.refno, key)
        && let Some(v) = parse_attr_f64(&raw)
    {
        return Some(v);
    }
    if let Some(bran) = bran_of(item, attrs)
        && bran != item.refno
        && let Some(raw) = attrs.attr_string_of(bran, key)
        && let Some(v) = parse_attr_f64(&raw)
    {
        return Some(v);
    }
    None
}

fn collect_set_items(
    spec: &SetSpec,
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    equipment: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    scope_cfg: &ScopeNamingConfig,
) -> Vec<Item> {
    let items: Vec<Item> = entries
        .iter()
        .filter(|i| spec.nouns.contains(&i.noun.as_str()))
        .cloned()
        .collect();
    finalize_collected_set_items(spec, items, tubes, equipment, attrs, scope_cfg)
}

fn finalize_collected_set_items(
    spec: &SetSpec,
    mut items: Vec<Item>,
    tubes: &HashMap<RefU64, Aabb>,
    equipment: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    scope_cfg: &ScopeNamingConfig,
) -> Vec<Item> {
    if spec.include_tube_union {
        items.extend(tubes.iter().map(|(&refno, &aabb)| Item {
            refno,
            noun: "TUBI".to_string(),
            aabb,
            bran_hint: Some(refno),
        }));
    }
    if is_equipment_set(spec) && !equipment.is_empty() {
        let present: HashSet<RefU64> = items.iter().map(|i| i.refno).collect();
        let mut merged: Vec<Item> = equipment
            .iter()
            .filter(|(refno, _)| !present.contains(refno))
            .map(|(&refno, &aabb)| Item {
                refno,
                noun: "EQUI".to_string(),
                aabb,
                bran_hint: None,
            })
            .collect();
        merged.sort_by_key(|item| item.refno.0);
        items.extend(merged);
    }
    if spec.insulation_filter == InsulationFilter::Any
        && !spec.expand_by_insulation
        && spec.name_predicate == NamePredicate::Any
        && spec.min_attr_f64.is_none()
    {
        return items;
    }
    let mut filtered = Vec::with_capacity(items.len());
    for mut item in items {
        if !matches_name_predicate(&item, spec.name_predicate, attrs, scope_cfg) {
            continue;
        }
        if let Some((key, min_val)) = spec.min_attr_f64 {
            let Some(val) = attr_f64_of(&item, key, attrs) else {
                continue;
            };
            if val < min_val {
                continue;
            }
        }
        if spec.insulation_filter != InsulationFilter::Any || spec.expand_by_insulation {
            let insu_mm = insulation_mm_of(&item, attrs);
            let keep = match spec.insulation_filter {
                InsulationFilter::Any => true,
                InsulationFilter::BareOnly => insu_mm <= 0.0,
                InsulationFilter::InsulatedOnly => insu_mm > 0.0,
            };
            if !keep {
                continue;
            }
            if spec.expand_by_insulation && insu_mm > 0.0 {
                item.aabb = expand(&item.aabb, insu_mm);
            }
        }
        filtered.push(item);
    }
    filtered
}

/// 一条源物项的未定稿违规：AABB 口径下不过阈值的目标候选（按实测升序）。缺省口径只留最近的
/// 一个；`precise=1` 且规则可复核时留下全部不过阈值的候选——精确复核清掉最近的巨盒后还要看
/// 下一个，免得巨盒误报把同一物项的真违规挤掉。
#[derive(Debug, Clone)]
struct Finding {
    source_refno: RefU64,
    source_noun: String,
    /// 源集按 `INSU` 外扩的厚度（mm）；规则不外扩或无隔热层时为 0。
    source_pad_mm: f32,
    /// 生效阈值（动态阈值规则已叠加基准值）。
    threshold_mm: f64,
    candidates: Vec<Candidate>,
}

#[derive(Debug, Clone)]
struct Candidate {
    refno: RefU64,
    noun: String,
    /// AABB 口径实测（mm）。
    measured: f32,
    /// 目标集按 `INSU` 外扩的厚度（mm）。
    pad_mm: f32,
    /// 同 PIPE / HVAC 属主下的两根不同 BRAN 且一侧为分支件（`precise=1` 时按精算距离 ≤1 mm 免报，#412）。
    same_owner_branch_junction: bool,
}

/// [`evaluate_raw`] 的产物：候选已圈定，复核、同对去重、排序、截断都在 [`finalize`]。
#[derive(Debug, Clone)]
struct RawRuleResult {
    rule: RuleSpec,
    source_items: usize,
    target_items: usize,
    findings: Vec<Finding>,
}

/// 定稿时为一条源物项挑出的违规。
struct Verdict<'a> {
    cand: &'a Candidate,
    measured: f32,
    accuracy: &'static str,
    exact_surface_mm: Option<f32>,
    witness: Option<precise::ExactWitness>,
}

impl<'a> Verdict<'a> {
    fn aabb(cand: &'a Candidate) -> Self {
        Self {
            cand,
            measured: cand.measured,
            accuracy: ACCURACY_AABB,
            exact_surface_mm: None,
            witness: None,
        }
    }
}

/// 规则能否用精确外表面距复核：阈值是「实测越大越合规」的下限，且度量恒不小于两物项的外表面
/// 最近距（AABB 盒距、竖向 / 定向 / 侧向净距都满足）——精确距过了阈值，原度量也一定过。
/// 斜上 / 斜下方取高差的两种 XY 外扩口径不满足（斜向物项的高差可以小于外表面距），不复核。
pub fn precise_refinable(rule: &RuleSpec) -> bool {
    matches!(
        rule.op,
        CmpOp::Gt | CmpOp::Gte | CmpOp::GteSourceAttrOrSpanPlus { .. }
    ) && !matches!(
        rule.measure,
        MeasureMode::VerticalAboveExpandedXY { .. } | MeasureMode::BelowExpandedXYNonElec { .. }
    )
}

/// 度量本身就是外表面最近距的口径：复核后直接报精确值。其余可复核口径（竖向 / 定向 / 侧向等）
/// 精确距只用来剔除误报，保留的违规仍报原度量。
fn measures_surface_distance(mode: MeasureMode, target_noun: &str) -> bool {
    match mode {
        MeasureMode::Surface3D
        | MeasureMode::AlongWallNonPenetrating
        | MeasureMode::Surface3DWithPairFilter(_)
        | MeasureMode::ParallelSurface3D { .. } => true,
        MeasureMode::WallOrUpperSlab { .. } => !FLOOR_NOUNS.contains(&target_noun),
        _ => false,
    }
}

/// 单条规则（AABB 口径）：源集逐个探针找最近目标，实测不过阈值即违规。
#[cfg(test)]
fn evaluate(
    rule: &'static RuleSpec,
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
) -> RuleResultJson {
    let equipment = if rule_needs_equipment(rule) {
        equipment_unions(entries, attrs)
    } else {
        HashMap::new()
    };
    finalize(
        evaluate_raw(rule, entries, tubes, &equipment, attrs, false),
        None,
    )
}

/// 圈定候选：源集逐个探针找目标，AABB 口径实测不过阈值的记成 [`Finding`]。`precise_mode` 且规则
/// 可复核时留下全部不过阈值的候选并读两侧隔热层外扩厚度，否则只留最近的一个（与缺省口径一致）。
fn evaluate_raw(
    rule: &RuleSpec,
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    equipment: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    precise_mode: bool,
) -> RawRuleResult {
    evaluate_raw_scoped(
        rule,
        entries,
        tubes,
        equipment,
        attrs,
        precise_mode,
        None,
        &ScopeNamingConfig::default(),
    )
}

const NEGATIVE_OPENING_NOUNS: &[&str] = &["NBOX", "NCYL", "NXTR"];

pub(crate) fn rules_need_negative_openings(rules: &[&'static RuleSpec]) -> bool {
    let contains_neg = |nouns: &[&str]| nouns.iter().any(|n| NEGATIVE_OPENING_NOUNS.contains(n));
    rules.iter().any(|rule| {
        contains_neg(rule.source.nouns)
            || matches!(rule.target, TargetSpec::Set(spec) if contains_neg(spec.nouns))
    })
}

fn evaluate_raw_scoped(
    rule: &RuleSpec,
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    equipment: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    precise_mode: bool,
    scope: Option<&SiteZoneScope>,
    scope_cfg: &ScopeNamingConfig,
) -> RawRuleResult {
    let all_source = collect_set_items(&rule.source, entries, tubes, equipment, attrs, scope_cfg);
    let target_items = match &rule.target {
        TargetSpec::Set(spec) => {
            collect_set_items(spec, entries, tubes, equipment, attrs, scope_cfg)
        }
        TargetSpec::SameAsSource => all_source.clone(),
        TargetSpec::AnyOther => {
            let mut all: Vec<Item> = entries
                .iter()
                .filter(|i| !NEGATIVE_OPENING_NOUNS.contains(&i.noun.as_str()))
                .cloned()
                .collect();
            all.extend(tubes.iter().map(|(&refno, &aabb)| Item {
                refno,
                noun: "TUBI".to_string(),
                aabb,
                bran_hint: Some(refno),
            }));
            all
        }
        TargetSpec::AnyOtherExcept(excluded) => {
            let mut all: Vec<Item> = entries
                .iter()
                .filter(|i| {
                    !NEGATIVE_OPENING_NOUNS.contains(&i.noun.as_str())
                        && !excluded.contains(&i.noun.as_str())
                })
                .cloned()
                .collect();
            if !excluded.contains(&"TUBI") {
                all.extend(tubes.iter().map(|(&refno, &aabb)| Item {
                    refno,
                    noun: "TUBI".to_string(),
                    aabb,
                    bran_hint: Some(refno),
                }));
            }
            all
        }
    };
    let source = match scope {
        Some(scope) => all_source
            .into_iter()
            .filter(|item| in_site_zone_scope(item.refno, scope, attrs))
            .collect(),
        None => all_source,
    };
    let target_len = target_items.len();
    if source.is_empty() {
        return RawRuleResult {
            rule: *rule,
            source_items: 0,
            target_items: target_len,
            findings: Vec::new(),
        };
    }
    let target_tree = AccelerationTree::load(
        target_items
            .iter()
            .map(|i| RStarBoundingBox {
                aabb: i.aabb,
                refno: i.refno,
                noun: i.noun.clone(),
            })
            .collect(),
    );
    let mut link_cache: HashMap<RefU64, [Option<String>; 2]> = HashMap::new();
    let mut owner_cache: HashMap<RefU64, Option<RefU64>> = HashMap::new();
    evaluate_pairs_with_caches(
        rule,
        &source,
        target_len,
        &target_tree,
        attrs,
        precise_mode,
        &mut link_cache,
        &mut owner_cache,
    )
}

#[allow(clippy::too_many_arguments)]
fn evaluate_pairs_with_caches(
    rule: &RuleSpec,
    source: &[Item],
    target_items_len: usize,
    target_tree: &AccelerationTree,
    attrs: &dyn ElementAttributes,
    precise_mode: bool,
    link_cache: &mut HashMap<RefU64, [Option<String>; 2]>,
    owner_cache: &mut HashMap<RefU64, Option<RefU64>>,
) -> RawRuleResult {
    let need_pads = precise_mode && precise_refinable(rule);
    let keep_all = rule.dedup_pairs || need_pads;
    let exclude_connected = rule.exclude_same_bran
        && matches!(
            rule.op,
            CmpOp::Gt | CmpOp::Gte | CmpOp::GteSourceAttrOrSpanPlus { .. }
        );
    let target_expands = match &rule.target {
        TargetSpec::Set(spec) => spec.expand_by_insulation,
        TargetSpec::SameAsSource => rule.source.expand_by_insulation,
        TargetSpec::AnyOther | TargetSpec::AnyOtherExcept(_) => false,
    };
    let mut findings: Vec<Finding> = Vec::new();
    for item in source {
        let effective_threshold = match rule.op {
            CmpOp::GteSourceAttrOrSpanPlus { attr } => {
                let depth = attr_f64_of(item, attr, attrs)
                    .or_else(|| {
                        (!attr.starts_with(':'))
                            .then(|| attr_f64_of(item, &format!(":{attr}"), attrs))
                            .flatten()
                    })
                    .or_else(|| {
                        (attr == "INSDEPTH")
                            .then(|| {
                                attr_f64_of(item, "L1", attrs)
                                    .or_else(|| attr_f64_of(item, ":L1", attrs))
                            })
                            .flatten()
                    })
                    .or_else(|| {
                        (attr == "DOORWIDTH")
                            .then(|| {
                                attr_f64_of(item, "DOOR_WIDTH", attrs)
                                    .or_else(|| attr_f64_of(item, ":DOOR_WIDTH", attrs))
                            })
                            .flatten()
                    })
                    .unwrap_or_else(|| {
                        let ext = item.aabb.extents();
                        if attr == "DOORWIDTH" {
                            ext.x.max(ext.y) as f64
                        } else {
                            ext.x.max(ext.y).max(ext.z) as f64
                        }
                    });
                depth + rule.threshold_mm
            }
            _ => rule.threshold_mm,
        };
        let item_dir = match rule.measure {
            MeasureMode::DirectedClearance {
                dir_attrs,
                default_dir,
            } => Some(resolve_item_direction(item, dir_attrs, default_dir, attrs)),
            _ => None,
        };
        // 严格大于（`Gt`）时探针外扩微量余量；`Lte` 规则外扩至至少 500 mm（避免超上限对象漏出探针）；
        // `OneOf` 离散值规则外扩 500 mm 以便捞出偏离目标。
        let threshold_f32 = effective_threshold as f32;
        let probe_r = match rule.op {
            CmpOp::Gt => threshold_f32 + 1.0e-3,
            CmpOp::Lte => threshold_f32 + 500.0,
            CmpOp::Range { max_mm, .. } => max_mm as f32 + 1.0e-3,
            CmpOp::OneOf { values_mm, .. } => {
                values_mm.iter().copied().fold(0.0f64, f64::max) as f32 + 500.0
            }
            CmpOp::OutsideForbiddenRange {
                max_exclusive_mm, ..
            } => max_exclusive_mm as f32,
            _ => threshold_f32,
        };
        let need_brans = rule.exclude_same_bran
            || matches!(
                rule.measure,
                MeasureMode::AlongWallNonPenetrating | MeasureMode::Surface3DWithPairFilter(_)
            );
        let source_bran = if need_brans {
            bran_of(item, attrs)
        } else {
            None
        };
        let probe = build_probe(&item.aabb, rule.measure, probe_r, item_dir);
        let mut nearest: Option<(f32, &RStarBoundingBox, bool)> = None;
        let mut failing: Vec<(f32, &RStarBoundingBox, bool)> = Vec::new();
        for cand in target_tree.locate_intersecting_bounds(&probe) {
            if cand.refno == item.refno || is_same_equipment_member(item, cand, attrs) {
                continue;
            }
            let target_bran = if need_brans {
                target_bran_of(cand, attrs)
            } else {
                None
            };
            // 同 BRAN 排除必须在挑最近目标之前做：相连的同管邻件间距为 0，
            // 若先挑最近再排除，会把远处但仍超阈值的跨 BRAN 真违规静默盖掉。
            if rule.exclude_same_bran && source_bran.is_some() && source_bran == target_bran {
                continue;
            }
            let Some(d) = measure_clearance(
                rule.measure,
                item.refno,
                source_bran,
                &item.aabb,
                cand.refno,
                target_bran,
                &cand.noun,
                &cand.aabb,
                item_dir,
                attrs,
            ) else {
                continue;
            };
            // 禁区开区间规则（如电气#B35：≤200 mm 视作同排并柜）须在挑最近目标之前过滤掉豁免项，
            // 否则紧贴的同排邻柜会掩盖 550 mm 外的独立机柜真违规。
            if let CmpOp::OutsideForbiddenRange {
                min_exclusive_mm, ..
            } = rule.op
                && (d as f64) <= min_exclusive_mm
            {
                continue;
            }
            // 头尾相连的两根管在接口处贴合：与同 BRAN 排除一样要在挑最近目标之前做；只查不过阈值的候选，
            // 过了阈值的成不了违规。
            if exclude_connected
                && !passes(rule.op, d, effective_threshold)
                && brans_linked(
                    item.refno,
                    source_bran,
                    cand.refno,
                    target_bran,
                    attrs,
                    link_cache,
                )
            {
                continue;
            }
            let same_owner_junction = exclude_connected
                && !passes(rule.op, d, effective_threshold)
                && is_same_owner_branch_fitting_pair(
                    &item.noun,
                    source_bran,
                    &cand.noun,
                    target_bran,
                    attrs,
                    owner_cache,
                );
            if same_owner_junction && !need_pads && d <= JUNCTION_TOUCH_MAX_MM {
                continue;
            }
            if keep_all {
                if !passes(rule.op, d, effective_threshold) {
                    failing.push((d, cand, same_owner_junction));
                }
            } else if nearest.map_or(true, |(best, _, _)| d < best) {
                nearest = Some((d, cand, same_owner_junction));
            }
        }
        let picked = if keep_all {
            // 稳定排序：并列时保持遍历序，最近的一个与缺省口径挑出的那个相同。
            failing.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            failing
        } else {
            match nearest {
                Some((measured, cand, junc)) if !passes(rule.op, measured, effective_threshold) => {
                    vec![(measured, cand, junc)]
                }
                _ => Vec::new(),
            }
        };
        if picked.is_empty() {
            continue;
        }
        let source_pad_mm = if need_pads && rule.source.expand_by_insulation {
            insulation_mm_of(item, attrs)
        } else {
            0.0
        };
        let candidates = picked
            .into_iter()
            .map(|(measured, cand, same_owner_branch_junction)| Candidate {
                refno: cand.refno,
                noun: cand.noun.clone(),
                measured,
                pad_mm: if need_pads && target_expands {
                    let target = Item {
                        refno: cand.refno,
                        noun: cand.noun.clone(),
                        aabb: cand.aabb,
                        bran_hint: (cand.noun == precise::TUBE_UNION_NOUN).then_some(cand.refno),
                    };
                    insulation_mm_of(&target, attrs)
                } else {
                    0.0
                },
                same_owner_branch_junction,
            })
            .collect();
        findings.push(Finding {
            source_refno: item.refno,
            source_noun: item.noun.clone(),
            source_pad_mm,
            threshold_mm: effective_threshold,
            candidates,
        });
    }
    RawRuleResult {
        rule: *rule,
        source_items: source.len(),
        target_items: target_items_len,
        findings,
    }
}

/// 单次规则批跑内的属性记忆包装器：把对底层 `ElementAttributes` 的重复点查收敛为最多一次，
/// 同时保持 `Send + Sync` 可安全跨 `spawn_blocking` 复用（例如 `copy_named_refnos` 二阶段直取缓存）。
pub(crate) struct MemoizedElementAttributes {
    inner: Arc<dyn ElementAttributes>,
    dbnum: dashmap::DashMap<RefU64, Option<u32>>,
    name: dashmap::DashMap<RefU64, Option<String>>,
    noun: dashmap::DashMap<RefU64, Option<String>>,
    branch_root: dashmap::DashMap<RefU64, Option<RefU64>>,
    unit_root: dashmap::DashMap<RefU64, Option<crate::fast_model::spatial_tree_view::UnitRoot>>,
    spec_value: dashmap::DashMap<RefU64, i64>,
    attr_str: dashmap::DashMap<(RefU64, String), Option<String>>,
    ancestor: dashmap::DashMap<(RefU64, String), Option<(RefU64, String)>>,
    owner: dashmap::DashMap<RefU64, Option<RefU64>>,
    children: dashmap::DashMap<RefU64, Vec<(RefU64, String)>>,
    ispe: dashmap::DashMap<(RefU64, i32, i32), Option<f32>>,
}

impl MemoizedElementAttributes {
    pub(crate) fn new(inner: Arc<dyn ElementAttributes>) -> Self {
        Self {
            inner,
            dbnum: dashmap::DashMap::new(),
            name: dashmap::DashMap::new(),
            noun: dashmap::DashMap::new(),
            branch_root: dashmap::DashMap::new(),
            unit_root: dashmap::DashMap::new(),
            spec_value: dashmap::DashMap::new(),
            attr_str: dashmap::DashMap::new(),
            ancestor: dashmap::DashMap::new(),
            owner: dashmap::DashMap::new(),
            children: dashmap::DashMap::new(),
            ispe: dashmap::DashMap::new(),
        }
    }
}

impl ElementAttributes for MemoizedElementAttributes {
    fn branch_root_of(&self, refno: RefU64) -> Option<RefU64> {
        if let Some(hit) = self.branch_root.get(&refno) {
            return *hit;
        }
        let val = self.inner.branch_root_of(refno);
        self.branch_root.insert(refno, val);
        val
    }

    fn dbnum_of(&self, refno: RefU64) -> Option<u32> {
        if let Some(hit) = self.dbnum.get(&refno) {
            return *hit;
        }
        let val = self.inner.dbnum_of(refno);
        self.dbnum.insert(refno, val);
        val
    }

    fn name_of(&self, refno: RefU64) -> Option<String> {
        if let Some(hit) = self.name.get(&refno) {
            return hit.clone();
        }
        let val = self.inner.name_of(refno);
        self.name.insert(refno, val.clone());
        val
    }

    fn spec_value_of(&self, refno: RefU64) -> i64 {
        if let Some(hit) = self.spec_value.get(&refno) {
            return *hit;
        }
        let val = self.inner.spec_value_of(refno);
        self.spec_value.insert(refno, val);
        val
    }

    fn unit_root_of(
        &self,
        refno: RefU64,
    ) -> Option<crate::fast_model::spatial_tree_view::UnitRoot> {
        if let Some(hit) = self.unit_root.get(&refno) {
            return hit.clone();
        }
        let val = self.inner.unit_root_of(refno);
        self.unit_root.insert(refno, val.clone());
        val
    }

    fn noun_of(&self, refno: RefU64) -> Option<String> {
        if let Some(hit) = self.noun.get(&refno) {
            return hit.clone();
        }
        let val = self.inner.noun_of(refno);
        self.noun.insert(refno, val.clone());
        val
    }

    fn attr_string_of(&self, refno: RefU64, key: &str) -> Option<String> {
        let lookup_key = (refno, key.to_string());
        if let Some(hit) = self.attr_str.get(&lookup_key) {
            return hit.clone();
        }
        let val = self.inner.attr_string_of(refno, key);
        self.attr_str.insert(lookup_key, val.clone());
        val
    }

    fn ancestor_of_noun(&self, refno: RefU64, noun: &str) -> Option<(RefU64, String)> {
        let lookup_key = (refno, noun.trim().to_ascii_uppercase());
        if let Some(hit) = self.ancestor.get(&lookup_key) {
            return hit.clone();
        }
        let val = self.inner.ancestor_of_noun(refno, &lookup_key.1);
        self.ancestor.insert(lookup_key, val.clone());
        val
    }

    fn owner_of(&self, refno: RefU64) -> Option<RefU64> {
        if let Some(hit) = self.owner.get(&refno) {
            return *hit;
        }
        let val = self.inner.owner_of(refno);
        self.owner.insert(refno, val);
        val
    }

    fn children_of(&self, parent: RefU64) -> Vec<(RefU64, String)> {
        if let Some(hit) = self.children.get(&parent) {
            return hit.clone();
        }
        let val = self.inner.children_of(parent);
        self.children.insert(parent, val.clone());
        val
    }

    fn resolve_ispe_mm(
        &self,
        ispe: RefU64,
        temp_c: Option<f64>,
        bore_mm: Option<f64>,
    ) -> Option<f32> {
        let t_key = temp_c.map(|t| (t * 10.0).round() as i32).unwrap_or(i32::MIN);
        let b_key = bore_mm.map(|b| (b * 10.0).round() as i32).unwrap_or(0);
        let key = (ispe, t_key, b_key);
        if let Some(hit) = self.ispe.get(&key) {
            return *hit;
        }
        let val = self.inner.resolve_ispe_mm(ispe, temp_c, bore_mm);
        self.ispe.insert(key, val);
        val
    }

    fn lineage_epoch(&self) -> u64 {
        self.inner.lineage_epoch()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, std::hash::Hash)]
struct SetSpecKey {
    nouns: &'static [&'static str],
    include_tube_union: bool,
    insulation_filter: InsulationFilter,
    expand_by_insulation: bool,
    name_predicate: NamePredicate,
    min_attr_bits: Option<(&'static str, u64)>,
}

impl SetSpecKey {
    fn of(spec: &SetSpec) -> Self {
        Self {
            nouns: spec.nouns,
            include_tube_union: spec.include_tube_union,
            insulation_filter: spec.insulation_filter,
            expand_by_insulation: spec.expand_by_insulation,
            name_predicate: spec.name_predicate,
            min_attr_bits: spec.min_attr_f64.map(|(k, v)| (k, v.to_bits())),
        }
    }
}

struct CachedSet {
    items: Arc<Vec<Item>>,
    tree: std::sync::OnceLock<Arc<AccelerationTree>>,
}

impl CachedSet {
    fn new(items: Vec<Item>) -> Self {
        Self {
            items: Arc::new(items),
            tree: std::sync::OnceLock::new(),
        }
    }

    fn tree(&self) -> Arc<AccelerationTree> {
        Arc::clone(self.tree.get_or_init(|| {
            Arc::new(AccelerationTree::load(
                self.items
                    .iter()
                    .map(|i| RStarBoundingBox {
                        aabb: i.aabb,
                        refno: i.refno,
                        noun: i.noun.clone(),
                    })
                    .collect(),
            ))
        }))
    }
}

struct ScopedPartition {
    entries: Vec<Item>,
    by_noun: HashMap<String, Vec<usize>>,
    tubes: HashMap<RefU64, Aabb>,
    equipment: HashMap<RefU64, Aabb>,
}

/// 批量规则评测缓存：按 `noun` 分桶避免每条规则全扫 37 万条目，跨规则共享相同 `SetSpec` 的物项集与 `R*` 树，
/// 并在传入 `?scope=SITE/ZONE` 时前置切出源分区、对空源规则跳过目标 `R*` 树构建。
struct BatchEvalCache<'a> {
    entries: &'a [Item],
    by_noun: HashMap<&'a str, Vec<usize>>,
    tubes: &'a HashMap<RefU64, Aabb>,
    equipment: &'a HashMap<RefU64, Aabb>,
    attrs: &'a dyn ElementAttributes,
    scope: Option<&'a SiteZoneScope>,
    scope_cfg: &'a ScopeNamingConfig,
    scope_memo: HashMap<RefU64, bool>,
    scoped_partition: Option<ScopedPartition>,
    full_sets: HashMap<SetSpecKey, CachedSet>,
    scoped_sets: HashMap<SetSpecKey, Arc<Vec<Item>>>,
    any_other: Option<CachedSet>,
    any_other_except: HashMap<&'static [&'static str], CachedSet>,
    link_cache: HashMap<RefU64, [Option<String>; 2]>,
    owner_cache: HashMap<RefU64, Option<RefU64>>,
}

impl<'a> BatchEvalCache<'a> {
    fn new(
        entries: &'a [Item],
        tubes: &'a HashMap<RefU64, Aabb>,
        equipment: &'a HashMap<RefU64, Aabb>,
        attrs: &'a dyn ElementAttributes,
        scope: Option<&'a SiteZoneScope>,
        scope_cfg: &'a ScopeNamingConfig,
    ) -> Self {
        let mut by_noun: HashMap<&'a str, Vec<usize>> = HashMap::new();
        for (idx, item) in entries.iter().enumerate() {
            by_noun.entry(item.noun.as_str()).or_default().push(idx);
        }
        Self {
            entries,
            by_noun,
            tubes,
            equipment,
            attrs,
            scope,
            scope_cfg,
            scope_memo: HashMap::new(),
            scoped_partition: None,
            full_sets: HashMap::new(),
            scoped_sets: HashMap::new(),
            any_other: None,
            any_other_except: HashMap::new(),
            link_cache: HashMap::new(),
            owner_cache: HashMap::new(),
        }
    }

    fn is_in_scope(&mut self, refno: RefU64) -> bool {
        let Some(scope) = self.scope else {
            return true;
        };
        if let Some(&hit) = self.scope_memo.get(&refno) {
            return hit;
        }
        let val = in_site_zone_scope(refno, scope, self.attrs);
        self.scope_memo.insert(refno, val);
        val
    }

    fn ensure_scoped_partition(&mut self) {
        if self.scoped_partition.is_some() || self.scope.is_none() {
            return;
        }
        let mut s_entries = Vec::new();
        let mut s_by_noun: HashMap<String, Vec<usize>> = HashMap::new();
        for item in self.entries {
            if self.is_in_scope(item.refno) {
                let idx = s_entries.len();
                s_by_noun.entry(item.noun.clone()).or_default().push(idx);
                s_entries.push(item.clone());
            }
        }
        let mut s_tubes = HashMap::new();
        for (&refno, &aabb) in self.tubes {
            if self.is_in_scope(refno) {
                s_tubes.insert(refno, aabb);
            }
        }
        let mut s_equip = HashMap::new();
        for (&refno, &aabb) in self.equipment {
            if self.is_in_scope(refno) {
                s_equip.insert(refno, aabb);
            }
        }
        self.scoped_partition = Some(ScopedPartition {
            entries: s_entries,
            by_noun: s_by_noun,
            tubes: s_tubes,
            equipment: s_equip,
        });
    }

    fn collect_from_full_buckets(&self, spec: &SetSpec) -> Vec<Item> {
        let base_items = select_items_by_nouns(self.entries, &self.by_noun, spec.nouns);
        finalize_collected_set_items(
            spec,
            base_items,
            self.tubes,
            self.equipment,
            self.attrs,
            self.scope_cfg,
        )
    }

    fn ensure_full_set(&mut self, spec: &SetSpec) -> SetSpecKey {
        let key = SetSpecKey::of(spec);
        if !self.full_sets.contains_key(&key) {
            let items = self.collect_from_full_buckets(spec);
            self.full_sets.insert(key, CachedSet::new(items));
        }
        key
    }

    fn get_source_items(&mut self, rule: &RuleSpec) -> Arc<Vec<Item>> {
        let key = SetSpecKey::of(&rule.source);
        if self.scope.is_none() {
            self.ensure_full_set(&rule.source);
            return Arc::clone(&self.full_sets[&key].items);
        }
        if let Some(hit) = self.scoped_sets.get(&key) {
            return Arc::clone(hit);
        }
        let scoped_vec = if matches!(rule.target, TargetSpec::SameAsSource)
            || self.full_sets.contains_key(&key)
        {
            self.ensure_full_set(&rule.source);
            let all = Arc::clone(&self.full_sets[&key].items);
            all.iter()
                .filter(|item| self.is_in_scope(item.refno))
                .cloned()
                .collect()
        } else {
            self.ensure_scoped_partition();
            let part = self.scoped_partition.as_ref().expect("scoped_partition initialized");
            let base_items = select_scoped_items_by_nouns(&part.entries, &part.by_noun, rule.source.nouns);
            finalize_collected_set_items(
                &rule.source,
                base_items,
                &part.tubes,
                &part.equipment,
                self.attrs,
                self.scope_cfg,
            )
        };
        let arc = Arc::new(scoped_vec);
        self.scoped_sets.insert(key, Arc::clone(&arc));
        arc
    }

    fn get_target_len_and_tree(&mut self, rule: &RuleSpec, need_tree: bool) -> (usize, Option<Arc<AccelerationTree>>) {
        match &rule.target {
            TargetSpec::Set(spec) => {
                let key = self.ensure_full_set(spec);
                let cached = &self.full_sets[&key];
                let tree = need_tree.then(|| cached.tree());
                (cached.items.len(), tree)
            }
            TargetSpec::SameAsSource => {
                let key = self.ensure_full_set(&rule.source);
                let cached = &self.full_sets[&key];
                let tree = need_tree.then(|| cached.tree());
                (cached.items.len(), tree)
            }
            TargetSpec::AnyOther => {
                if self.any_other.is_none() {
                    let mut all: Vec<Item> = self
                        .entries
                        .iter()
                        .filter(|i| !NEGATIVE_OPENING_NOUNS.contains(&i.noun.as_str()))
                        .cloned()
                        .collect();
                    all.extend(self.tubes.iter().map(|(&refno, &aabb)| Item {
                        refno,
                        noun: "TUBI".to_string(),
                        aabb,
                        bran_hint: Some(refno),
                    }));
                    self.any_other = Some(CachedSet::new(all));
                }
                let cached = self.any_other.as_ref().expect("any_other initialized");
                let tree = need_tree.then(|| cached.tree());
                (cached.items.len(), tree)
            }
            TargetSpec::AnyOtherExcept(excluded) => {
                if !self.any_other_except.contains_key(excluded) {
                    let mut all: Vec<Item> = self
                        .entries
                        .iter()
                        .filter(|i| {
                            !NEGATIVE_OPENING_NOUNS.contains(&i.noun.as_str())
                                && !excluded.contains(&i.noun.as_str())
                        })
                        .cloned()
                        .collect();
                    if !excluded.contains(&"TUBI") {
                        all.extend(self.tubes.iter().map(|(&refno, &aabb)| Item {
                            refno,
                            noun: "TUBI".to_string(),
                            aabb,
                            bran_hint: Some(refno),
                        }));
                    }
                    self.any_other_except.insert(*excluded, CachedSet::new(all));
                }
                let cached = &self.any_other_except[excluded];
                let tree = need_tree.then(|| cached.tree());
                (cached.items.len(), tree)
            }
        }
    }

    fn evaluate_rule(&mut self, rule: &RuleSpec, precise_mode: bool) -> RawRuleResult {
        self.evaluate_rule_with_source_filter(rule, precise_mode, None)
    }

    fn evaluate_rule_with_source_filter(
        &mut self,
        rule: &RuleSpec,
        precise_mode: bool,
        source_filter: Option<&HashSet<RefU64>>,
    ) -> RawRuleResult {
        let source = self.get_source_items(rule);
        let filtered_owned: Vec<Item>;
        let source_slice: &[Item] = match source_filter {
            Some(dirty) if rule_supports_dirty_cone_filter(rule) => {
                filtered_owned = source
                    .iter()
                    .filter(|item| dirty.contains(&item.refno))
                    .cloned()
                    .collect();
                &filtered_owned
            }
            _ => &source,
        };
        let (target_len, maybe_tree) = self.get_target_len_and_tree(rule, !source_slice.is_empty());
        let Some(target_tree) = maybe_tree else {
            return RawRuleResult {
                rule: *rule,
                source_items: 0,
                target_items: target_len,
                findings: Vec::new(),
            };
        };
        evaluate_pairs_with_caches(
            rule,
            source_slice,
            target_len,
            &target_tree,
            self.attrs,
            precise_mode,
            &mut self.link_cache,
            &mut self.owner_cache,
        )
    }
}

/// 在给定内存空间快照上执行指定空间规则（供 `delta.rs` 单测与等价对拍共用真实 `BatchEvalCache` 路径）。
#[cfg(test)]
pub(crate) fn evaluate_spatial_snapshot_for_test(
    rules: &[&'static RuleSpec],
    entries: &[Item],
    tubes: &HashMap<RefU64, Aabb>,
    attrs: &dyn ElementAttributes,
    scope: Option<&SiteZoneScope>,
    threshold_overrides: &std::collections::BTreeMap<String, f64>,
    source_filter: Option<&HashSet<RefU64>>,
) -> Vec<RuleResultJson> {
    let equipment = if rules.iter().any(|rule| rule_needs_equipment(rule)) {
        equipment_unions(entries, attrs)
    } else {
        HashMap::new()
    };
    let scope_cfg = ScopeNamingConfig::default();
    let mut batch_cache = BatchEvalCache::new(entries, tubes, &equipment, attrs, scope, &scope_cfg);
    rules
        .iter()
        .map(|rule| {
            let mut effective = **rule;
            if let Some(&ov) = threshold_overrides.get(rule.id) {
                effective.threshold_mm = ov;
            }
            let raw = batch_cache.evaluate_rule_with_source_filter(&effective, false, source_filter);
            finalize(raw, None)
        })
        .collect()
}

fn select_items_by_nouns<'a>(
    entries: &'a [Item],
    by_noun: &HashMap<&'a str, Vec<usize>>,
    nouns: &[&str],
) -> Vec<Item> {
    if nouns.is_empty() {
        return Vec::new();
    }
    if nouns.len() == 1 {
        return by_noun
            .get(nouns[0])
            .map(|idxs| idxs.iter().map(|&idx| entries[idx].clone()).collect())
            .unwrap_or_default();
    }
    let mut idxs: Vec<usize> = nouns
        .iter()
        .filter_map(|n| by_noun.get(n))
        .flat_map(|v| v.iter().copied())
        .collect();
    idxs.sort_unstable();
    idxs.dedup();
    idxs.into_iter().map(|idx| entries[idx].clone()).collect()
}

fn select_scoped_items_by_nouns(
    entries: &[Item],
    by_noun: &HashMap<String, Vec<usize>>,
    nouns: &[&str],
) -> Vec<Item> {
    if nouns.is_empty() {
        return Vec::new();
    }
    if nouns.len() == 1 {
        return by_noun
            .get(nouns[0])
            .map(|idxs| idxs.iter().map(|&idx| entries[idx].clone()).collect())
            .unwrap_or_default();
    }
    let mut idxs: Vec<usize> = nouns
        .iter()
        .filter_map(|n| by_noun.get(*n))
        .flat_map(|v| v.iter().copied())
        .collect();
    idxs.sort_unstable();
    idxs.dedup();
    idxs.into_iter().map(|idx| entries[idx].clone()).collect()
}

/// 定稿：可选的精确复核 → 同对去重（顺延检查同一源剩余违规候选，不吞次近真违规）→ 按实测升序 → 截断。
/// `exact` 为 None 即缺省 AABB 口径。
fn finalize(raw: RawRuleResult, exact: Option<&precise::ExactMap>) -> RuleResultJson {
    let rule = &raw.rule;
    let refine = exact.filter(|_| precise_refinable(rule));
    let mut stats = exact.map(|_| PreciseStatsJson {
        refinable: refine.is_some(),
        aabb_findings: raw.findings.len(),
        ..PreciseStatsJson::default()
    });
    let mut violations: Vec<ViolationJson> = Vec::new();
    let mut seen_pairs: HashSet<(RefU64, RefU64)> = HashSet::new();
    for finding in &raw.findings {
        let surviving = match (refine, stats.as_mut()) {
            (Some(map), Some(stats)) => refine_finding_candidates(rule, finding, map, stats),
            _ => finding.candidates.iter().map(Verdict::aabb).collect(),
        };
        if surviving.is_empty() {
            continue;
        }
        let chosen = if rule.dedup_pairs {
            let mut picked: Option<Verdict<'_>> = None;
            for verdict in surviving {
                let pair = if finding.source_refno < verdict.cand.refno {
                    (finding.source_refno, verdict.cand.refno)
                } else {
                    (verdict.cand.refno, finding.source_refno)
                };
                if seen_pairs.insert(pair) {
                    picked = Some(verdict);
                    break;
                }
            }
            if picked.is_none()
                && let Some(stats) = stats.as_mut()
            {
                stats.dedup_merged += 1;
            }
            picked
        } else {
            surviving.into_iter().next()
        };
        let Some(verdict) = chosen else {
            continue;
        };
        let target = verdict.cand;
        violations.push(ViolationJson {
            source: ItemJson {
                refno: finding.source_refno,
                noun: finding.source_noun.clone(),
            },
            target: ItemJson {
                refno: target.refno,
                noun: target.noun.clone(),
            },
            measured_mm: verdict.measured,
            threshold_mm: finding.threshold_mm,
            margin_mm: margin_for(rule.op, verdict.measured, finding.threshold_mm),
            highlight_refnos: vec![
                finding.source_refno.to_pdms_str(),
                target.refno.to_pdms_str(),
            ],
            accuracy: verdict.accuracy,
            exact_surface_mm: verdict.exact_surface_mm,
            witness: verdict.witness.map(Into::into),
            copy_named: false,
        });
    }
    violations.sort_by(|a, b| {
        a.measured_mm
            .partial_cmp(&b.measured_mm)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let violation_total = violations.len();
    if let Some(stats) = stats.as_mut() {
        stats.kept = violation_total;
    }
    let truncated = violation_total > MAX_VIOLATIONS_PER_RULE;
    violations.truncate(MAX_VIOLATIONS_PER_RULE);
    RuleResultJson {
        id: rule.id,
        issue: rule.issue,
        discipline: rule.discipline,
        title: rule.title,
        requirement: rule.requirement,
        unit: UNIT,
        source_items: raw.source_items,
        target_items: raw.target_items,
        violation_total,
        violations,
        truncated,
        precise: stats,
        relation: rule_relation_of(rule.id),
    }
}

/// 逐个候选看精确结论，返回全部仍不过阈值的候选（按实测距离升序）；全部过了阈值则记 `cleared` 并返回空。
/// 缺网格或超上限未算的候选按 AABB 口径保留：不确定就不剔。
fn refine_finding_candidates<'a>(
    rule: &RuleSpec,
    finding: &'a Finding,
    exact: &precise::ExactMap,
    stats: &mut PreciseStatsJson,
) -> Vec<Verdict<'a>> {
    let source = precise::Side::of(finding.source_refno, &finding.source_noun);
    let mut kept: Vec<Verdict<'a>> = Vec::new();
    for cand in &finding.candidates {
        stats.candidates += 1;
        let target = precise::Side::of(cand.refno, &cand.noun);
        let outcome = precise::lookup(exact, source, target)
            .unwrap_or(precise::ExactOutcome::Unavailable);
        let verdict = match outcome {
            precise::ExactOutcome::Unavailable => {
                stats.unavailable += 1;
                if cand.same_owner_branch_junction && cand.measured <= JUNCTION_TOUCH_MAX_MM {
                    None
                } else {
                    Some(Verdict::aabb(cand))
                }
            }
            precise::ExactOutcome::Capped => {
                stats.capped += 1;
                if cand.same_owner_branch_junction && cand.measured <= JUNCTION_TOUCH_MAX_MM {
                    None
                } else {
                    Some(Verdict::aabb(cand))
                }
            }
            precise::ExactOutcome::Beyond(_) => {
                stats.exact += 1;
                None
            }
            precise::ExactOutcome::Distance(hit) => {
                stats.exact += 1;
                let distance = hit.distance_mm;
                let clearance = (distance - finding.source_pad_mm - cand.pad_mm).max(0.0);
                if cand.same_owner_branch_junction && distance <= JUNCTION_TOUCH_MAX_MM {
                    None
                } else if passes(rule.op, clearance, finding.threshold_mm) {
                    None
                } else if measures_surface_distance(rule.measure, &cand.noun) {
                    Some(Verdict {
                        cand,
                        measured: clearance,
                        accuracy: ACCURACY_EXACT_SURFACE,
                        exact_surface_mm: Some(distance),
                        witness: hit.witness,
                    })
                } else {
                    Some(Verdict {
                        exact_surface_mm: Some(distance),
                        ..Verdict::aabb(cand)
                    })
                }
            }
        };
        if let Some(verdict) = verdict {
            kept.push(verdict);
        }
    }
    if kept.is_empty() {
        stats.cleared += 1;
    } else {
        kept.sort_by(|a, b| {
            a.measured
                .partial_cmp(&b.measured)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    kept
}

/// E3D 复制元素时给的缺省名：`Copy-of-…` 或 `Copy-(n)-of-…`（名前可带 `/`）。
fn is_copy_name(name: &str) -> bool {
    let Some(rest) = name.trim_start_matches('/').strip_prefix("Copy-") else {
        return false;
    };
    if rest.starts_with("of-") {
        return true;
    }
    rest.strip_prefix('(')
        .and_then(|r| r.split_once(")-of-"))
        .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// 元素自身、所在 BRAN 或所在 PIPE 的名字是复制名的那些 refno。
fn copy_named_refnos(refnos: &[RefU64], attrs: &dyn ElementAttributes) -> HashSet<RefU64> {
    refnos
        .iter()
        .copied()
        .filter(|&refno| {
            attrs.name_of(refno).is_some_and(|name| is_copy_name(&name))
                || ["BRAN", "PIPE"].iter().any(|noun| {
                    attrs
                        .ancestor_of_noun(refno, noun)
                        .is_some_and(|(_, name)| is_copy_name(&name))
                })
        })
        .collect()
}

fn tag_copy_named(results: &mut [RuleResultJson], copies: &HashSet<RefU64>) {
    for violation in results.iter_mut().flat_map(|r| r.violations.iter_mut()) {
        violation.copy_named =
            copies.contains(&violation.source.refno) || copies.contains(&violation.target.refno);
    }
}

/// `run` 的可选项。
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// 对可复核的净距类规则做精确外表面距复核（见 [`precise`]）。
    pub precise: bool,
    /// 可选的 `SITE` / `ZONE` 范围 refno 列表：仅收窄源物项，目标集保持全量（#420）。
    pub scope: Option<Vec<RefU64>>,
    /// 项目级规则包覆盖阈值（`rule_id -> threshold_mm`，#513 M2-3）。
    pub threshold_overrides: std::collections::BTreeMap<String, f64>,
    /// 增量重算脏源白名单：仅对单调净距规则收窄源物项，目标集保留全量以保证与全量 100% 等价（#513 M3-2）。
    pub source_filter: Option<Arc<HashSet<RefU64>>>,
}

/// 采集墙/板构件名下的负几何孔洞（`NBOX` / `NCYL` / `NXTR`，#428）。
/// `GLOBAL_AABB_TREE` 只收录正实体构件，孔洞类规则通过本入口补齐负几何的世界包围盒。
pub(crate) async fn load_negative_openings(
    attrs: Arc<dyn ElementAttributes>,
) -> Arc<Vec<(RefU64, String, Aabb)>> {
    const HOST_NOUNS: &[&str] = &[
        "FLOOR", "CFLOOR", "WALL", "GWALL", "CWALL", "STWALL", "PANE", "PFIT", "FIXING", "FITT",
        "SBFI",
    ];
    let mut hosts: Vec<(RefU64, Aabb)> = {
        let tree = GLOBAL_AABB_TREE.read().await;
        if !spatial_state::current_state().is_ready() {
            return Arc::new(Vec::new());
        }
        let probe = Aabb::new(
            Point::new(-WORLD_EXTENT, -WORLD_EXTENT, -WORLD_EXTENT),
            Point::new(WORLD_EXTENT, WORLD_EXTENT, WORLD_EXTENT),
        );
        tree.locate_intersecting_bounds(&probe)
            .filter(|e| HOST_NOUNS.contains(&e.noun.as_str()))
            .map(|e| (e.refno, e.aabb))
            .collect()
    };
    if hosts.is_empty() {
        return Arc::new(Vec::new());
    }
    hosts.sort_unstable_by_key(|(r, _)| *r);
    let epoch = attrs.lineage_epoch();
    let hosts_hash = if epoch != 0 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for (refno, aabb) in &hosts {
            refno.hash(&mut hasher);
            for c in aabb.mins.coords.iter().chain(aabb.maxs.coords.iter()) {
                c.to_bits().hash(&mut hasher);
            }
        }
        Some(hasher.finish())
    } else {
        None
    };
    static NEG_MEMO: std::sync::OnceLock<
        std::sync::RwLock<Vec<(u64, u64, Arc<Vec<(RefU64, String, Aabb)>>)>>,
    > = std::sync::OnceLock::new();
    if let Some(h) = hosts_hash {
        let lock = NEG_MEMO.get_or_init(|| std::sync::RwLock::new(Vec::new()));
        if let Ok(guard) = lock.read()
            && let Some((_, _, cached)) = guard.iter().find(|(e, hh, _)| *e == epoch && *hh == h)
        {
            return Arc::clone(cached);
        }
    }

    let Ok(svc) = crate::fast_model::e3d_model_service::E3dModelService::from_current().await
    else {
        return Arc::new(Vec::new());
    };

    let computed = tokio::task::spawn_blocking(move || -> Option<Vec<(RefU64, String, Aabb)>> {
        const NEG_NOUNS: &[&str] = &["NBOX", "NCYL", "NXTR"];
        const SUB_CONTAINERS: &[&str] = &[
            "SBFI", "CMPF", "TMPL", "PFIT", "FIXING", "FITT", "FLOOR", "CFLOOR",
        ];
        let mut neg_targets: Vec<(RefU64, String, Aabb)> = Vec::new();
        let mut seen: HashSet<RefU64> = HashSet::new();
        for (host, host_aabb) in hosts {
            for (child_ref, child_noun) in attrs.children_of(host) {
                if NEG_NOUNS.contains(&child_noun.as_str()) {
                    if seen.insert(child_ref) {
                        neg_targets.push((child_ref, child_noun, host_aabb));
                    }
                } else if SUB_CONTAINERS.contains(&child_noun.as_str()) {
                    for (sub_ref, sub_noun) in attrs.children_of(child_ref) {
                        if NEG_NOUNS.contains(&sub_noun.as_str()) && seen.insert(sub_ref) {
                            neg_targets.push((sub_ref, sub_noun, host_aabb));
                        }
                    }
                }
            }
        }
        if neg_targets.is_empty() {
            return Some(Vec::new());
        }
        let Some(first_dbnum) = neg_targets.iter().find_map(|(r, _, _)| attrs.dbnum_of(*r)) else {
            return Some(Vec::new());
        };
        let Ok(set) = svc.build_set(first_dbnum, None) else {
            return None;
        };
        let mut out = Vec::with_capacity(neg_targets.len());
        for (refno, noun, host_aabb) in neg_targets {
            let r = e3d_io::refno::RefNo::new(refno.get_0(), refno.get_1());
            let el = set.element(r);
            let Some((lmin, lmax)) = negative_local_bounds(&el, &noun) else {
                continue;
            };
            let Ok(world) = e3d_model::transform::world_matrix(&el) else {
                continue;
            };
            if let Some(raw_aabb) = transform_local_bounds(&world, lmin, lmax)
                && let Some(clipped) = clip_negative_to_host(&raw_aabb, &host_aabb)
            {
                out.push((refno, noun, clipped));
            }
        }
        Some(out)
    })
    .await
    .ok()
    .flatten();

    let Some(computed) = computed else {
        return Arc::new(Vec::new());
    };
    let arc = Arc::new(computed);
    if let Some(h) = hosts_hash {
        let lock = NEG_MEMO.get_or_init(|| std::sync::RwLock::new(Vec::new()));
        if let Ok(mut guard) = lock.write() {
            guard.retain(|(e, hh, _)| !(*e == epoch && *hh == h));
            if guard.len() >= 4 {
                guard.remove(0);
            }
            guard.push((epoch, h, Arc::clone(&arc)));
        }
    }
    arc
}

fn negative_local_bounds(
    el: &e3d_io::db_element::DbElement,
    noun: &str,
) -> Option<([f64; 3], [f64; 3])> {
    // 排除建筑级大尺度布尔挖空（如直径 33m 的安全壳环形楼板掏空 NCYL），并对超长冲孔高度做有限截断后再与宿主相交裁剪。
    const MAX_OPENING_SPAN_MM: f64 = 8000.0;
    const MAX_CYL_DIAM_MM: f64 = 6000.0;
    const MAX_PUNCH_DEPTH_MM: f64 = 20000.0;
    match noun {
        "NBOX" => {
            let x = el.get_double("XLEN").ok().flatten()?;
            let y = el.get_double("YLEN").ok().flatten()?;
            let z = el.get_double("ZLEN").ok().flatten()?;
            if !(x > 0.0 && y > 0.0 && z > 0.0 && x.min(y).min(z) <= MAX_OPENING_SPAN_MM)
                || (x > MAX_OPENING_SPAN_MM && y > MAX_OPENING_SPAN_MM)
            {
                return None;
            }
            let xc = x.min(MAX_PUNCH_DEPTH_MM);
            let yc = y.min(MAX_PUNCH_DEPTH_MM);
            let zc = z.min(MAX_PUNCH_DEPTH_MM);
            Some(([-0.5 * xc, -0.5 * yc, -0.5 * zc], [0.5 * xc, 0.5 * yc, 0.5 * zc]))
        }
        "NCYL" => {
            let d = el.get_double("DIAM").ok().flatten()?;
            let h = el.get_double("HEIG").ok().flatten()?.abs();
            if !(d > 0.0 && d <= MAX_CYL_DIAM_MM && h > 0.0) {
                return None;
            }
            let hc = h.min(MAX_PUNCH_DEPTH_MM);
            Some(([-0.5 * d, -0.5 * d, -0.5 * hc], [0.5 * d, 0.5 * d, 0.5 * hc]))
        }
        "NXTR" => {
            let h = el.get_double("HEIG").ok().flatten()?;
            if h.abs() <= 0.0 {
                return None;
            }
            let mut min_x = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            if let Ok(loops) = el.members() {
                for lp in loops {
                    if let Ok(verts) = lp.members() {
                        for vert in verts {
                            if let Ok(Some([vx, vy, _])) = vert.get_position("POS") {
                                min_x = min_x.min(vx);
                                max_x = max_x.max(vx);
                                min_y = min_y.min(vy);
                                max_y = max_y.max(vy);
                            }
                        }
                    }
                }
            }
            let hc = h.clamp(-MAX_PUNCH_DEPTH_MM, MAX_PUNCH_DEPTH_MM);
            (min_x.is_finite()
                && max_x > min_x
                && max_y > min_y
                && (max_x - min_x) <= MAX_OPENING_SPAN_MM
                && (max_y - min_y) <= MAX_OPENING_SPAN_MM)
                .then_some(([min_x, min_y, 0.0f64.min(hc)], [max_x, max_y, 0.0f64.max(hc)]))
        }
        _ => None,
    }
}

fn clip_negative_to_host(neg: &Aabb, host: &Aabb) -> Option<Aabb> {
    let mins = Point::new(
        neg.mins.x.max(host.mins.x),
        neg.mins.y.max(host.mins.y),
        neg.mins.z.max(host.mins.z),
    );
    let maxs = Point::new(
        neg.maxs.x.min(host.maxs.x),
        neg.maxs.y.min(host.maxs.y),
        neg.maxs.z.min(host.maxs.z),
    );
    (mins.x <= maxs.x && mins.y <= maxs.y && mins.z <= maxs.z).then(|| Aabb::new(mins, maxs))
}

fn transform_local_bounds(
    world: &glam::DMat4,
    lmin: [f64; 3],
    lmax: [f64; 3],
) -> Option<Aabb> {
    let mut mins = [f32::INFINITY; 3];
    let mut maxs = [f32::NEG_INFINITY; 3];
    for &x in &[lmin[0], lmax[0]] {
        for &y in &[lmin[1], lmax[1]] {
            for &z in &[lmin[2], lmax[2]] {
                let p = world.transform_point3(glam::DVec3::new(x, y, z));
                if !p.is_finite() {
                    return None;
                }
                mins[0] = mins[0].min(p.x as f32);
                mins[1] = mins[1].min(p.y as f32);
                mins[2] = mins[2].min(p.z as f32);
                maxs[0] = maxs[0].max(p.x as f32);
                maxs[1] = maxs[1].max(p.y as f32);
                maxs[2] = maxs[2].max(p.z as f32);
            }
        }
    }
    Some(Aabb::new(mins.into(), maxs.into()))
}

/// 全量跑规则（AABB 口径），即 [`run_with`] 的缺省选项。
pub async fn run(ids: Option<Vec<String>>, attrs: Arc<dyn ElementAttributes>) -> RuleCheckResponse {
    run_with(ids, attrs, RunOptions::default()).await
}

/// 单次空间校验/增量重算共享的不可变空间快照（避免脏锥扩圈与规则评测之间发生 TOCTOU 快照分裂或重复读树/读管身库）。
pub(crate) struct SpatialSnapshot {
    pub(crate) entries: Vec<Item>,
    pub(crate) tubes: HashMap<RefU64, Aabb>,
    pub(crate) equipment: HashMap<RefU64, Aabb>,
    pub(crate) tree_state: String,
    pub(crate) ready: bool,
    pub(crate) warnings: Vec<String>,
    pub(crate) tube_read_failed: bool,
}

/// 读取一次完整的空间快照（`GLOBAL_AABB_TREE` + 负几何孔洞 + 隐式管身并集盒 + 设备并集盒）。
pub(crate) async fn load_spatial_snapshot(
    rules: &[&'static RuleSpec],
    attrs: Arc<dyn ElementAttributes>,
    load_all_nouns: bool,
) -> Arc<SpatialSnapshot> {
    let mut warnings = Vec::new();
    let wanted_nouns = if load_all_nouns { None } else { all_nouns(rules) };
    let (mut entries, tree_state, ready) = {
        let tree = GLOBAL_AABB_TREE.read().await;
        let state = spatial_state::current_state();
        let entries = if state.is_ready() {
            collect_tree_entries(&tree, wanted_nouns.as_ref())
        } else {
            Vec::new()
        };
        (entries, format!("{state:?}"), state.is_ready())
    };
    if !ready {
        warnings.push(format!("空间树未就绪（{tree_state}），结果为空"));
    } else if rules_need_negative_openings(rules) {
        let existing: HashSet<RefU64> = entries.iter().map(|e| e.refno).collect();
        let neg_openings = load_negative_openings(Arc::clone(&attrs)).await;
        for (refno, noun, aabb) in neg_openings.iter() {
            if !existing.contains(refno)
                && wanted_nouns.as_ref().is_none_or(|set| set.contains(noun))
            {
                entries.push(Item {
                    refno: *refno,
                    noun: noun.clone(),
                    aabb: *aabb,
                    bran_hint: None,
                });
            }
        }
    }

    let need_tube = load_all_nouns
        || rules.iter().any(|r| {
            r.source.include_tube_union
                || matches!(r.target, TargetSpec::Set(spec) if spec.include_tube_union)
                || matches!(
                    r.target,
                    TargetSpec::AnyOther | TargetSpec::AnyOtherExcept(_)
                )
        });
    let mut tube_read_failed = false;
    let tubes = if need_tube {
        match spatial_tube_index::read_from(&SUL_DB).await {
            Ok(map) => map,
            Err(error) => {
                tube_read_failed = true;
                warnings.push(format!("隐式管身索引读取失败，管身口径缺省: {error}"));
                HashMap::new()
            }
        }
    } else {
        HashMap::new()
    };

    let need_equipment = load_all_nouns || rules.iter().any(|rule| rule_needs_equipment(rule));
    let (entries, equipment) = if need_equipment && !entries.is_empty() {
        let eq_attrs = Arc::clone(&attrs);
        tokio::task::spawn_blocking(move || {
            let eq = equipment_unions(&entries, eq_attrs.as_ref());
            (entries, eq)
        })
        .await
        .unwrap_or_else(|_| (Vec::new(), HashMap::new()))
    } else {
        (entries, HashMap::new())
    };

    Arc::new(SpatialSnapshot {
        entries,
        tubes,
        equipment,
        tree_state,
        ready,
        warnings,
        tube_read_failed,
    })
}

/// 全量跑规则。`ids` 为 None/空时跑全部内置规则；未知 id 进 `warnings`。
/// 树未 Ready 时结果为空（`tree_state` 与 `warnings` 说明），由上层决定要不要重试。
/// `options.precise` 时 AABB 口径不过阈值的候选再读库、读盘按真实网格复核（[`precise`]）。
pub async fn run_with(
    ids: Option<Vec<String>>,
    attrs: Arc<dyn ElementAttributes>,
    options: RunOptions,
) -> RuleCheckResponse {
    let (rules, warnings) = {
        let (rules, unknown) = select_rules(ids.as_deref());
        let warnings: Vec<String> = unknown
            .iter()
            .map(|id| format!("未知规则 id: {id}"))
            .collect();
        (rules, warnings)
    };
    let memo_attrs: Arc<dyn ElementAttributes> = Arc::new(MemoizedElementAttributes::new(attrs));
    let snapshot = load_spatial_snapshot(&rules, Arc::clone(&memo_attrs), false).await;
    run_with_snapshot(rules, warnings, snapshot, memo_attrs, options).await
}

/// 在已冻结的 [`SpatialSnapshot`] 上执行空间规则（供增量脏锥评测与全量回退共用同一快照，杜绝 TOCTOU 与重复读树）。
pub(crate) async fn run_with_snapshot(
    rules: Vec<&'static RuleSpec>,
    mut warnings: Vec<String>,
    snapshot: Arc<SpatialSnapshot>,
    attrs: Arc<dyn ElementAttributes>,
    options: RunOptions,
) -> RuleCheckResponse {
    let t0 = Instant::now();
    let (scope_cfg, scope_cfg_warn) = load_scope_naming_config_with_warning();
    if let Some(warn) = scope_cfg_warn {
        warnings.push(warn);
    }
    warnings.extend(snapshot.warnings.iter().cloned());
    let tree_state = snapshot.tree_state.clone();

    // 评测里 same-BRAN 排除会走 attrs 同步读库，挪到阻塞线程，不占 worker。
    let tag_attrs = Arc::clone(&attrs);
    let precise_mode = options.precise;
    let requested_scope = options.scope;
    let threshold_overrides = options.threshold_overrides;
    let source_filter = options.source_filter;
    let (raws, scope_applied, scope_warnings) = tokio::task::spawn_blocking(move || {
        let resolved_scope = requested_scope
            .as_deref()
            .map(|req| resolve_site_zone_scope(req, attrs.as_ref()));
        let mut batch_cache = BatchEvalCache::new(
            &snapshot.entries,
            &snapshot.tubes,
            &snapshot.equipment,
            attrs.as_ref(),
            resolved_scope.as_ref(),
            &scope_cfg,
        );
        let raws: Vec<RawRuleResult> = rules
            .iter()
            .map(|rule| {
                let mut effective = **rule;
                if let Some(&ov) = threshold_overrides.get(rule.id) {
                    effective.threshold_mm = ov;
                }
                batch_cache.evaluate_rule_with_source_filter(
                    &effective,
                    precise_mode,
                    source_filter.as_deref(),
                )
            })
            .collect();
        let (applied, warns) = match resolved_scope {
            Some(s) => (Some(s.applied), s.warnings),
            None => (None, Vec::new()),
        };
        (raws, applied, warns)
    })
    .await
    .unwrap_or_else(|join| {
        warnings.push(format!("规则评测任务异常结束: {join}"));
        (Vec::new(), None, Vec::new())
    });
    warnings.extend(scope_warnings);

    let (exact, precise_status, precise_pairs_total, precise_pairs_capped) = if precise_mode {
        match refine_exact(&raws, &mut warnings).await {
            Some(run) => {
                let status = if run.pairs_capped > 0 { "partial" } else { "full" };
                (Some(run.map), Some(status), run.pairs_total, run.pairs_capped)
            }
            None => (None, Some("failed"), 0, 0),
        }
    } else {
        (None, None, 0, 0)
    };
    let mut results: Vec<RuleResultJson> = raws
        .into_iter()
        .map(|raw| finalize(raw, exact.as_ref()))
        .collect();

    let reported: Vec<RefU64> = results
        .iter()
        .flat_map(|r| r.violations.iter())
        .flat_map(|v| [v.source.refno, v.target.refno])
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    if !reported.is_empty() {
        match tokio::task::spawn_blocking(move || copy_named_refnos(&reported, tag_attrs.as_ref()))
            .await
        {
            Ok(copies) => tag_copy_named(&mut results, &copies),
            Err(join) => warnings.push(format!("复制名标记任务异常结束: {join}")),
        }
    }

    RuleCheckResponse {
        tree_state,
        precise: exact.is_some(),
        precise_status,
        precise_pairs_total,
        precise_pairs_capped,
        rules_run: results.len(),
        scope_applied,
        results,
        elapsed_ms: t0.elapsed().as_millis(),
        warnings,
    }
}

struct RefineExactRun {
    map: precise::ExactMap,
    pairs_total: usize,
    pairs_capped: usize,
}

/// 按无序规范对归并全部可复核规则的候选对（上界取最大、优先按最小 AABB 实测距排序），并按 `cap` 切分
/// 本次精算请求与超限保留对。
fn collect_precise_requests(
    raws: &[RawRuleResult],
    cap: usize,
) -> (Vec<precise::PairRequest>, Vec<(precise::Side, precise::Side)>) {
    let mut bounds: HashMap<(precise::Side, precise::Side), (f32, f32)> = HashMap::new();
    for raw in raws.iter().filter(|raw| precise_refinable(&raw.rule)) {
        for finding in &raw.findings {
            let source = precise::Side::of(finding.source_refno, &finding.source_noun);
            for cand in &finding.candidates {
                let target = precise::Side::of(cand.refno, &cand.noun);
                let key = precise::canonical_pair(source, target);
                let bound = finding.threshold_mm as f32
                    + finding.source_pad_mm
                    + cand.pad_mm
                    + PRECISE_BOUND_SLACK_MM;
                let aabb_mm = cand.measured as f32;
                bounds
                    .entry(key)
                    .and_modify(|(kept_bound, min_aabb)| {
                        *kept_bound = kept_bound.max(bound);
                        *min_aabb = min_aabb.min(aabb_mm);
                    })
                    .or_insert((bound, aabb_mm));
            }
        }
    }
    if bounds.len() <= cap {
        let requests = bounds
            .into_iter()
            .map(|((source, target), (bound_mm, _))| precise::PairRequest {
                source,
                target,
                bound_mm,
            })
            .collect();
        return (requests, Vec::new());
    }
    let mut ordered: Vec<((precise::Side, precise::Side), f32, f32)> = bounds
        .into_iter()
        .map(|(pair, (bound_mm, min_aabb))| (pair, bound_mm, min_aabb))
        .collect();
    ordered.sort_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
    let mut requests = Vec::with_capacity(cap);
    let mut capped = Vec::with_capacity(ordered.len().saturating_sub(cap));
    for (idx, ((source, target), bound_mm, _)) in ordered.into_iter().enumerate() {
        if idx < cap {
            requests.push(precise::PairRequest {
                source,
                target,
                bound_mm,
            });
        } else {
            capped.push((source, target));
        }
    }
    (requests, capped)
}

/// 收集可复核规则的无序候选对，读叶子行、拼网格、求精确外表面距。同一无序对在多条规则或双向互检里
/// 只算一次；超过 [`MAX_PRECISE_PAIRS`] 时优先精算最紧的前 `MAX_PRECISE_PAIRS` 对，其余记 `Capped` 保留估算。
async fn refine_exact(
    raws: &[RawRuleResult],
    warnings: &mut Vec<String>,
) -> Option<RefineExactRun> {
    let (requests, capped_pairs) = collect_precise_requests(raws, MAX_PRECISE_PAIRS);
    let pairs_capped = capped_pairs.len();
    let pairs_total = requests.len() + pairs_capped;
    if pairs_total == 0 {
        return Some(RefineExactRun {
            map: precise::ExactMap::new(),
            pairs_total: 0,
            pairs_capped: 0,
        });
    }
    if pairs_capped > 0 {
        warnings.push(format!(
            "精确复核无序候选 {pairs_total} 对超过上限 {MAX_PRECISE_PAIRS}，已优先精算前 {} 对，其余 {pairs_capped} 对按 AABB 口径保留",
            requests.len()
        ));
    }
    let refnos: HashSet<RefU64> = requests
        .iter()
        .flat_map(|request| [request.source.refno, request.target.refno])
        .collect();
    let (rows, fetch_warnings) = if refnos.is_empty() {
        (HashMap::new(), Vec::new())
    } else {
        precise::fetch_rows(&SUL_DB, refnos, precise::FETCH_CONCURRENCY).await
    };
    warnings.extend(fetch_warnings);
    let meshes_dir = crate::options::meshes_dir();
    let pair_count = requests.len();
    match tokio::task::spawn_blocking(move || precise::compute(&requests, &rows, &meshes_dir)).await
    {
        Ok(mut exact) => {
            let unavailable = exact
                .values()
                .filter(|outcome| matches!(outcome, precise::ExactOutcome::Unavailable))
                .count();
            if unavailable > 0 {
                warnings.push(format!(
                    "精确复核 {pair_count} 对候选中 {unavailable} 对缺网格，按 AABB 口径保留"
                ));
            }
            for pair in capped_pairs {
                exact.insert(pair, precise::ExactOutcome::Capped);
            }
            Some(RefineExactRun {
                map: exact,
                pairs_total,
                pairs_capped,
            })
        }
        Err(join) => {
            warnings.push(format!("精确复核任务异常结束，本次按 AABB 口径出结果: {join}"));
            None
        }
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::RefU64;
    use std::collections::HashMap;

    fn bbox(refno: u64, noun: &str, min: [f32; 3], max: [f32; 3]) -> Item {
        Item {
            refno: RefU64(refno),
            noun: noun.to_string(),
            aabb: Aabb::new(min.into(), max.into()),
            bran_hint: None,
        }
    }

    struct StubAttrs {
        brans: HashMap<RefU64, RefU64>,
        owners: HashMap<RefU64, RefU64>,
        names: HashMap<RefU64, String>,
        nouns: HashMap<RefU64, String>,
        attrs: HashMap<(RefU64, &'static str), String>,
        specs: HashMap<RefU64, i64>,
        ancestors: HashMap<(RefU64, &'static str), (RefU64, String)>,
    }

    impl ElementAttributes for StubAttrs {
        fn dbnum_of(&self, _refno: RefU64) -> Option<u32> {
            Some(1)
        }
        fn name_of(&self, refno: RefU64) -> Option<String> {
            self.names.get(&refno).cloned()
        }
        fn noun_of(&self, refno: RefU64) -> Option<String> {
            self.nouns.get(&refno).cloned()
        }
        fn spec_value_of(&self, refno: RefU64) -> i64 {
            self.specs
                .get(&refno)
                .copied()
                .unwrap_or(crate::fast_model::spatial_discipline::SPEC_VALUE_OTHER)
        }
        fn branch_root_of(&self, refno: RefU64) -> Option<RefU64> {
            self.brans.get(&refno).copied()
        }
        fn owner_of(&self, refno: RefU64) -> Option<RefU64> {
            self.owners.get(&refno).copied()
        }
        fn attr_string_of(&self, refno: RefU64, key: &str) -> Option<String> {
            self.attrs
                .iter()
                .find_map(|((r, k), v)| (*r == refno && *k == key).then(|| v.clone()))
        }
        fn ancestor_of_noun(&self, refno: RefU64, noun: &str) -> Option<(RefU64, String)> {
            let target = noun.trim().to_ascii_uppercase();
            self.ancestors.iter().find_map(|((r, n), v)| {
                (*r == refno && n.eq_ignore_ascii_case(&target)).then(|| v.clone())
            })
        }
    }

    fn attrs() -> StubAttrs {
        StubAttrs {
            brans: HashMap::new(),
            owners: HashMap::new(),
            names: HashMap::new(),
            nouns: HashMap::new(),
            attrs: HashMap::new(),
            specs: HashMap::new(),
            ancestors: HashMap::new(),
        }
    }

    fn entries_of(items: &[Item]) -> Vec<Item> {
        items.to_vec()
    }

    #[test]
    fn pipe_too_close_to_wall_is_violation() {
        let rules = select_rules(Some(&["layout-001".to_string()])).0;
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "WALL", [90.0, 0.0, 0.0], [100.0, 10.0, 10.0]),
        ]);
        let result = evaluate(rules[0], &entries, &HashMap::new(), &attrs());
        assert_eq!(result.violation_total, 1);
        assert!((result.violations[0].measured_mm - 80.0).abs() < 1e-3);
    }

    #[test]
    fn pipe_far_from_wall_passes() {
        let rules = select_rules(Some(&["layout-001".to_string()])).0;
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "WALL", [200.0, 0.0, 0.0], [210.0, 10.0, 10.0]),
        ]);
        let result = evaluate(rules[0], &entries, &HashMap::new(), &attrs());
        assert_eq!(result.violation_total, 0);
    }

    #[test]
    fn pipe_pipe_excludes_same_bran_and_dedups() {
        let rules = select_rules(Some(&["layout-005".to_string()])).0;
        let bran_a = RefU64(9000);
        let bran_b = RefU64(9001);
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), bran_a);
        stub.brans.insert(RefU64(2), bran_a);
        stub.brans.insert(RefU64(3), bran_b);
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "TUBE", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
            bbox(3, "TUBE", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
        ]);
        let result = evaluate(rules[0], &entries, &HashMap::new(), &stub);
        // 1-2 同 BRAN 排除；1-3、2-3 跨 BRAN 净空 10mm < 50 → 两条违规
        assert_eq!(result.violation_total, 2);
    }

    #[test]
    fn unknown_rule_id_is_reported() {
        let (rules, unknown) = select_rules(Some(&["nope".to_string()]));
        assert!(rules.is_empty());
        assert_eq!(unknown, vec!["nope".to_string()]);
    }

    #[test]
    fn empty_selection_runs_all_builtin() {
        let (rules, unknown) = select_rules(None);
        assert_eq!(rules.len(), RULES.len());
        assert!(unknown.is_empty());
    }

    #[test]
    fn same_bran_touching_neighbor_does_not_mask_cross_bran_violation() {
        let rules = select_rules(Some(&["layout-005".to_string()])).0;
        let bran_a = RefU64(9000);
        let bran_b = RefU64(9001);
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), bran_a);
        stub.brans.insert(RefU64(2), bran_a);
        stub.brans.insert(RefU64(3), bran_b);
        let entries = entries_of(&[
            bbox(1, "ELBO", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            // 同 BRAN 紧挨着的邻居（0 mm），不应掩盖 20 mm 外的跨 BRAN 违规
            bbox(2, "TUBE", [10.0, 0.0, 0.0], [20.0, 10.0, 10.0]),
            bbox(3, "TUBE", [0.0, 30.0, 0.0], [10.0, 40.0, 10.0]),
        ]);
        let result = evaluate(rules[0], &entries, &HashMap::new(), &stub);
        assert!(
            result.violations.iter().any(|v| {
                (v.source.refno == RefU64(1) && v.target.refno == RefU64(3))
                    || (v.source.refno == RefU64(3) && v.target.refno == RefU64(1))
            }),
            "item 1 与跨 BRAN item 3（20mm < 50mm）必须检出，不能被 0mm 的同 BRAN 邻件 2 掩盖"
        );
    }

    #[test]
    fn tube_union_target_excludes_its_own_bran_members() {
        let rules = select_rules(Some(&["layout-005".to_string()])).0;
        let bran_a = RefU64(9000);
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), bran_a);
        let entries = entries_of(&[bbox(1, "ELBO", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0])]);
        let mut tubes = HashMap::new();
        tubes.insert(
            bran_a,
            Aabb::new([0.0, 0.0, 0.0].into(), [50.0, 10.0, 10.0].into()),
        );
        let result = evaluate(rules[0], &entries, &tubes, &stub);
        assert_eq!(
            result.violation_total, 0,
            "成员与其所属 BRAN 的 TUBI 并集盒属于同一管道，不应误报违规"
        );
    }

    #[test]
    fn hyd_001_1_bare_pipe_to_neighbor_flange_strict_gt_25mm() {
        let rule = select_rules(Some(&["hyd-001-1".to_string()])).0[0];
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), RefU64(9000));
        stub.brans.insert(RefU64(2), RefU64(9001));
        stub.brans.insert(RefU64(3), RefU64(9001));
        // 恰好 25.0 mm → 严格 ＞25 mm 应判违规
        let eq_entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "FLAN", [35.0, 0.0, 0.0], [45.0, 10.0, 10.0]),
        ]);
        let eq_res = evaluate(rule, &eq_entries, &HashMap::new(), &stub);
        assert_eq!(eq_res.violation_total, 1);
        assert!((eq_res.violations[0].measured_mm - 25.0).abs() < 1e-3);
        assert_eq!(eq_res.violations[0].highlight_refnos.len(), 2);

        // 30.0 mm → 通过
        let ok_entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(3, "FLANGE", [40.0, 0.0, 0.0], [50.0, 10.0, 10.0]),
        ]);
        assert_eq!(
            evaluate(rule, &ok_entries, &HashMap::new(), &stub).violation_total,
            0
        );
    }

    #[test]
    fn hyd_001_2_insulation_expands_pipe_outer_surface_against_structure() {
        let rule = select_rules(Some(&["hyd-001-2".to_string()])).0[0];
        let bran_a = RefU64(9000);
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), bran_a);
        // 裸管距墙 120 mm（本可通过 >100 mm），但 BRAN 继承 30 mm 隔热层 → 有效净距 90 mm → 违规
        stub.attrs.insert((bran_a, "INSU"), "30mm".to_string());
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "COLU", [130.0, 0.0, 0.0], [150.0, 10.0, 10.0]),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.violation_total, 1);
        assert!((res.violations[0].measured_mm - 90.0).abs() < 1e-3);

        // 无隔热层时 120 mm > 100 mm → 通过
        assert_eq!(
            evaluate(rule, &entries, &HashMap::new(), &attrs()).violation_total,
            0
        );
    }

    #[test]
    fn hyd_001_3_flange_to_structure_gt_50mm() {
        let rule = select_rules(Some(&["hyd-001-3".to_string()])).0[0];
        let bad = entries_of(&[
            bbox(1, "FLAN", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "BEAM", [60.0, 0.0, 0.0], [80.0, 10.0, 10.0]),
        ]);
        assert_eq!(
            evaluate(rule, &bad, &HashMap::new(), &attrs()).violation_total,
            1
        );

        let ok = entries_of(&[
            bbox(1, "FLAN", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "BEAM", [61.0, 0.0, 0.0], [80.0, 10.0, 10.0]),
        ]);
        assert_eq!(
            evaluate(rule, &ok, &HashMap::new(), &attrs()).violation_total,
            0
        );
    }

    #[test]
    fn hyd_001_4_and_hyd_001_5_separate_bare_and_insulated_pipes() {
        let bare_rule = select_rules(Some(&["hyd-001-4".to_string()])).0[0];
        let insu_rule = select_rules(Some(&["hyd-001-5".to_string()])).0[0];
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), RefU64(9000));
        stub.brans.insert(RefU64(2), RefU64(9001));
        // 两管裸距 80 mm（裸管互检通过）；给管 1 加 25 mm、管 2 加 15 mm 隔热层 → 外表面距 40 mm ≤ 50 mm
        stub.attrs.insert((RefU64(1), "INSU"), "25".to_string());
        stub.attrs.insert((RefU64(2), "INSU"), "15".to_string());
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "TUBE", [90.0, 0.0, 0.0], [100.0, 10.0, 10.0]),
        ]);
        // hyd-001-4 只看裸管：两管均带隔热层，源集为 0，不误报
        let bare_res = evaluate(bare_rule, &entries, &HashMap::new(), &stub);
        assert_eq!(bare_res.source_items, 0);
        assert_eq!(bare_res.violation_total, 0);

        // hyd-001-5 看有隔热层管外表面净距：40 mm ≤ 50 mm → 1 条去重违规
        let insu_res = evaluate(insu_rule, &entries, &HashMap::new(), &stub);
        assert_eq!(insu_res.violation_total, 1);
        assert!((insu_res.violations[0].measured_mm - 40.0).abs() < 1e-3);
    }

    #[test]
    fn hyd_002_1_and_hyd_002_2_weld_clearances_to_support_and_wall_floor() {
        let sup_rule = select_rules(Some(&["hyd-002-1".to_string()])).0[0];
        let wf_rule = select_rules(Some(&["hyd-002-2".to_string()])).0[0];

        let sup_entries = entries_of(&[
            bbox(1, "WELD", [0.0, 0.0, 0.0], [5.0, 5.0, 5.0]),
            bbox(2, "SUPP", [40.0, 0.0, 0.0], [50.0, 5.0, 5.0]), // 35 mm < 50 mm → 违规
            bbox(3, "WELD", [200.0, 0.0, 0.0], [205.0, 5.0, 5.0]),
            bbox(4, "HANG", [255.0, 0.0, 0.0], [265.0, 5.0, 5.0]), // 50 mm ≥ 50 mm → 通过
        ]);
        let sup_res = evaluate(sup_rule, &sup_entries, &HashMap::new(), &attrs());
        assert_eq!(sup_res.violation_total, 1);
        assert_eq!(sup_res.violations[0].source.refno, RefU64(1));

        let wf_entries = entries_of(&[
            bbox(1, "WELD", [0.0, 0.0, 0.0], [5.0, 5.0, 5.0]),
            bbox(2, "FLOOR", [80.0, 0.0, 0.0], [100.0, 5.0, 5.0]), // 75 mm < 100 mm → 违规
            bbox(3, "WELD", [300.0, 0.0, 0.0], [305.0, 5.0, 5.0]),
            bbox(4, "WALL", [405.0, 0.0, 0.0], [420.0, 5.0, 5.0]), // 100 mm ≥ 100 mm → 通过
        ]);
        let wf_res = evaluate(wf_rule, &wf_entries, &HashMap::new(), &attrs());
        assert_eq!(wf_res.violation_total, 1);
        assert_eq!(wf_res.violations[0].source.refno, RefU64(1));
        assert_eq!(wf_res.violations[0].target.refno, RefU64(2));
    }

    #[test]
    fn parse_insulation_mm_handles_valid_and_invalid_values() {
        assert_eq!(parse_insulation_mm("30"), Some(30.0));
        assert_eq!(parse_insulation_mm(" 45.5mm "), Some(45.5));
        assert_eq!(parse_insulation_mm("0"), None);
        assert_eq!(parse_insulation_mm("NONE"), None);
        assert_eq!(parse_insulation_mm(""), None);
    }

    #[test]
    fn hyd_003_1_valve_handwheel_clearance_strict_gt_100mm_and_deduped() {
        let rule = select_rules(Some(&["hyd-003-1".to_string()])).0[0];
        let bad = entries_of(&[
            bbox(1, "VALV", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(2, "VALV", [150.0, 0.0, 0.0], [200.0, 50.0, 50.0]), // 恰好 100 mm → 严格 ＞100 违规，去重 1 条
        ]);
        let res = evaluate(rule, &bad, &HashMap::new(), &attrs());
        assert_eq!(res.violation_total, 1);
        assert!((res.violations[0].measured_mm - 100.0).abs() < 1e-3);

        let ok = entries_of(&[
            bbox(1, "VALV", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(2, "VALV", [151.0, 0.0, 0.0], [200.0, 50.0, 50.0]), // 101 mm → 通过
        ]);
        assert_eq!(
            evaluate(rule, &ok, &HashMap::new(), &attrs()).violation_total,
            0
        );
    }

    #[test]
    fn hyd_004_1_sprinkler_cpk00492_to_wall_filters_by_item_code() {
        let rule = select_rules(Some(&["hyd-004-1".to_string()])).0[0];
        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/SPR-CPK00492-01".to_string());
        stub.attrs
            .insert((RefU64(2), "SPREF"), "/SPEC/cpk00492".to_string());
        // 非 CPK00492 的仪表距墙仅 20 mm，不应误报
        stub.names.insert(RefU64(3), "/OTHER-INST-01".to_string());

        let entries = entries_of(&[
            bbox(1, "INST", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]), // 距墙 60 mm < 100 → 违规
            bbox(2, "PCOM", [0.0, 200.0, 0.0], [20.0, 220.0, 20.0]), // 距墙 120 mm ≥ 100 → 通过
            bbox(3, "INST", [60.0, 400.0, 0.0], [80.0, 420.0, 20.0]), // 非喷头 → 过滤掉
            bbox(10, "WALL", [80.0, -50.0, 0.0], [100.0, 100.0, 3000.0]),
            bbox(11, "WALL", [140.0, 150.0, 0.0], [160.0, 300.0, 3000.0]),
            bbox(12, "WALL", [100.0, 350.0, 0.0], [120.0, 450.0, 3000.0]),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.source_items, 2);
        assert_eq!(res.violation_total, 1);
        assert_eq!(res.violations[0].source.refno, RefU64(1));
        assert!((res.violations[0].measured_mm - 60.0).abs() < 1e-3);
    }

    #[test]
    fn hyd_004_2_sprinkler_to_upper_slab_checks_both_75_and_150_bounds() {
        let rule = select_rules(Some(&["hyd-004-2".to_string()])).0[0];
        let mut stub = attrs();
        for id in [1u64, 2, 3] {
            stub.names.insert(RefU64(id), format!("/CPK00492-{id}"));
        }
        // 上层楼板底 z = 3000，厚度 200（3000..3200）
        // 喷头 1 顶 z = 2950 → 距板底 50 mm < 75（过近违规，margin = -25）
        // 喷头 2 顶 z = 2900 → 距板底 100 mm ∈ [75, 150]（通过）
        // 喷头 3 顶 z = 2780 → 距板底 220 mm > 150（过远违规，margin = +70）
        // 下方楼板 z = 0..200 不应被当成上层楼板
        let entries = entries_of(&[
            bbox(1, "INST", [0.0, 0.0, 2900.0], [50.0, 50.0, 2950.0]),
            bbox(2, "INST", [200.0, 0.0, 2850.0], [250.0, 50.0, 2900.0]),
            bbox(3, "INST", [400.0, 0.0, 2730.0], [450.0, 50.0, 2780.0]),
            bbox(
                10,
                "FLOOR",
                [-100.0, -100.0, 3000.0],
                [600.0, 200.0, 3200.0],
            ),
            bbox(11, "FLOOR", [-100.0, -100.0, 0.0], [600.0, 200.0, 200.0]),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.violation_total, 2);
        assert_eq!(res.violations[0].source.refno, RefU64(1));
        assert!((res.violations[0].measured_mm - 50.0).abs() < 1e-3);
        assert!((res.violations[0].margin_mm - (-25.0)).abs() < 1e-3);
        assert_eq!(res.violations[1].source.refno, RefU64(3));
        assert!((res.violations[1].measured_mm - 220.0).abs() < 1e-3);
        assert!((res.violations[1].margin_mm - 70.0).abs() < 1e-3);
    }

    #[test]
    fn hyd_005_pipe_to_lower_floor_top_ignores_upper_ceiling_and_non_overlapping_slab() {
        let rule = select_rules(Some(&["hyd-005".to_string()])).0[0];
        // 下方楼板顶 z = 1000（800..1000），上方楼板底 z = 1350（1350..1550）
        // 管 1 底 z = 1150 → 距下方楼板顶 150 mm < 200（违规）
        // 管 2 底 z = 1220、顶 z = 1300 → 距下方楼板顶 220 mm ≥ 200（通过；尽管距上方楼板仅 50 mm！）
        // 管 3 底 z = 1050 但在 XY 上不覆盖下方楼板 → 不误判
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 1150.0], [100.0, 50.0, 1200.0]),
            bbox(2, "TUBE", [200.0, 0.0, 1220.0], [300.0, 50.0, 1300.0]),
            bbox(3, "TUBE", [800.0, 0.0, 1050.0], [900.0, 50.0, 1100.0]),
            bbox(10, "FLOOR", [-100.0, -100.0, 800.0], [500.0, 200.0, 1000.0]),
            bbox(
                11,
                "FLOOR",
                [-100.0, -100.0, 1350.0],
                [500.0, 200.0, 1550.0],
            ),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &attrs());
        assert_eq!(res.violation_total, 1);
        assert_eq!(res.violations[0].source.refno, RefU64(1));
        assert_eq!(res.violations[0].target.refno, RefU64(10));
        assert!((res.violations[0].measured_mm - 150.0).abs() < 1e-3);
    }

    #[test]
    fn hvac_005_battery_exhaust_grille_e_to_upper_slab_lte_100mm() {
        let rule = select_rules(Some(&["hvac-005".to_string()])).0[0];
        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/1DVL-GRIL-E01".to_string());
        stub.names.insert(RefU64(2), "/1DVL-GRIL-E02".to_string());
        // 送风口名不含 E，即使 SPREF 含 "SPEC" 也不得误匹配
        stub.names.insert(RefU64(3), "/1DVL-GRIL-S01".to_string());
        stub.attrs
            .insert((RefU64(3), "SPREF"), "/SPEC/GRIL-SUPPLY".to_string());

        let entries = entries_of(&[
            bbox(1, "GRIL", [0.0, 0.0, 2820.0], [100.0, 100.0, 2920.0]), // 距上板底 80 mm ≤ 100 → 通过
            bbox(2, "GRIL", [200.0, 0.0, 2750.0], [300.0, 100.0, 2850.0]), // 距上板底 150 mm > 100 → 违规
            bbox(3, "GRIL", [400.0, 0.0, 2700.0], [500.0, 100.0, 2800.0]), // 非排风口 → 过滤
            bbox(
                10,
                "FLOOR",
                [-100.0, -100.0, 3000.0],
                [600.0, 200.0, 3200.0],
            ),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.source_items, 2);
        assert_eq!(res.violation_total, 1);
        assert_eq!(res.violations[0].source.refno, RefU64(2));
        assert!((res.violations[0].measured_mm - 150.0).abs() < 1e-3);
    }

    #[test]
    fn hvac_007_fire_damper_wall_distance_accepts_175_and_225_flags_others() {
        let rule = select_rules(Some(&["hvac-007".to_string()])).0[0];
        let entries = entries_of(&[
            bbox(1, "DAMP", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]), // 距墙 175 mm → 通过
            bbox(10, "WALL", [225.0, -50.0, 0.0], [250.0, 100.0, 1000.0]),
            bbox(2, "DAMP", [0.0, 500.0, 0.0], [50.0, 550.0, 50.0]), // 距墙 225 mm → 通过
            bbox(11, "WALL", [275.0, 450.0, 0.0], [300.0, 600.0, 1000.0]),
            bbox(3, "DAMP", [0.0, 1000.0, 0.0], [50.0, 1050.0, 50.0]), // 距墙 200 mm ≠ 175/225 → 违规
            bbox(12, "WALL", [250.0, 950.0, 0.0], [275.0, 1100.0, 1000.0]),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &attrs());
        assert_eq!(res.violation_total, 1);
        assert_eq!(res.violations[0].source.refno, RefU64(3));
        assert!((res.violations[0].measured_mm - 200.0).abs() < 1e-3);
    }

    #[test]
    fn hvac_009_and_hvac_010_clearances_to_openings() {
        let damp_rule = select_rules(Some(&["hvac-009".to_string()])).0[0];
        let pipe_rule = select_rules(Some(&["hvac-010".to_string()])).0[0];

        let damp_entries = entries_of(&[
            bbox(1, "DAMP", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(2, "HOLE", [170.0, 0.0, 0.0], [200.0, 50.0, 50.0]), // 120 mm < 150 → 违规
            bbox(3, "DAMP", [0.0, 400.0, 0.0], [50.0, 450.0, 50.0]),
            bbox(4, "HOLE", [210.0, 400.0, 0.0], [240.0, 450.0, 50.0]), // 160 mm ≥ 150 → 通过
        ]);
        let damp_res = evaluate(damp_rule, &damp_entries, &HashMap::new(), &attrs());
        assert_eq!(damp_res.violation_total, 1);
        assert_eq!(damp_res.violations[0].source.refno, RefU64(1));

        let duct_entries = entries_of(&[
            bbox(1, "STRT", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(2, "OPEN", [130.0, 0.0, 0.0], [160.0, 50.0, 50.0]), // 80 mm < 100 → 违规
            bbox(3, "TUBE", [0.0, 400.0, 0.0], [50.0, 450.0, 50.0]),
            bbox(4, "OPEN", [160.0, 400.0, 0.0], [190.0, 450.0, 50.0]), // 110 mm ≥ 100 → 通过
        ]);
        let duct_res = evaluate(pipe_rule, &duct_entries, &HashMap::new(), &attrs());
        assert_eq!(duct_res.violation_total, 1);
        assert_eq!(duct_res.violations[0].source.refno, RefU64(1));
    }

    #[test]
    fn hvac_012_014_015_fan_and_actuator_clearances_against_any_other_item() {
        let fan_rule = select_rules(Some(&["hvac-012".to_string()])).0[0];
        let vaf_rule = select_rules(Some(&["hvac-014".to_string()])).0[0];
        let vai_rule = select_rules(Some(&["hvac-015".to_string()])).0[0];

        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/1DVL-ZV001".to_string());
        stub.names.insert(RefU64(2), "/1DVL-PUMP01".to_string()); // 非风机，过滤
        stub.names.insert(RefU64(3), "/1DVL-VAF-01".to_string());
        stub.names.insert(RefU64(4), "/1DVL-VAI-01".to_string());
        stub.brans.insert(RefU64(3), RefU64(8000));
        stub.brans.insert(RefU64(20), RefU64(8000)); // 与 VAF 同 BRAN 的风管，不误报

        let fan_entries = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 0.0], [200.0, 200.0, 200.0]),
            bbox(2, "EQUI", [0.0, 2000.0, 0.0], [200.0, 2200.0, 200.0]),
            bbox(10, "CTRAY", [800.0, 0.0, 0.0], [850.0, 200.0, 200.0]), // 距风机 600 mm < 800 → 违规
            bbox(11, "CTRAY", [300.0, 2000.0, 0.0], [350.0, 2200.0, 200.0]), // 距非风机 100 mm，不应触发
        ]);
        let fan_res = evaluate(fan_rule, &fan_entries, &HashMap::new(), &stub);
        assert_eq!(fan_res.source_items, 1);
        assert_eq!(fan_res.violation_total, 1);
        assert_eq!(fan_res.violations[0].target.refno, RefU64(10));

        let vaf_entries = entries_of(&[
            bbox(3, "DAMP", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            bbox(20, "STRT", [100.0, 0.0, 0.0], [300.0, 100.0, 100.0]), // 同 BRAN 紧挨着（0 mm）→ 排除
            bbox(21, "COLU", [0.0, 350.0, 0.0], [100.0, 450.0, 100.0]), // 跨物项 250 mm < 350 → 违规
        ]);
        let vaf_res = evaluate(vaf_rule, &vaf_entries, &HashMap::new(), &stub);
        assert_eq!(vaf_res.violation_total, 1);
        assert_eq!(vaf_res.violations[0].target.refno, RefU64(21));

        let vai_entries = entries_of(&[
            bbox(4, "VALV", [0.0, 0.0, 0.0], [100.0, 100.0, 100.0]),
            bbox(22, "WALL", [0.0, 650.0, 0.0], [100.0, 750.0, 100.0]), // 550 mm < 700 → 违规
        ]);
        let vai_res = evaluate(vai_rule, &vai_entries, &HashMap::new(), &stub);
        assert_eq!(vai_res.violation_total, 1);
        assert_eq!(vai_res.violations[0].target.refno, RefU64(22));
    }

    #[test]
    fn hvac_001_to_004_duct_flange_and_damper_clearances() {
        let r1 = select_rules(Some(&["hvac-001".to_string()])).0[0];
        let r2 = select_rules(Some(&["hvac-002".to_string()])).0[0];
        let r3 = select_rules(Some(&["hvac-003".to_string()])).0[0];
        let r4 = select_rules(Some(&["hvac-004".to_string()])).0[0];

        let mut stub = attrs();
        stub.brans.insert(RefU64(1), RefU64(7000));
        stub.brans.insert(RefU64(2), RefU64(7001));
        stub.brans.insert(RefU64(3), RefU64(7000));

        // hvac-001: (1,3) 同 BRAN 0 mm 排除；(1,2) 与 (3,2) 跨 BRAN 净距均为 80 mm < 100 → 2 条去重违规
        let duct_entries = entries_of(&[
            bbox(1, "STRT", [0.0, 0.0, 0.0], [100.0, 50.0, 50.0]),
            bbox(3, "STRT", [100.0, 0.0, 0.0], [200.0, 50.0, 50.0]),
            bbox(2, "STRT", [0.0, 130.0, 0.0], [100.0, 180.0, 50.0]),
        ]);
        let r1_res = evaluate(r1, &duct_entries, &HashMap::new(), &stub);
        assert_eq!(r1_res.violation_total, 2);
        assert!(
            !r1_res.violations.iter().any(|v| {
                (v.source.refno == RefU64(1) && v.target.refno == RefU64(3))
                    || (v.source.refno == RefU64(3) && v.target.refno == RefU64(1))
            }),
            "同 BRAN 邻段 (1,3) 不得报违规"
        );

        // hvac-002: 法兰距墙 40 mm < 50 违规，50 mm 通过
        let fl_wall = entries_of(&[
            bbox(1, "FLAN", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
            bbox(10, "WALL", [60.0, 0.0, 0.0], [80.0, 20.0, 20.0]),
        ]);
        assert_eq!(
            evaluate(r2, &fl_wall, &HashMap::new(), &attrs()).violation_total,
            1
        );

        // hvac-003: 两法兰跨 BRAN 净距 20 mm < 25 违规（去重 1 条）
        let fl_fl = entries_of(&[
            bbox(1, "FLAN", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
            bbox(2, "FLANGE", [40.0, 0.0, 0.0], [60.0, 20.0, 20.0]),
        ]);
        assert_eq!(
            evaluate(r3, &fl_fl, &HashMap::new(), &stub).violation_total,
            1
        );

        // hvac-004: 风阀距他物 70 mm < 100 违规，同 BRAN 风管排除
        let damp_entries = entries_of(&[
            bbox(1, "DAMP", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(3, "STRT", [50.0, 0.0, 0.0], [150.0, 50.0, 50.0]),
            bbox(20, "BEAM", [0.0, 120.0, 0.0], [50.0, 170.0, 50.0]),
        ]);
        let r4_res = evaluate(r4, &damp_entries, &HashMap::new(), &stub);
        assert_eq!(r4_res.violation_total, 1);
        assert_eq!(r4_res.violations[0].target.refno, RefU64(20));
    }

    #[test]
    fn elec_062_cable_tray_flags_only_bare_high_temp_pipes_within_1000mm() {
        let rule = select_rules(Some(&["elec-062".to_string()])).0[0];
        let mut stub = attrs();
        // 管 10：无保温 + TEMP 85℃（继承自 BRAN），距桥架 600 mm < 1000 → 违规
        stub.brans.insert(RefU64(10), RefU64(9100));
        stub.attrs.insert((RefU64(9100), "TEMP"), "85℃".to_string());
        // 管 11：高温 90℃ 但有 40 mm 保温 → 排除
        stub.attrs.insert((RefU64(11), "TEMP"), "90".to_string());
        stub.attrs.insert((RefU64(11), "INSU"), "40".to_string());
        // 管 12：无保温但低温 40℃ < 60℃ → 排除
        stub.attrs.insert((RefU64(12), "TEMP"), "40C".to_string());

        let entries = entries_of(&[
            bbox(1, "CTRAY", [0.0, 0.0, 0.0], [100.0, 100.0, 50.0]),
            bbox(10, "TUBE", [700.0, 0.0, 0.0], [750.0, 100.0, 50.0]),
            bbox(11, "TUBE", [200.0, 0.0, 0.0], [250.0, 100.0, 50.0]),
            bbox(12, "TUBE", [150.0, 0.0, 0.0], [180.0, 100.0, 50.0]),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.target_items, 1);
        assert_eq!(res.violation_total, 1);
        assert_eq!(res.violations[0].target.refno, RefU64(10));
        assert!((res.violations[0].measured_mm - 600.0).abs() < 1e-3);
    }

    #[test]
    fn elec_039_and_elec_041_penetration_zzzl_clearance_and_height() {
        let clr_rule = select_rules(Some(&["elec-039".to_string()])).0[0];
        let hgt_rule = select_rules(Some(&["elec-041".to_string()])).0[0];

        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/1RRA-ZZZL-001".to_string());
        stub.names.insert(RefU64(2), "/1RRA-ZZZL-002".to_string());

        // elec-039: 贯穿件 1 贴着穿过的 WALL（0 mm，应排除），旁边 500 mm 有 PIPE（<800 mm → 违规）
        //           贯穿件 2 仅贴着 WALL，无近邻他物 → 通过
        let clr_entries = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 1200.0], [200.0, 200.0, 1400.0]),
            bbox(2, "EQUI", [0.0, 3000.0, 1800.0], [200.0, 3200.0, 2000.0]),
            bbox(10, "WALL", [-50.0, -50.0, 0.0], [250.0, 3500.0, 3000.0]),
            bbox(11, "TUBE", [700.0, 0.0, 1200.0], [750.0, 200.0, 1400.0]),
        ]);
        let clr_res = evaluate(clr_rule, &clr_entries, &HashMap::new(), &stub);
        assert_eq!(clr_res.violation_total, 1);
        assert_eq!(clr_res.violations[0].source.refno, RefU64(1));
        assert_eq!(clr_res.violations[0].target.refno, RefU64(11));

        // elec-041: 贯穿件 1 底 z=1200 距楼板顶 z=200 为 1000 mm < 1500 → 违规
        //           贯穿件 2 底 z=1800 距楼板顶 z=200 为 1600 mm ≥ 1500 → 通过
        let hgt_entries = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 1200.0], [200.0, 200.0, 1400.0]),
            bbox(2, "EQUI", [0.0, 3000.0, 1800.0], [200.0, 3200.0, 2000.0]),
            bbox(20, "FLOOR", [-100.0, -100.0, 0.0], [500.0, 3500.0, 200.0]),
        ]);
        let hgt_res = evaluate(hgt_rule, &hgt_entries, &HashMap::new(), &stub);
        assert_eq!(hgt_res.violation_total, 1);
        assert_eq!(hgt_res.violations[0].source.refno, RefU64(1));
        assert!((hgt_res.violations[0].measured_mm - 1000.0).abs() < 1e-3);
    }

    #[test]
    fn layout_002_003_004_flange_valve_and_pipe_upper_slab_clearances() {
        let r2 = select_rules(Some(&["layout-002".to_string()])).0[0];
        let r3 = select_rules(Some(&["layout-003".to_string()])).0[0];
        let r4 = select_rules(Some(&["layout-004".to_string()])).0[0];

        let fl_entries = entries_of(&[
            bbox(1, "FLAN", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
            bbox(10, "COLU", [60.0, 0.0, 0.0], [80.0, 20.0, 20.0]), // 40 mm < 50 → 违规
        ]);
        assert_eq!(
            evaluate(r2, &fl_entries, &HashMap::new(), &attrs()).violation_total,
            1
        );

        let valv_entries = entries_of(&[
            bbox(1, "VALV", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(10, "WALL", [130.0, 0.0, 0.0], [150.0, 50.0, 50.0]), // 80 mm < 100 → 违规
        ]);
        assert_eq!(
            evaluate(r3, &valv_entries, &HashMap::new(), &attrs()).violation_total,
            1
        );

        // layout-004: 管道顶 z=2750 距上板底 z=3000 为 250 mm < 300 → 违规；另一管顶 z=2650 为 350 mm ≥ 300 → 通过
        let pipe_slab = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 2650.0], [100.0, 50.0, 2750.0]),
            bbox(2, "TUBE", [200.0, 0.0, 2550.0], [300.0, 50.0, 2650.0]),
            bbox(
                10,
                "FLOOR",
                [-100.0, -100.0, 3000.0],
                [500.0, 200.0, 3200.0],
            ),
        ]);
        let r4_res = evaluate(r4, &pipe_slab, &HashMap::new(), &attrs());
        assert_eq!(r4_res.violation_total, 1);
        assert_eq!(r4_res.violations[0].source.refno, RefU64(1));
    }

    #[test]
    fn layout_006_007_008_kd_flange_valve_overhead_and_parallel_valves() {
        let r6 = select_rules(Some(&["layout-006".to_string()])).0[0];
        let r7 = select_rules(Some(&["layout-007".to_string()])).0[0];
        let r8 = select_rules(Some(&["layout-008".to_string()])).0[0];

        let mut stub = attrs();
        stub.brans.insert(RefU64(1), RefU64(9000));
        stub.brans.insert(RefU64(2), RefU64(9000));
        stub.brans.insert(RefU64(3), RefU64(9000));
        stub.brans.insert(RefU64(10), RefU64(9001));
        stub.names.insert(RefU64(2), "/1PIPE-PCOM-KD01".to_string()); // PCOM 含 KD → 算法兰
        stub.names.insert(RefU64(3), "/1PIPE-PCOM-MISC".to_string()); // PCOM 不含 KD → 过滤

        let f_entries = entries_of(&[
            bbox(1, "FLAN", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
            bbox(2, "PCOM", [0.0, 100.0, 0.0], [20.0, 120.0, 20.0]),
            bbox(3, "PCOM", [0.0, 200.0, 0.0], [20.0, 220.0, 20.0]),
            bbox(10, "TUBE", [35.0, -10.0, 0.0], [55.0, 230.0, 20.0]), // 距 1/2/3 均为 15 mm < 25
        ]);
        let r6_res = evaluate(r6, &f_entries, &HashMap::new(), &stub);
        assert_eq!(r6_res.source_items, 2); // 1 (FLAN) 与 2 (KD PCOM)，3 被排除
        assert_eq!(r6_res.violation_total, 2);

        // layout-007: 阀门上方 60 mm 处有梁 (<100 → 违规)
        let v_up = entries_of(&[
            bbox(1, "VALV", [0.0, 0.0, 1000.0], [100.0, 100.0, 1100.0]),
            bbox(20, "BEAM", [0.0, 0.0, 1160.0], [100.0, 100.0, 1300.0]),
        ]);
        assert_eq!(
            evaluate(r7, &v_up, &HashMap::new(), &stub).violation_total,
            1
        );

        // layout-008: 跨管两平行阀门相距 80 mm < 100 → 去重 1 条违规
        let v_pair = entries_of(&[
            bbox(1, "VALV", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(10, "VALV", [130.0, 0.0, 0.0], [180.0, 50.0, 50.0]),
        ]);
        assert_eq!(
            evaluate(r8, &v_pair, &HashMap::new(), &stub).violation_total,
            1
        );
    }

    #[test]
    fn elec_007_and_elec_008_cable_tray_ceiling_bottom_to_bottom_and_wall() {
        let r7 = select_rules(Some(&["elec-007".to_string()])).0[0];
        let r8 = select_rules(Some(&["elec-008".to_string()])).0[0];

        // elec-007: 上层楼板底 z=3000；
        //   桥架 1 底 z=2750 顶 z=2850 → 桥架底到板底 = 250 mm < 300 → 违规
        //   桥架 2 底 z=2650 顶 z=2750 → 桥架底到板底 = 350 mm ≥ 300 → 通过
        let tray_slab = entries_of(&[
            bbox(1, "CTRAY", [0.0, 0.0, 2750.0], [200.0, 100.0, 2850.0]),
            bbox(2, "CTRAY", [300.0, 0.0, 2650.0], [500.0, 100.0, 2750.0]),
            bbox(
                10,
                "FLOOR",
                [-100.0, -100.0, 3000.0],
                [600.0, 200.0, 3200.0],
            ),
        ]);
        let r7_res = evaluate(r7, &tray_slab, &HashMap::new(), &attrs());
        assert_eq!(r7_res.violation_total, 1);
        assert_eq!(r7_res.violations[0].source.refno, RefU64(1));
        assert!((r7_res.violations[0].measured_mm - 250.0).abs() < 1e-3);

        // elec-008: 桥架侧边距墙 30 mm < 50 违规，60 mm 通过
        let tray_wall = entries_of(&[
            bbox(1, "CTRAY", [0.0, 0.0, 0.0], [100.0, 100.0, 50.0]),
            bbox(10, "WALL", [130.0, -50.0, 0.0], [150.0, 150.0, 3000.0]),
            bbox(2, "CTRAY", [0.0, 500.0, 0.0], [100.0, 600.0, 50.0]),
            bbox(11, "WALL", [160.0, 450.0, 0.0], [180.0, 650.0, 3000.0]),
        ]);
        let r8_res = evaluate(r8, &tray_wall, &HashMap::new(), &attrs());
        assert_eq!(r8_res.violation_total, 1);
        assert_eq!(r8_res.violations[0].source.refno, RefU64(1));
    }

    #[test]
    fn inst_013_to_016_sensor_and_switches_wall_or_upper_slab_ignores_lower_floor() {
        let cases = [
            ("inst-013", "MZ", 200.0f32, 320.0f32),
            ("inst-014", "SZ", 200.0f32, 260.0f32),
            ("inst-015", "SD", 250.0f32, 310.0f32),
            ("inst-016", "ST", 250.0f32, 310.0f32),
        ];
        for (rule_id, kw, bad_gap, ok_gap) in cases {
            let rule = select_rules(Some(&[rule_id.to_string()])).0[0];
            let mut stub = attrs();
            stub.names.insert(RefU64(1), format!("/1HVAC-{kw}01"));
            stub.names.insert(RefU64(2), format!("/1HVAC-{kw}02"));
            stub.names.insert(RefU64(3), "/1HVAC-OTHER03".to_string()); // 非关键字应过滤
            stub.names.insert(RefU64(4), format!("/1HVAC-{kw}04"));

            let entries = entries_of(&[
                // 1: 距墙 bad_gap → 违规
                bbox(1, "EQUI", [0.0, 0.0, 1000.0], [50.0, 50.0, 1050.0]),
                bbox(
                    10,
                    "WALL",
                    [50.0 + bad_gap, -50.0, 0.0],
                    [70.0 + bad_gap, 150.0, 3000.0],
                ),
                // 2: 距墙 ok_gap 且下方仅 100 mm 有地面楼板（下方楼板不计入上层楼板底）→ 通过
                bbox(2, "EQUI", [1000.0, 0.0, 1000.0], [1050.0, 50.0, 1050.0]),
                bbox(
                    11,
                    "WALL",
                    [1050.0 + ok_gap, -50.0, 0.0],
                    [1070.0 + ok_gap, 150.0, 3000.0],
                ),
                bbox(12, "FLOOR", [900.0, -100.0, 800.0], [1200.0, 200.0, 900.0]),
                // 3: 名字不含关键字，即使离墙 10 mm 也不参与
                bbox(3, "EQUI", [0.0, 500.0, 1000.0], [50.0, 550.0, 1050.0]),
                bbox(13, "WALL", [60.0, 450.0, 0.0], [80.0, 600.0, 3000.0]),
                // 4: 上方仅 bad_gap 处有上层楼板底 → 违规
                bbox(4, "EQUI", [2000.0, 0.0, 2500.0], [2050.0, 50.0, 2550.0]),
                bbox(
                    14,
                    "FLOOR",
                    [1900.0, -100.0, 2550.0 + bad_gap],
                    [2200.0, 200.0, 2750.0 + bad_gap],
                ),
            ]);
            let res = evaluate(rule, &entries, &HashMap::new(), &stub);
            assert_eq!(res.source_items, 3, "{rule_id} 应只命中含 {kw} 的 3 个设备");
            assert_eq!(
                res.violation_total, 2,
                "{rule_id} 应报 1(近墙) 与 4(近上层板底)"
            );
            let src_ids: HashSet<RefU64> = res.violations.iter().map(|v| v.source.refno).collect();
            assert!(src_ids.contains(&RefU64(1)));
            assert!(src_ids.contains(&RefU64(4)));
        }
    }

    #[test]
    fn inst_017_capillary_temp_switch_inst_st_to_wall_or_upper_slab() {
        let rule = select_rules(Some(&["inst-017".to_string()])).0[0];
        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/1HVAC-ST01".to_string());
        stub.names.insert(RefU64(2), "/1HVAC-ST02".to_string());
        stub.names.insert(RefU64(3), "/1HVAC-ST03".to_string()); // EQUI 不属于 inst-017 (INST)

        let entries = entries_of(&[
            bbox(1, "INST", [0.0, 0.0, 1000.0], [40.0, 40.0, 1040.0]),
            bbox(10, "WALL", [160.0, -50.0, 0.0], [180.0, 150.0, 3000.0]), // 120 mm < 150 → 违规
            bbox(2, "INST", [500.0, 0.0, 1000.0], [540.0, 40.0, 1040.0]),
            bbox(11, "WALL", [700.0, -50.0, 0.0], [720.0, 150.0, 3000.0]), // 160 mm ≥ 150 → 通过
            bbox(3, "EQUI", [1000.0, 0.0, 1000.0], [1040.0, 40.0, 1040.0]),
            bbox(12, "WALL", [1050.0, -50.0, 0.0], [1070.0, 150.0, 3000.0]),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.source_items, 2);
        assert_eq!(res.violation_total, 1);
        assert_eq!(res.violations[0].source.refno, RefU64(1));
    }

    #[test]
    fn inst_018_duct_temp_sensor_mt_dynamic_insertion_depth_plus_50mm() {
        let rule = select_rules(Some(&["inst-018".to_string()])).0[0];
        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/1HVAC-MT01".to_string());
        stub.names.insert(RefU64(2), "/1HVAC-MT02".to_string());
        stub.names.insert(RefU64(3), "/1HVAC-MT03".to_string());
        stub.names.insert(RefU64(4), "/1HVAC-MT04".to_string());
        // 1/2 显式提供 INSDEPTH=250mm → 有效阈值 250 + 50 = 300 mm
        stub.attrs
            .insert((RefU64(1), "INSDEPTH"), "250mm".to_string());
        stub.attrs
            .insert((RefU64(2), "INSDEPTH"), "250".to_string());
        // 3/4 无 INSDEPTH，回退至包围盒最大轴长 200 mm → 有效阈值 200 + 50 = 250 mm

        let entries = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 1000.0], [50.0, 50.0, 1050.0]),
            bbox(10, "WALL", [330.0, -50.0, 0.0], [350.0, 150.0, 3000.0]), // 280 < 300 → 违规
            bbox(2, "EQUI", [1000.0, 0.0, 1000.0], [1050.0, 50.0, 1050.0]),
            bbox(11, "WALL", [1360.0, -50.0, 0.0], [1380.0, 150.0, 3000.0]), // 310 ≥ 300 → 通过
            bbox(3, "EQUI", [2000.0, 0.0, 1000.0], [2200.0, 50.0, 1050.0]),  // 轴长 200 → 阈值 250
            bbox(12, "WALL", [2440.0, -50.0, 0.0], [2460.0, 150.0, 3000.0]), // 240 < 250 → 违规
            bbox(4, "EQUI", [3000.0, 0.0, 1000.0], [3200.0, 50.0, 1050.0]),  // 轴长 200 → 阈值 250
            bbox(13, "WALL", [3460.0, -50.0, 0.0], [3480.0, 150.0, 3000.0]), // 260 ≥ 250 → 通过
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.violation_total, 2);
        let v3 = res
            .violations
            .iter()
            .find(|v| v.source.refno == RefU64(3))
            .unwrap();
        let v1 = res
            .violations
            .iter()
            .find(|v| v.source.refno == RefU64(1))
            .unwrap();
        assert!((v1.threshold_mm - 300.0).abs() < 1e-3);
        assert!((v1.measured_mm - 280.0).abs() < 1e-3);
        assert!((v3.threshold_mm - 250.0).abs() < 1e-3);
        assert!((v3.measured_mm - 240.0).abs() < 1e-3);
    }

    #[test]
    fn inst_019_r134a_leak_detector_mz_height_above_floor_lte_500mm() {
        let rule = select_rules(Some(&["inst-019".to_string()])).0[0];
        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/1R134A-MZ01".to_string());
        stub.names.insert(RefU64(2), "/1R134A-MZ02".to_string());

        let entries = entries_of(&[
            // 1: 距地面 400 mm ≤ 500 → 通过
            bbox(1, "EQUI", [0.0, 0.0, 400.0], [50.0, 50.0, 450.0]),
            // 2: 距地面 800 mm > 500 → 违规（深探针必须命中 800 mm 下的地面楼板）
            bbox(2, "EQUI", [300.0, 0.0, 800.0], [350.0, 50.0, 850.0]),
            // 地面楼板（顶面 z=0）与上层天花板（底面 z=3000，应被忽略）
            bbox(10, "FLOOR", [-100.0, -100.0, -200.0], [500.0, 200.0, 0.0]),
            bbox(
                11,
                "FLOOR",
                [-100.0, -100.0, 3000.0],
                [500.0, 200.0, 3200.0],
            ),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.violation_total, 1);
        assert_eq!(res.violations[0].source.refno, RefU64(2));
        assert!((res.violations[0].measured_mm - 800.0).abs() < 1e-3);
    }

    #[test]
    fn layout_019_actuator_valve_and_remote_yc_clearance_200mm() {
        let rule = select_rules(Some(&["layout-019".to_string()])).0[0];
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), RefU64(8100));
        stub.brans.insert(RefU64(10), RefU64(8100)); // 与阀门同 BRAN 紧挨着的管，应排除
        stub.names.insert(RefU64(2), "/1VALV-YC-01".to_string()); // QUIP 远传 -YC
        stub.names.insert(RefU64(3), "/1VALV-YC-02".to_string()); // EQUI 远传 -YC
        stub.names.insert(RefU64(4), "/1PUMP-01".to_string()); // 普通设备无 -YC → 过滤

        let entries = entries_of(&[
            // 1: VALV 紧贴同 BRAN 管（排除），距柱 150 mm < 200 → 违规
            bbox(1, "VALV", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(10, "TUBE", [50.0, 0.0, 0.0], [200.0, 50.0, 50.0]),
            bbox(11, "COLU", [0.0, 200.0, 0.0], [50.0, 250.0, 50.0]),
            // 2: QUIP 名含 -YC，距墙 120 mm < 200 → 违规
            bbox(2, "QUIP", [1000.0, 0.0, 0.0], [1050.0, 50.0, 50.0]),
            bbox(12, "WALL", [1170.0, -50.0, 0.0], [1190.0, 100.0, 3000.0]),
            // 3: EQUI 名含 -YC，距墙 220 mm ≥ 200 → 通过
            bbox(3, "EQUI", [2000.0, 0.0, 0.0], [2050.0, 50.0, 50.0]),
            bbox(13, "WALL", [2270.0, -50.0, 0.0], [2290.0, 100.0, 3000.0]),
            // 4: 普通 EQUI 无 -YC，即使距墙 50 mm 也不参与
            bbox(4, "EQUI", [3000.0, 0.0, 0.0], [3050.0, 50.0, 50.0]),
            bbox(14, "WALL", [3100.0, -50.0, 0.0], [3120.0, 100.0, 3000.0]),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.source_items, 3);
        assert_eq!(res.violation_total, 2);
        let src_ids: HashSet<RefU64> = res.violations.iter().map(|v| v.source.refno).collect();
        assert!(src_ids.contains(&RefU64(1)));
        assert!(src_ids.contains(&RefU64(2)));
    }

    #[test]
    fn layout_022_to_025_olet_instrument_nozzle_directed_space_and_dynamic_l1() {
        let r22 = select_rules(Some(&["layout-022".to_string()])).0[0];
        let r23 = select_rules(Some(&["layout-023".to_string()])).0[0];
        let r24 = select_rules(Some(&["layout-024".to_string()])).0[0];
        let r25 = select_rules(Some(&["layout-025".to_string()])).0[0];

        let mut stub = attrs();
        // OLET 1/2: LT 温度计管座，显式 L1=200mm → 阈值 200 + 167 = 367 mm；方向沿 +X（P1→P2）
        stub.brans.insert(RefU64(1), RefU64(8200));
        stub.brans.insert(RefU64(10), RefU64(8200)); // 同 BRAN 主管，应排除
        stub.attrs
            .insert((RefU64(1), ":YKSX"), "1RCP001LT".to_string());
        stub.attrs.insert((RefU64(1), "L1"), "200mm".to_string());
        stub.attrs.insert((RefU64(1), "P1"), "0,0,1000".to_string());
        stub.attrs
            .insert((RefU64(1), "P2"), "100,0,1000".to_string());

        stub.attrs
            .insert((RefU64(2), ":YKSX"), "1RCP002LT".to_string());
        stub.attrs.insert((RefU64(2), "L1"), "200".to_string());
        stub.attrs
            .insert((RefU64(2), "P1"), "0,1000,1000".to_string());
        stub.attrs
            .insert((RefU64(2), "P2"), "100,1000,1000".to_string());

        // OLET 3: 普通非仪表管座（无 YKSX）→ 不参与
        // OLET 4: ST 温度开关管座（无冒号 YKSX），45° 斜向 P1→P2，INSDEPTH=100 → 阈值 267 mm
        stub.attrs
            .insert((RefU64(4), "YKSX"), "1RCP004ST".to_string());
        stub.attrs
            .insert((RefU64(4), "INSDEPTH"), "100".to_string());
        stub.attrs.insert((RefU64(4), "P1"), "0,0,0".to_string());
        stub.attrs
            .insert((RefU64(4), "P2"), "100,0,100".to_string());

        // OLET 5/6: YT 试验仪表管座，缺省 L1 回退包围盒最大轴长 100 → 阈值 100 + 277 = 377 mm，默认 +Z
        stub.attrs
            .insert((RefU64(5), ":YKSX"), "1RCP005YT".to_string());
        stub.attrs
            .insert((RefU64(6), ":YKSX"), "1RCP006YT".to_string());

        // 1) LT（layout-022 / layout-023）
        let lt_entries = entries_of(&[
            bbox(1, "OLET", [0.0, 0.0, 1000.0], [50.0, 50.0, 1050.0]),
            bbox(10, "TUBE", [-20.0, 0.0, 1000.0], [0.0, 50.0, 1050.0]), // 同 BRAN 贴背面 → 排除
            bbox(11, "BEAM", [0.0, 0.0, 1150.0], [50.0, 50.0, 1250.0]), // 正上方 +Z 仅 100 mm，但不在 +X 走廊内 → 忽略
            bbox(12, "WALL", [-100.0, 0.0, 1000.0], [-50.0, 50.0, 1050.0]), // 背面 -X → 忽略
            bbox(13, "COLU", [350.0, 0.0, 1000.0], [400.0, 50.0, 1050.0]), // 前方 +X 距 300 mm < 367 → 违规
            bbox(2, "OLET", [0.0, 1000.0, 1000.0], [50.0, 1050.0, 1050.0]),
            bbox(14, "COLU", [450.0, 1000.0, 1000.0], [500.0, 1050.0, 1050.0]), // 前方 +X 距 400 mm ≥ 367 → 通过
            bbox(3, "OLET", [0.0, 2000.0, 1000.0], [50.0, 2050.0, 1050.0]),
            bbox(15, "COLU", [60.0, 2000.0, 1000.0], [100.0, 2050.0, 1050.0]), // 非仪表管座 → 过滤
            bbox(4, "OLET", [0.0, 3000.0, 0.0], [20.0, 3020.0, 20.0]),         // ST 不属于 LT
        ]);
        for lt_rule in [r22, r23] {
            let res = evaluate(lt_rule, &lt_entries, &HashMap::new(), &stub);
            assert_eq!(res.source_items, 2);
            assert_eq!(res.violation_total, 1);
            assert_eq!(res.violations[0].source.refno, RefU64(1));
            assert_eq!(res.violations[0].target.refno, RefU64(13));
            assert!((res.violations[0].measured_mm - 300.0).abs() < 1e-3);
            assert!((res.violations[0].threshold_mm - 367.0).abs() < 1e-3);
        }

        // 2) ST（layout-024）：45° 斜向净距 100*√2 ≈ 141.42 mm < 267 mm → 违规
        let st_entries = entries_of(&[
            bbox(4, "OLET", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
            bbox(20, "BEAM", [120.0, 0.0, 120.0], [140.0, 20.0, 140.0]),
            bbox(1, "OLET", [0.0, 500.0, 0.0], [20.0, 520.0, 20.0]), // LT 不属于 ST
        ]);
        let st_res = evaluate(r24, &st_entries, &HashMap::new(), &stub);
        assert_eq!(st_res.source_items, 1);
        assert_eq!(st_res.violation_total, 1);
        assert!((st_res.violations[0].measured_mm - 141.42136).abs() < 0.05);
        assert!((st_res.violations[0].threshold_mm - 267.0).abs() < 1e-3);

        // 3) YT（layout-025）：缺省 L1 回退包围盒最大轴长 100 → 阈值 100 + 277 = 377 mm，默认 +Z
        let yt_entries = entries_of(&[
            bbox(5, "OLET", [0.0, 0.0, 1000.0], [50.0, 50.0, 1100.0]), // 轴长 100，上方 350 mm < 377 → 违规
            bbox(30, "FLOOR", [-50.0, -50.0, 1450.0], [100.0, 100.0, 1600.0]),
            bbox(6, "OLET", [500.0, 0.0, 1000.0], [550.0, 50.0, 1100.0]), // 上方 400 mm ≥ 377 → 通过
            bbox(31, "FLOOR", [450.0, -50.0, 1500.0], [600.0, 100.0, 1650.0]),
        ]);
        let yt_res = evaluate(r25, &yt_entries, &HashMap::new(), &stub);
        assert_eq!(yt_res.source_items, 2);
        assert_eq!(yt_res.violation_total, 1);
        assert_eq!(yt_res.violations[0].source.refno, RefU64(5));
        assert!((yt_res.violations[0].measured_mm - 350.0).abs() < 1e-3);
        assert!((yt_res.violations[0].threshold_mm - 377.0).abs() < 1e-3);
    }

    #[test]
    fn elec_001_and_elec_002_cable_tray_parallel_and_crossing_insulated_pipes() {
        let r1 = select_rules(Some(&["elec-001".to_string()])).0[0];
        let r2 = select_rules(Some(&["elec-002".to_string()])).0[0];

        let mut stub = attrs();
        // 管 10：平行高温保温管（INSU=50, TEMP=120℃），外表面距桥架 1 为 250 mm < 500 → elec-001 违规
        stub.attrs.insert((RefU64(10), "INSU"), "50mm".to_string());
        stub.attrs.insert((RefU64(10), "TEMP"), "120℃".to_string());
        // 管 11：平行低温保温管（TEMP=40℃ < 60℃）→ 不属高温管，elec-001 忽略
        stub.attrs.insert((RefU64(11), "INSU"), "50".to_string());
        stub.attrs.insert((RefU64(11), "TEMP"), "40".to_string());
        // 管 12：正交（90° > 5°）高温保温管，在桥架 1 上方外表面竖向净距 200 mm → elec-001 忽略、elec-002 违规
        stub.attrs.insert((RefU64(12), "INSU"), "50".to_string());
        stub.attrs.insert((RefU64(12), "TEMP"), "120".to_string());
        // 管 13：平行高温保温管，外表面距桥架 2 为 550 mm ≥ 500 → 通过
        stub.attrs.insert((RefU64(13), "INSU"), "50".to_string());
        stub.attrs.insert((RefU64(13), "TEMP"), "120".to_string());
        // 管 14：正交保温管，在桥架 2 下方外表面竖向净距 350 mm ≥ 300 → elec-002 通过
        stub.attrs.insert((RefU64(14), "INSU"), "50".to_string());

        let entries = entries_of(&[
            bbox(1, "FTUB", [0.0, 0.0, 1000.0], [2000.0, 200.0, 1100.0]),
            bbox(10, "TUBE", [0.0, 500.0, 1000.0], [2000.0, 600.0, 1100.0]), // 扩 50 后 y=450..650 → 距 250 mm
            bbox(11, "TUBE", [0.0, -250.0, 1000.0], [2000.0, -150.0, 1100.0]),
            bbox(12, "TUBE", [900.0, -500.0, 1350.0], [1000.0, 700.0, 1450.0]), // 扩 50 后 z=1300..1500 → 上方净距 200 mm
            bbox(2, "FTUB", [0.0, 5000.0, 1000.0], [2000.0, 5200.0, 1100.0]),
            bbox(13, "TUBE", [0.0, 5800.0, 1000.0], [2000.0, 5900.0, 1100.0]), // 扩 50 后 y=5750 → 距 550 mm
            bbox(14, "TUBE", [900.0, 4500.0, 500.0], [1000.0, 5700.0, 600.0]), // 扩 50 后 z=450..650 → 下方净距 350 mm
        ]);

        let r1_res = evaluate(r1, &entries, &HashMap::new(), &stub);
        assert_eq!(r1_res.violation_total, 1);
        assert_eq!(r1_res.violations[0].source.refno, RefU64(1));
        assert_eq!(r1_res.violations[0].target.refno, RefU64(10));
        assert!((r1_res.violations[0].measured_mm - 250.0).abs() < 1e-3);

        let r2_res = evaluate(r2, &entries, &HashMap::new(), &stub);
        assert_eq!(r2_res.violation_total, 1);
        assert_eq!(r2_res.violations[0].source.refno, RefU64(1));
        assert_eq!(r2_res.violations[0].target.refno, RefU64(12));
        assert!((r2_res.violations[0].measured_mm - 200.0).abs() < 1e-3);
    }

    #[test]
    fn elec_005_and_elec_006_cable_tray_crossing_vertical_and_parallel_side() {
        let r5 = select_rules(Some(&["elec-005".to_string()])).0[0];
        let r6 = select_rules(Some(&["elec-006".to_string()])).0[0];

        let mut stub = attrs();
        for id in 1u64..=8 {
            stub.brans.insert(RefU64(id), RefU64(9500 + id));
        }

        // elec-005: 桥架 1(X) 与正交桥架 2(Y) 顶到底净距 60 mm < 100 → 去重 1 条违规；
        //           正交桥架 3(Y) 净距 120 mm ≥ 100 → 通过；
        //           独立区平行叠放的桥架 4/9(均沿 X，0° ≤ 5°，Z 距仅 40 mm) → 非交叉忽略
        stub.brans.insert(RefU64(9), RefU64(9509));
        let cross_entries = entries_of(&[
            bbox(1, "CTRAY", [0.0, 0.0, 1000.0], [2000.0, 200.0, 1100.0]),
            bbox(2, "CTRAY", [400.0, -500.0, 1160.0], [600.0, 700.0, 1260.0]),
            bbox(
                3,
                "CTRAY",
                [1400.0, -500.0, 1220.0],
                [1600.0, 700.0, 1320.0],
            ),
            bbox(4, "CTRAY", [3000.0, 0.0, 1000.0], [5000.0, 200.0, 1100.0]),
            bbox(9, "CTRAY", [3000.0, 0.0, 1140.0], [5000.0, 200.0, 1240.0]),
        ]);
        let r5_res = evaluate(r5, &cross_entries, &HashMap::new(), &stub);
        assert_eq!(r5_res.violation_total, 1);
        assert!((r5_res.violations[0].measured_mm - 60.0).abs() < 1e-3);

        // elec-006: 桥架 5 与并排平行桥架 6 侧边净距 70 mm < 100 → 去重 1 条违规；
        //           桥架 7 首尾串联（沿 X 不重叠，距 50 mm）→ 非并排忽略；
        //           桥架 8 竖向叠放（Z 不重叠）→ 忽略
        let side_entries = entries_of(&[
            bbox(5, "FTUB", [0.0, 0.0, 1000.0], [2000.0, 200.0, 1100.0]),
            bbox(6, "FTUB", [0.0, 270.0, 1000.0], [2000.0, 470.0, 1100.0]),
            bbox(7, "FTUB", [2050.0, 0.0, 1000.0], [4000.0, 200.0, 1100.0]),
            bbox(8, "FTUB", [0.0, 0.0, 1200.0], [2000.0, 200.0, 1300.0]),
        ]);
        let r6_res = evaluate(r6, &side_entries, &HashMap::new(), &stub);
        assert_eq!(r6_res.violation_total, 1);
        assert!((r6_res.violations[0].measured_mm - 70.0).abs() < 1e-3);
    }

    #[test]
    fn elec_017_018_019_b35_switchgear_cabinet_elevation_wall_faces_and_spacing() {
        let r17 = select_rules(Some(&["elec-017".to_string()])).0[0];
        let r18 = select_rules(Some(&["elec-018".to_string()])).0[0];
        let r19 = select_rules(Some(&["elec-019".to_string()])).0[0];
        let rb35 = select_rules(Some(&["elec-b35".to_string()])).0[0];

        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/1LHA001RD".to_string());
        stub.names.insert(RefU64(2), "/1LHA002DL".to_string());
        stub.names.insert(RefU64(3), "/1LHA003TB".to_string());
        stub.names.insert(RefU64(4), "/1PUMP-01".to_string()); // 非 RD/DL/TB 结尾 → 过滤
        stub.attrs
            .insert((RefU64(1), "FRONT_DIR"), "+Y".to_string());
        stub.attrs
            .insert((RefU64(2), "FRONT_DIR"), "+Y".to_string());

        // elec-017: 地板顶 z=0；柜 1 底 z=10 通过；柜 2 底 z=0 过低违规；柜 3 底 z=35 过高违规
        let elev_entries = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 10.0], [800.0, 600.0, 2210.0]),
            bbox(2, "EQUI", [1500.0, 0.0, 0.0], [2300.0, 600.0, 2200.0]),
            bbox(3, "EQUI", [3000.0, 0.0, 35.0], [3800.0, 600.0, 2235.0]),
            bbox(4, "EQUI", [4500.0, 0.0, 0.0], [5000.0, 500.0, 1000.0]),
            bbox(10, "FLOOR", [-500.0, -500.0, -200.0], [6000.0, 2000.0, 0.0]),
        ]);
        let r17_res = evaluate(r17, &elev_entries, &HashMap::new(), &stub);
        assert_eq!(r17_res.source_items, 3);
        assert_eq!(r17_res.violation_total, 2);
        let bad17: HashSet<RefU64> = r17_res.violations.iter().map(|v| v.source.refno).collect();
        assert!(bad17.contains(&RefU64(2)));
        assert!(bad17.contains(&RefU64(3)));

        // elec-018（柜后 -Y）与 elec-019（侧面 ±X）：
        // 柜 1：后墙距 150 mm（靠墙且 ≤200 → 18 违规）、右侧墙距 180 mm（靠墙且 ≤200 → 19 违规）
        // 柜 2：后墙距 250 mm（靠墙且 >200 → 18 通过）、右侧墙距 450 mm（≥400 非靠墙 → 19 通过）
        let wall_entries = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 10.0], [1000.0, 600.0, 2210.0]),
            bbox(20, "WALL", [-100.0, -250.0, 0.0], [1100.0, -150.0, 3000.0]), // 后墙 150 mm
            bbox(21, "WALL", [1180.0, -100.0, 0.0], [1280.0, 700.0, 3000.0]),  // 侧墙 180 mm
            bbox(2, "EQUI", [5000.0, 0.0, 10.0], [6000.0, 600.0, 2210.0]),
            bbox(22, "WALL", [4900.0, -350.0, 0.0], [6100.0, -250.0, 3000.0]), // 后墙 250 mm
            bbox(23, "WALL", [6450.0, -100.0, 0.0], [6550.0, 700.0, 3000.0]),  // 侧墙 450 mm
        ]);
        let r18_res = evaluate(r18, &wall_entries, &HashMap::new(), &stub);
        assert_eq!(r18_res.violation_total, 1);
        assert_eq!(r18_res.violations[0].source.refno, RefU64(1));
        assert_eq!(r18_res.violations[0].target.refno, RefU64(20));

        let r19_res = evaluate(r19, &wall_entries, &HashMap::new(), &stub);
        assert_eq!(r19_res.violation_total, 1);
        assert_eq!(r19_res.violations[0].source.refno, RefU64(1));
        assert_eq!(r19_res.violations[0].target.refno, RefU64(21));

        // elec-b35: 柜 1(0..800) 与同排紧邻柜 2(850..1650，距 50 mm ≤200) 视为同排并柜不遮挡；
        //           柜 2 与独立柜 3(2200..3000，距 550 mm ∈ (200,800)) → 必须报去重 1 条违规；
        //           柜 5(4000..4800，距柜 3 为 1000 mm ≥800) → 通过
        stub.names.insert(RefU64(5), "/1LHA005RD".to_string());
        let space_entries = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 10.0], [800.0, 600.0, 2210.0]),
            bbox(2, "EQUI", [850.0, 0.0, 10.0], [1650.0, 600.0, 2210.0]),
            bbox(3, "EQUI", [2200.0, 0.0, 10.0], [3000.0, 600.0, 2210.0]),
            bbox(5, "EQUI", [4000.0, 0.0, 10.0], [4800.0, 600.0, 2210.0]),
        ]);
        let rb35_res = evaluate(rb35, &space_entries, &HashMap::new(), &stub);
        assert_eq!(rb35_res.violation_total, 1);
        assert!((rb35_res.violations[0].measured_mm - 550.0).abs() < 1e-3);
    }

    #[test]
    fn elec_024_battery_bank_excludes_electrical_flags_process_equipment_within_750mm() {
        let rule = select_rules(Some(&["elec-024".to_string()])).0[0];
        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/1LBA-BT01".to_string());
        stub.specs.insert(RefU64(1), 2); // 电气
        stub.names.insert(RefU64(10), "/1LBA-PNL01".to_string());
        stub.specs.insert(RefU64(10), 2); // 电气设备 → 排除
        stub.names.insert(RefU64(11), "/1RCP-PUMP01".to_string());
        stub.specs.insert(RefU64(11), 1); // 管道工艺设备，距 500 mm < 750 → 违规
        stub.names.insert(RefU64(12), "/1HVAC-TANK02".to_string());
        stub.specs.insert(RefU64(12), 4); // 通风设备，距 800 mm ≥ 750 → 通过

        let entries = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 0.0], [1000.0, 400.0, 1200.0]),
            bbox(10, "EQUI", [1200.0, 0.0, 0.0], [1500.0, 400.0, 1200.0]),
            bbox(11, "EQUI", [0.0, 900.0, 0.0], [500.0, 1300.0, 1200.0]),
            bbox(12, "EQUI", [0.0, -1200.0, 0.0], [500.0, -800.0, 1200.0]),
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.source_items, 1);
        assert_eq!(res.target_items, 2); // 排除 1 与 10（均为电气专业）
        assert_eq!(res.violation_total, 1);
        assert_eq!(res.violations[0].target.refno, RefU64(11));
        assert!((res.violations[0].measured_mm - 500.0).abs() < 1e-3);
    }

    fn set_itub_hierarchy(stub: &mut StubAttrs, id: u64, bran: u64, pipe: u64, pipe_name: &str) {
        stub.brans.insert(RefU64(id), RefU64(bran));
        stub.ancestors.insert(
            (RefU64(bran), "SITE"),
            (RefU64(70001), "/1RRA-INSTHB".to_string()),
        );
        stub.ancestors.insert(
            (RefU64(bran), "ZONE"),
            (RefU64(70002), "/1RCP-ITUB".to_string()),
        );
        stub.ancestors.insert(
            (RefU64(bran), "PIPE"),
            (RefU64(pipe), pipe_name.to_string()),
        );
    }

    #[test]
    fn inst_001_and_inst_005_high_energy_pipe_clearances_to_instrument_and_itub() {
        let r1 = select_rules(Some(&["inst-001".to_string()])).0[0];
        let r5 = select_rules(Some(&["inst-005".to_string()])).0[0];

        let mut stub = attrs();
        // 仪表 1：INSTHB SITE 下 INST，距高能管 10 为 2000 mm < 3000 → 违规
        stub.ancestors.insert(
            (RefU64(1), "SITE"),
            (RefU64(70001), "/1RRA-INSTHB".to_string()),
        );
        // 仪表 2：ZONE 名含 INST 的 EQUI，距高能管 10 为 3500 mm ≥ 3000 → 通过
        stub.ancestors.insert(
            (RefU64(2), "ZONE"),
            (RefU64(70003), "/1RRA-INST-01".to_string()),
        );
        // 普通设备 3（非 INSTHB/INST）：距高能管仅 500 mm 也不参与

        // 高能管 10：DN50 + press 2.5 MPa（继承自 BRAN 910）
        stub.brans.insert(RefU64(10), RefU64(910));
        stub.attrs.insert((RefU64(910), "BORE"), "DN50".to_string());
        stub.attrs
            .insert((RefU64(910), "press"), "2.5MPa".to_string());
        // 高能管 11：DN40 + TEMP 150℃（继承自 BRAN 911）
        stub.brans.insert(RefU64(11), RefU64(911));
        stub.attrs.insert((RefU64(911), "HBOR"), "40".to_string());
        stub.attrs.insert((RefU64(911), "TEMP"), "150℃".to_string());
        // 非高能管 12：DN20（≤25）即便 200℃ 也不算高能
        stub.attrs.insert((RefU64(12), "BORE"), "20".to_string());
        stub.attrs.insert((RefU64(12), "TEMP"), "200".to_string());
        // 非高能管 13：DN50 但低压低温（1.5 MPa、80℃）→ 不算高能
        stub.attrs.insert((RefU64(13), "BORE"), "50".to_string());
        stub.attrs
            .insert((RefU64(13), "press"), "15bar".to_string());
        stub.attrs.insert((RefU64(13), "TEMP"), "80".to_string());

        let r1_entries = entries_of(&[
            bbox(1, "INST", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(2, "EQUI", [0.0, 3550.0, 0.0], [50.0, 3600.0, 50.0]),
            bbox(3, "EQUI", [1500.0, 0.0, 0.0], [1550.0, 50.0, 50.0]),
            bbox(10, "TUBE", [2050.0, 0.0, 0.0], [2150.0, 50.0, 50.0]),
            bbox(12, "TUBE", [100.0, 0.0, 0.0], [120.0, 50.0, 50.0]),
            bbox(13, "TUBE", [200.0, 0.0, 0.0], [250.0, 50.0, 50.0]),
        ]);
        let r1_res = evaluate(r1, &r1_entries, &HashMap::new(), &stub);
        assert_eq!(r1_res.source_items, 2);
        assert_eq!(r1_res.target_items, 1); // 仅管 10 为高能管
        assert_eq!(r1_res.violation_total, 1);
        assert_eq!(r1_res.violations[0].source.refno, RefU64(1));
        assert!((r1_res.violations[0].measured_mm - 2000.0).abs() < 1e-3);

        // inst-005: 仪表管 20 距高能管 11 为 350 mm < 500 → 违规；仪表管 21 距 600 mm ≥ 500 → 通过
        set_itub_hierarchy(&mut stub, 20, 920, 820, "/1RCP-ITUB-1A");
        set_itub_hierarchy(&mut stub, 21, 921, 821, "/1RCP-ITUB-2B");
        let r5_entries = entries_of(&[
            bbox(20, "TUBE", [0.0, 0.0, 0.0], [100.0, 20.0, 20.0]),
            bbox(21, "TUBE", [0.0, 970.0, 0.0], [100.0, 990.0, 20.0]),
            bbox(11, "TUBE", [0.0, 370.0, 0.0], [100.0, 420.0, 20.0]),
            bbox(12, "TUBE", [0.0, 50.0, 0.0], [100.0, 70.0, 20.0]), // DN20 非高能 → 排除
        ]);
        let r5_res = evaluate(r5, &r5_entries, &HashMap::new(), &stub);
        assert_eq!(r5_res.source_items, 2);
        assert_eq!(r5_res.target_items, 1);
        assert_eq!(r5_res.violation_total, 1);
        assert_eq!(r5_res.violations[0].source.refno, RefU64(20));
        assert!((r5_res.violations[0].measured_mm - 350.0).abs() < 1e-3);
    }

    #[test]
    fn inst_002_safety_class_1e_and_nc_instruments_1000mm() {
        let rule = select_rules(Some(&["inst-002".to_string()])).0[0];
        let mut stub = attrs();
        stub.attrs
            .insert((RefU64(1), ":FUNCTION"), "1E".to_string());
        stub.attrs
            .insert((RefU64(2), ":FUNCTION"), "1E".to_string());
        stub.attrs
            .insert((RefU64(3), ":FUNCTION"), "NC".to_string());
        stub.attrs.insert((RefU64(4), "FUNCTION"), "NC".to_string());

        let entries = entries_of(&[
            bbox(1, "INST", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(2, "INST", [250.0, 0.0, 0.0], [300.0, 50.0, 50.0]), // 同为 1E，距 200 mm → 不违规
            bbox(3, "EQUI", [750.0, 0.0, 0.0], [800.0, 50.0, 50.0]), // NC 距 1 为 700 mm、距 2 为 450 mm → 2 条违规
            bbox(4, "EQUI", [3000.0, 0.0, 0.0], [3050.0, 50.0, 50.0]), // NC 远距 → 通过
        ]);
        let res = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(res.source_items, 2);
        assert_eq!(res.target_items, 2);
        assert_eq!(res.violation_total, 2);
    }

    #[test]
    fn inst_004_and_inst_007_itub_safety_groups_and_separate_supports() {
        let r4 = select_rules(Some(&["inst-004".to_string()])).0[0];
        let r7 = select_rules(Some(&["inst-007".to_string()])).0[0];

        let mut stub = attrs();
        // 管 1/2 属同安全列 1A 且共用支架 SUPP-100（相距仅 10 mm，不得遮挡管 3！）
        set_itub_hierarchy(&mut stub, 1, 901, 801, "/1RCP-ITUB-1A");
        set_itub_hierarchy(&mut stub, 2, 902, 802, "/1RCP-ITUB-1A");
        stub.attrs
            .insert((RefU64(901), ":NPHSasr"), "SUPP-100".to_string());
        stub.attrs
            .insert((RefU64(902), ":NPHSasr"), "SUPP-100".to_string());
        // 管 3 属不同安全列 2B 且独立支架 SUPP-200，距管 2 为 20 mm（同时触发 #4 <500 与 #7 <30）
        set_itub_hierarchy(&mut stub, 3, 903, 803, "/1RCP-ITUB-2B");
        stub.attrs
            .insert((RefU64(903), ":NPHSasr"), "SUPP-200".to_string());
        // 管 4 属不同安全列 3C 且独立支架 SUPP-300，距管 3 为 600 mm（均通过）
        set_itub_hierarchy(&mut stub, 4, 904, 804, "/1RCP-ITUB-3C");
        stub.attrs
            .insert((RefU64(904), ":NPHSasr"), "SUPP-300".to_string());

        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [500.0, 20.0, 20.0]),
            bbox(2, "TUBE", [0.0, 30.0, 0.0], [500.0, 50.0, 20.0]), // 距 1 为 10 mm
            bbox(3, "TUBE", [0.0, 70.0, 0.0], [500.0, 90.0, 20.0]), // 距 2 为 20 mm，距 1 为 50 mm
            bbox(4, "TUBE", [0.0, 690.0, 0.0], [500.0, 710.0, 20.0]), // 距 3 为 600 mm
        ]);

        // inst-004: 同列 (1,2) 排除且不遮挡跨列 (1,3)/(2,3)；去重后 (1,3) 与 (2,3) 2 条违规
        let r4_res = evaluate(r4, &entries, &HashMap::new(), &stub);
        assert_eq!(r4_res.violation_total, 2);
        assert!(
            !r4_res
                .violations
                .iter()
                .any(|v| { v.source.refno == RefU64(1) && v.target.refno == RefU64(2) }),
            "同安全列 (1,2) 不得报违规"
        );

        // inst-007: 共用支架 (1,2) 排除且不遮挡独立支架 (2,3)（20 mm < 30）；(1,3) 为 50 mm ≥ 30 通过 → 仅 1 条违规
        let r7_res = evaluate(r7, &entries, &HashMap::new(), &stub);
        assert_eq!(r7_res.violation_total, 1);
        assert!((r7_res.violations[0].measured_mm - 20.0).abs() < 1e-3);
    }

    #[test]
    fn inst_008_and_inst_021_insulated_itub_along_wall_non_penetrating_and_reserved_space() {
        let r8 = select_rules(Some(&["inst-008".to_string()])).0[0];
        let r21 = select_rules(Some(&["inst-021".to_string()])).0[0];

        let mut stub = attrs();
        // 管 1：保温 40 mm 沿墙不穿墙，外表面距墙 90 mm < 130 → 违规
        set_itub_hierarchy(&mut stub, 1, 931, 831, "/1RCP-ITUB-1A");
        stub.attrs.insert((RefU64(931), "INSU"), "40".to_string());
        // 管 2：保温 40 mm 直接穿墙（贯通墙体 x=0..200）→ 排除不误报
        set_itub_hierarchy(&mut stub, 2, 932, 832, "/1RCP-ITUB-1A");
        stub.attrs.insert((RefU64(932), "INSU"), "40".to_string());
        // 管 3：保温 40 mm 沿墙外表面距墙 150 mm ≥ 130 → 通过
        set_itub_hierarchy(&mut stub, 3, 933, 833, "/1RCP-ITUB-1A");
        stub.attrs.insert((RefU64(933), "INSU"), "40".to_string());
        // 管 4：裸管（无 INSU），距墙 20 mm、距柱 10 mm → #8 与 #21 均排除
        set_itub_hierarchy(&mut stub, 4, 934, 834, "/1RCP-ITUB-1A");

        let wall_entries = entries_of(&[
            bbox(10, "WALL", [0.0, -500.0, 0.0], [200.0, 3000.0, 3000.0]),
            bbox(1, "TUBE", [330.0, 0.0, 1000.0], [350.0, 500.0, 1020.0]), // 扩 40 后 min.x=290 → 距墙 90 mm
            bbox(2, "TUBE", [-100.0, 1000.0, 1000.0], [400.0, 1020.0, 1020.0]), // 穿墙
            bbox(3, "TUBE", [390.0, 2000.0, 1000.0], [410.0, 2500.0, 1020.0]), // 扩 40 后 min.x=350 → 距墙 150 mm
            bbox(4, "TUBE", [220.0, 2600.0, 1000.0], [240.0, 2800.0, 1020.0]), // 裸管
        ]);
        let r8_res = evaluate(r8, &wall_entries, &HashMap::new(), &stub);
        assert_eq!(r8_res.source_items, 3);
        assert_eq!(r8_res.violation_total, 1);
        assert_eq!(r8_res.violations[0].source.refno, RefU64(1));
        assert!((r8_res.violations[0].measured_mm - 90.0).abs() < 1e-3);

        // inst-021: 保温管 1 外扩 40 后距柱 20 为 40 mm < 60 → 违规；管 3 距柱 21 为 80 mm ≥ 60 → 通过
        let resv_entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 1000.0], [20.0, 500.0, 1020.0]), // 扩 40 后 max.x=60
            bbox(20, "COLU", [100.0, 0.0, 0.0], [200.0, 500.0, 3000.0]), // 距 40 mm < 60
            bbox(3, "TUBE", [1000.0, 0.0, 1000.0], [1020.0, 500.0, 1020.0]), // 扩 40 后 max.x=1060
            bbox(21, "COLU", [1140.0, 0.0, 0.0], [1240.0, 500.0, 3000.0]), // 距 80 mm ≥ 60
            bbox(4, "TUBE", [2000.0, 0.0, 1000.0], [2020.0, 500.0, 1020.0]), // 裸管
            bbox(22, "COLU", [2030.0, 0.0, 0.0], [2100.0, 500.0, 3000.0]),
        ]);
        let r21_res = evaluate(r21, &resv_entries, &HashMap::new(), &stub);
        assert_eq!(r21_res.violation_total, 1);
        assert_eq!(r21_res.violations[0].source.refno, RefU64(1));
        assert!((r21_res.violations[0].measured_mm - 40.0).abs() < 1e-3);
    }

    #[test]
    fn inst_009_inst_010_inst_012_itub_to_insulated_equi_process_pipe_and_other_itub() {
        let r9 = select_rules(Some(&["inst-009".to_string()])).0[0];
        let r10 = select_rules(Some(&["inst-010".to_string()])).0[0];
        let r12 = select_rules(Some(&["inst-012".to_string()])).0[0];

        let mut stub = attrs();
        // 仪表管 1/2：同 PIPE 840（成对敷设），保温 40 mm
        set_itub_hierarchy(&mut stub, 1, 941, 840, "/1RCP-ITUB-PAIR");
        set_itub_hierarchy(&mut stub, 2, 942, 840, "/1RCP-ITUB-PAIR");
        stub.attrs.insert((RefU64(941), "INSU"), "40".to_string());
        stub.attrs.insert((RefU64(942), "INSU"), "40".to_string());
        // 仪表管 3：独立 PIPE 841、不同支架，保温 40 mm
        set_itub_hierarchy(&mut stub, 3, 943, 841, "/1RCP-ITUB-SOLO");
        stub.attrs.insert((RefU64(943), "INSU"), "40".to_string());
        // 保温设备 10（INSU=50）与裸设备 11
        stub.attrs.insert((RefU64(10), "INSU"), "50".to_string());
        // 保温工艺管 20（非 ITUB，INSU=50）
        stub.brans.insert(RefU64(20), RefU64(950));
        stub.attrs.insert((RefU64(950), "INSU"), "50".to_string());

        // inst-009: 仪表管 1 距保温设备 10 外表面 450 mm < 600 → 违规；裸设备 11 距 100 mm 排除
        let e9 = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [100.0, 20.0, 20.0]),
            bbox(10, "EQUI", [0.0, 520.0, 0.0], [100.0, 720.0, 200.0]), // 扩 50 后 min.y=470 → 距 450 mm
            bbox(11, "EQUI", [0.0, -200.0, 0.0], [100.0, -100.0, 200.0]),
        ]);
        let r9_res = evaluate(r9, &e9, &HashMap::new(), &stub);
        assert_eq!(r9_res.target_items, 1);
        assert_eq!(r9_res.violation_total, 1);
        assert!((r9_res.violations[0].measured_mm - 450.0).abs() < 1e-3);

        // inst-010: 仪表管 1 距保温工艺管 20 外表面 200 mm < 300 → 违规；
        //           保温仪表管 2 距管 1 仅 130 mm（不属工艺管被排除）、距工艺管 20 为 350 mm ≥ 300 → 通过
        let e10 = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [100.0, 20.0, 20.0]),
            bbox(2, "TUBE", [0.0, -150.0, 0.0], [100.0, -130.0, 20.0]),
            bbox(20, "TUBE", [0.0, 270.0, 0.0], [100.0, 320.0, 20.0]), // 扩 50 后 min.y=220 → 距 1 为 200 mm，距 2 为 350 mm
        ]);
        let r10_res = evaluate(r10, &e10, &HashMap::new(), &stub);
        assert_eq!(r10_res.target_items, 1);
        assert_eq!(r10_res.violation_total, 1);
        assert_eq!(r10_res.violations[0].source.refno, RefU64(1));
        assert_eq!(r10_res.violations[0].target.refno, RefU64(20));

        // inst-012: 1/2 同 PIPE 成对（外表面距 20 mm）排除且不遮挡独立管 3；
        //           2（扩 40 后 max.y=180）与 3（扩 40 后 min.y=260）外表面距 80 mm < 120 → 去重 1 条违规
        let e12 = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [500.0, 20.0, 20.0]), // 扩 40 后 y=-40..60
            bbox(2, "TUBE", [0.0, 120.0, 0.0], [500.0, 140.0, 20.0]), // 扩 40 后 y=80..180（距 1 仅 20 mm，同 PIPE 排除）
            bbox(3, "TUBE", [0.0, 300.0, 0.0], [500.0, 320.0, 20.0]), // 扩 40 后 y=260..360（距 2 为 80 mm < 120）
        ]);
        let r12_res = evaluate(r12, &e12, &HashMap::new(), &stub);
        assert_eq!(r12_res.violation_total, 1);
        assert!((r12_res.violations[0].measured_mm - 80.0).abs() < 1e-3);
    }

    #[test]
    fn hvac_011_ahu_front_and_layout_012_liquid_root_valve_height() {
        let r11 = select_rules(Some(&["hvac-011".to_string()])).0[0];
        let r12 = select_rules(Some(&["layout-012".to_string()])).0[0];

        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/1HVAC-AHU-01".into());
        stub.attrs.insert((RefU64(1), "FRONT_DIR"), "+Y".into());
        let ahu_entries = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 0.0], [2000.0, 1000.0, 2000.0]),
            bbox(10, "WALL", [0.0, -500.0, 0.0], [2000.0, -300.0, 3000.0]), // 背面 300 mm → 忽略
            bbox(11, "COLU", [500.0, 2500.0, 0.0], [800.0, 2800.0, 3000.0]), // 正面 1500 < 2000 → 违规
        ]);
        let r11_res = evaluate(r11, &ahu_entries, &HashMap::new(), &stub);
        assert_eq!(r11_res.violation_total, 1);
        assert_eq!(r11_res.violations[0].target.refno, RefU64(11));

        // layout-012: 液体根阀 20（YKSX 非空 + WATER）距地面 800 < 1000 → 违规；
        //             气体根阀 21（GAS）距地 500 → 非液体忽略；液体根阀 22 距地 1200 → 通过
        stub.attrs.insert((RefU64(20), ":YKSX"), "1RCP001MP".into());
        stub.attrs.insert((RefU64(20), ":ZD_FLUID"), "WATER".into());
        stub.attrs.insert((RefU64(21), ":YKSX"), "1RCP002MP".into());
        stub.attrs.insert((RefU64(21), ":ZD_FLUID"), "GAS".into());
        stub.attrs.insert((RefU64(22), ":YKSX"), "1RCP003MP".into());
        stub.attrs
            .insert((RefU64(22), ":ZD_FLUID"), "冷凝液".into());
        let v_entries = entries_of(&[
            bbox(20, "VALV", [0.0, 0.0, 800.0], [50.0, 50.0, 850.0]),
            bbox(21, "VALV", [200.0, 0.0, 500.0], [250.0, 50.0, 550.0]),
            bbox(22, "VALV", [400.0, 0.0, 1200.0], [450.0, 50.0, 1250.0]),
            bbox(30, "FLOOR", [-100.0, -100.0, -200.0], [600.0, 200.0, 0.0]),
        ]);
        let r12_res = evaluate(r12, &v_entries, &HashMap::new(), &stub);
        assert_eq!(r12_res.source_items, 2);
        assert_eq!(r12_res.violation_total, 1);
        assert_eq!(r12_res.violations[0].source.refno, RefU64(20));
    }

    #[test]
    fn inst_006_unrelated_equipment_and_inst_011_paired_itub_max_60mm() {
        let r6 = select_rules(Some(&["inst-006".to_string()])).0[0];
        let r11 = select_rules(Some(&["inst-011".to_string()])).0[0];

        let mut stub = attrs();
        // 成对引压管 1/2：同 PIPE 860，且均有 HREF 连工艺管 100
        set_itub_hierarchy(&mut stub, 1, 961, 860, "/1RCP-ITUB-DP");
        set_itub_hierarchy(&mut stub, 2, 962, 860, "/1RCP-ITUB-DP");
        stub.attrs
            .insert((RefU64(961), "HREF"), RefU64(100).to_pdms_str());
        stub.attrs
            .insert((RefU64(962), "HREF"), RefU64(100).to_pdms_str());
        stub.attrs
            .insert((RefU64(961), ":NPHSasr"), RefU64(101).to_pdms_str());
        // 另一对引压管 3/4：同 PIPE 861，间距 40 mm ≤ 60 → inst-011 通过
        set_itub_hierarchy(&mut stub, 3, 963, 861, "/1RCP-ITUB-DP2");
        set_itub_hierarchy(&mut stub, 4, 964, 861, "/1RCP-ITUB-DP2");
        stub.attrs
            .insert((RefU64(963), "HREF"), RefU64(100).to_pdms_str());
        stub.attrs
            .insert((RefU64(964), "HREF"), RefU64(100).to_pdms_str());

        // inst-006: 管 1 贴着被测工艺管 100（HREF 排除）与自身支架 101（:NPHSasr 排除），但距无关设备 102 仅 30 mm < 50 → 违规
        let e6 = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [500.0, 20.0, 20.0]),
            bbox(100, "TUBE", [0.0, -25.0, 0.0], [500.0, -5.0, 20.0]), // 被测管 5 mm → 排除
            bbox(101, "SUPP", [200.0, 20.0, 0.0], [220.0, 40.0, 20.0]), // 自身支架 0 mm → 排除
            bbox(102, "EQUI", [0.0, 50.0, 0.0], [100.0, 150.0, 100.0]), // 无关设备 30 mm < 50 → 违规
        ]);
        let r6_res = evaluate(r6, &e6, &HashMap::new(), &stub);
        assert_eq!(r6_res.violation_total, 1);
        assert_eq!(r6_res.violations[0].target.refno, RefU64(102));

        // inst-011: 成对 1/2 间距 120 mm > 60 → 去重 1 条违规；成对 3/4 间距 40 mm ≤ 60 → 通过
        let e11 = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [500.0, 20.0, 20.0]),
            bbox(2, "TUBE", [0.0, 140.0, 0.0], [500.0, 160.0, 20.0]),
            bbox(3, "TUBE", [0.0, 2000.0, 0.0], [500.0, 2020.0, 20.0]),
            bbox(4, "TUBE", [0.0, 2060.0, 0.0], [500.0, 2080.0, 20.0]),
        ]);
        let r11_res = evaluate(r11, &e11, &HashMap::new(), &stub);
        assert_eq!(r11_res.violation_total, 1);
        assert!((r11_res.violations[0].measured_mm - 120.0).abs() < 1e-3);
    }

    #[test]
    fn elec_009_020_021_040_061_remaining_electrical_clearances() {
        let r9 = select_rules(Some(&["elec-009".to_string()])).0[0];
        let r20 = select_rules(Some(&["elec-020".to_string()])).0[0];
        let r21 = select_rules(Some(&["elec-021".to_string()])).0[0];
        let r40 = select_rules(Some(&["elec-040".to_string()])).0[0];
        let r61 = select_rules(Some(&["elec-061".to_string()])).0[0];

        let mut stub = attrs();
        // elec-009: SITE 含 ELEC、ZONE 以 -EQUI 结尾；斜上方桥架高差 200 < 300 → 违规
        stub.ancestors
            .insert((RefU64(1), "SITE"), (RefU64(801), "/1ELEC-SITE".into()));
        stub.ancestors
            .insert((RefU64(1), "ZONE"), (RefU64(802), "/1LHA-EQUI".into()));
        let e9 = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 0.0], [800.0, 600.0, 2200.0]),
            bbox(10, "CTRAY", [1000.0, 0.0, 2400.0], [1300.0, 600.0, 2500.0]), // 斜上方 X 偏 200≤500，Z 差 200<300
        ]);
        assert_eq!(evaluate(r9, &e9, &HashMap::new(), &stub).violation_total, 1);

        // elec-020: TB 柜侧面距墙 350 ≤ 400 → 违规；450 > 400 → 通过
        stub.names.insert(RefU64(2), "/1LHA001TB".into());
        stub.attrs.insert((RefU64(2), "FRONT_DIR"), "+Y".into());
        let e20 = entries_of(&[
            bbox(2, "EQUI", [0.0, 0.0, 0.0], [800.0, 600.0, 2200.0]),
            bbox(20, "WALL", [1150.0, -100.0, 0.0], [1250.0, 700.0, 3000.0]), // 侧距 350
        ]);
        assert_eq!(
            evaluate(r20, &e20, &HashMap::new(), &stub).violation_total,
            1
        );

        // elec-021: 挂墙式配电箱（ELEC/CASE/CR），DOORWIDTH=500 → 需 1100 mm；前方 900 mm 违规
        stub.ancestors
            .insert((RefU64(3), "SITE"), (RefU64(801), "/1ELEC-SITE".into()));
        stub.ancestors
            .insert((RefU64(3), "ZONE"), (RefU64(803), "/1LHA-CASE".into()));
        stub.names.insert(RefU64(3), "/1BOX-CR01".into());
        stub.attrs.insert((RefU64(3), "FRONT_DIR"), "+Y".into());
        stub.attrs.insert((RefU64(3), "DOORWIDTH"), "500".into());
        let e21 = entries_of(&[
            bbox(3, "EQUI", [0.0, 0.0, 1200.0], [500.0, 250.0, 1800.0]),
            bbox(30, "COLU", [0.0, 1150.0, 0.0], [500.0, 1450.0, 3000.0]), // 前距 900 < 1100
        ]);
        let r21_res = evaluate(r21, &e21, &HashMap::new(), &stub);
        assert_eq!(r21_res.violation_total, 1);
        assert!((r21_res.violations[0].threshold_mm - 1100.0).abs() < 1e-3);

        // elec-040: 贯穿件 ZZZL 侧方 600 mm 有管道 (<800 违规)，紧贴所穿 WALL 排除
        stub.names.insert(RefU64(4), "/1RRA-ZZZL-01".into());
        stub.attrs.insert((RefU64(4), "FRONT_DIR"), "+Y".into());
        let e40 = entries_of(&[
            bbox(4, "EQUI", [0.0, 0.0, 1200.0], [200.0, 200.0, 1400.0]),
            bbox(40, "WALL", [-50.0, -50.0, 0.0], [250.0, 250.0, 3000.0]),
            bbox(41, "TUBE", [800.0, 0.0, 1200.0], [850.0, 200.0, 1400.0]), // 侧距 600 < 800
        ]);
        assert_eq!(
            evaluate(r40, &e40, &HashMap::new(), &stub).violation_total,
            1
        );

        // elec-061: 楼板 EE 孔洞外扩 100 正下方 600 mm 有工艺管（非电气 → 违规），下方 200 mm 有电气桥架（spec=2 排除）
        stub.names.insert(RefU64(5), "/1FLOOR-HOLE-EE01".into());
        stub.specs.insert(RefU64(50), 2); // 电气桥架
        stub.specs.insert(RefU64(51), 1); // 非电气管道
        let e61 = entries_of(&[
            bbox(5, "HOLE", [0.0, 0.0, 3000.0], [600.0, 400.0, 3200.0]),
            bbox(50, "CTRAY", [0.0, 0.0, 2700.0], [600.0, 400.0, 2800.0]), // 电气排除
            bbox(51, "TUBE", [650.0, 0.0, 2300.0], [750.0, 400.0, 2400.0]), // 外扩 100 命中，距 600 < 1000
        ]);
        let r61_res = evaluate(r61, &e61, &HashMap::new(), &stub);
        assert_eq!(r61_res.violation_total, 1);
        assert_eq!(r61_res.violations[0].target.refno, RefU64(51));
    }

    #[test]
    fn layout_013_gas_root_valve_and_elec_003_004_011_tray_vertical_clearances() {
        let r13 = select_rules(Some(&["layout-013".to_string()])).0[0];
        let r3 = select_rules(Some(&["elec-003".to_string()])).0[0];
        let r4 = select_rules(Some(&["elec-004".to_string()])).0[0];
        let r11 = select_rules(Some(&["elec-011".to_string()])).0[0];

        let mut stub = attrs();
        // layout-013: 气体根阀 1 距上板底 1500 < 2000 → 违规；2 距 2200 → 通过；液体根阀 3 排除
        stub.attrs.insert((RefU64(1), ":YKSX"), "1RCP001MP".into());
        stub.attrs.insert((RefU64(1), ":ZD_FLUID"), "GAS".into());
        stub.attrs.insert((RefU64(2), ":YKSX"), "1RCP002MP".into());
        stub.attrs.insert((RefU64(2), ":ZD_FLUID"), "蒸汽".into());
        stub.attrs.insert((RefU64(3), ":YKSX"), "1RCP003MP".into());
        stub.attrs.insert((RefU64(3), ":ZD_FLUID"), "WATER".into());
        let g_entries = entries_of(&[
            bbox(1, "VALV", [0.0, 0.0, 1450.0], [50.0, 50.0, 1500.0]),
            bbox(2, "VALV", [300.0, 0.0, 750.0], [350.0, 50.0, 800.0]),
            bbox(3, "VALV", [600.0, 0.0, 2500.0], [650.0, 50.0, 2550.0]),
            bbox(
                10,
                "FLOOR",
                [-100.0, -100.0, 3000.0],
                [800.0, 200.0, 3200.0],
            ),
        ]);
        let r13_res = evaluate(r13, &g_entries, &HashMap::new(), &stub);
        assert_eq!(r13_res.source_items, 2);
        assert_eq!(r13_res.violation_total, 1);
        assert_eq!(r13_res.violations[0].source.refno, RefU64(1));

        // elec-003 (MV/LV 底到底 ≥250) & elec-004 (C/M 底到底 ≥200)
        for id in 20u64..=23 {
            stub.brans.insert(RefU64(id), RefU64(9800 + id));
        }
        stub.names.insert(RefU64(20), "/MV-CO-01".into());
        stub.names.insert(RefU64(21), "/LV-CO-02".into());
        stub.names.insert(RefU64(22), "/C-YE-01".into());
        stub.names.insert(RefU64(23), "/M-YE-02".into());
        let tray_entries = entries_of(&[
            bbox(20, "CTRAY", [0.0, 0.0, 1000.0], [1000.0, 300.0, 1100.0]),
            bbox(21, "CTRAY", [0.0, 0.0, 1200.0], [1000.0, 300.0, 1300.0]), // 底到底 200 < 250 → 003 违规
            bbox(22, "CTRAY", [2000.0, 0.0, 1000.0], [3000.0, 300.0, 1100.0]),
            bbox(23, "CTRAY", [2000.0, 0.0, 1150.0], [3000.0, 300.0, 1250.0]), // 底到底 150 < 200 → 004 违规
        ]);
        assert_eq!(
            evaluate(r3, &tray_entries, &HashMap::new(), &stub).violation_total,
            1
        );
        assert_eq!(
            evaluate(r4, &tray_entries, &HashMap::new(), &stub).violation_total,
            1
        );

        // elec-011: 桥架底 z=2300 距 PATH BOX 顶 z=2200 仅 100 < 200 → 违规
        stub.ancestors
            .insert((RefU64(30), "SITE"), (RefU64(9900), "/1SITE-PATH".into()));
        let path_entries = entries_of(&[
            bbox(20, "CTRAY", [0.0, 0.0, 2300.0], [1000.0, 300.0, 2400.0]),
            bbox(30, "BOX", [0.0, 0.0, 0.0], [1000.0, 800.0, 2200.0]),
        ]);
        assert_eq!(
            evaluate(r11, &path_entries, &HashMap::new(), &stub).violation_total,
            1
        );
    }

    #[test]
    fn elec_014_016_transformers_and_elec_025_embedded_plate_clearances() {
        let r14 = select_rules(Some(&["elec-014".to_string()])).0[0];
        let r16 = select_rules(Some(&["elec-016".to_string()])).0[0];
        let r25 = select_rules(Some(&["elec-025".to_string()])).0[0];

        let mut stub = attrs();
        stub.names.insert(RefU64(1), "/1LHA001TR".into());
        stub.names.insert(RefU64(2), "/1LHA002TR".into());
        stub.names.insert(RefU64(3), "/1ELEC-EMBED-01".into());
        let entries = entries_of(&[
            bbox(1, "EQUI", [0.0, 0.0, 0.0], [1000.0, 1000.0, 2000.0]),
            bbox(2, "EQUI", [1600.0, 0.0, 0.0], [2600.0, 1000.0, 2000.0]), // 两变压器距 600 < 800 → 016 违规
            bbox(10, "WALL", [-600.0, -500.0, 0.0], [-500.0, 1500.0, 3000.0]), // 距 1 为 500 < 800 → 014 违规
            bbox(3, "PANE", [5000.0, 0.0, 1000.0], [5200.0, 200.0, 1020.0]),
            bbox(11, "HOLE", [5300.0, 0.0, 1000.0], [5500.0, 200.0, 1020.0]), // 距埋件 100 < 150 → 025 违规
        ]);
        assert_eq!(
            evaluate(r14, &entries, &HashMap::new(), &stub).violation_total,
            1
        );
        assert_eq!(
            evaluate(r16, &entries, &HashMap::new(), &stub).violation_total,
            1
        );
        assert_eq!(
            evaluate(r25, &entries, &HashMap::new(), &stub).violation_total,
            1
        );
    }

    fn rule_by_id(id: &str) -> &'static RuleSpec {
        RULES.iter().find(|r| r.id == id).expect("builtin rule")
    }

    fn cand(refno: u64, noun: &str, measured: f32) -> Candidate {
        Candidate {
            refno: RefU64(refno),
            noun: noun.to_string(),
            measured,
            pad_mm: 0.0,
            same_owner_branch_junction: false,
        }
    }

    fn finding(refno: u64, threshold_mm: f64, candidates: Vec<Candidate>) -> Finding {
        Finding {
            source_refno: RefU64(refno),
            source_noun: "ELBO".to_string(),
            source_pad_mm: 0.0,
            threshold_mm,
            candidates,
        }
    }

    fn raw_of(id: &str, findings: Vec<Finding>) -> RawRuleResult {
        RawRuleResult {
            rule: *rule_by_id(id),
            source_items: findings.len(),
            target_items: 0,
            findings,
        }
    }

    fn exact_of(pairs: &[(u64, u64, precise::ExactOutcome)]) -> precise::ExactMap {
        pairs
            .iter()
            .map(|&(source, target, outcome)| {
                (
                    (
                        precise::Side::of(RefU64(source), "ELBO"),
                        precise::Side::of(RefU64(target), "PANE"),
                    ),
                    outcome,
                )
            })
            .collect()
    }

    #[test]
    fn precise_refinable_covers_min_clearance_rules_only() {
        assert!(precise_refinable(rule_by_id("layout-001")));
        assert!(precise_refinable(rule_by_id("hyd-001-2")));
        assert!(precise_refinable(rule_by_id("layout-004")));
        assert!(!precise_refinable(rule_by_id("hvac-005")), "Lte 上限规则不复核");
        assert!(
            !precise_refinable(rule_by_id("elec-009")),
            "斜上方取高差的口径不复核"
        );
        assert!(
            rules_catalog()
                .iter()
                .any(|row| row.id == "layout-001" && row.precise_refinable)
        );
    }

    #[test]
    fn evaluate_raw_precise_keeps_every_failing_candidate_in_order() {
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "WALL", [60.0, 0.0, 0.0], [70.0, 10.0, 10.0]),
            bbox(3, "PANE", [-5_000.0, -5_000.0, -5_000.0], [5_000.0, 5_000.0, 5_000.0]),
            bbox(4, "WALL", [80.0, 50.0, 0.0], [90.0, 60.0, 10.0]),
        ]);
        let rule = rule_by_id("layout-001");
        let aabb = evaluate_raw(rule, &entries, &HashMap::new(), &HashMap::new(), &attrs(), false);
        assert_eq!(aabb.findings.len(), 1);
        let nearest: Vec<u64> = aabb.findings[0].candidates.iter().map(|c| c.refno.0).collect();
        assert_eq!(nearest, vec![3], "缺省口径只留最近的一个");
        let all = evaluate_raw(rule, &entries, &HashMap::new(), &HashMap::new(), &attrs(), true);
        let failing: Vec<u64> = all.findings[0].candidates.iter().map(|c| c.refno.0).collect();
        assert_eq!(
            failing,
            vec![3, 2, 4],
            "精确口径留下全部不过阈值的候选，按 AABB 实测升序"
        );
    }

    #[test]
    fn precise_clears_false_positive_when_exact_distance_passes() {
        let raw = raw_of("layout-001", vec![finding(1, 100.0, vec![cand(3, "PANE", 0.0)])]);
        let exact = exact_of(&[(1, 3, precise::ExactOutcome::Beyond(101.0))]);
        let result = finalize(raw, Some(&exact));
        assert_eq!(result.violation_total, 0);
        let stats = result.precise.expect("precise stats");
        assert!(stats.refinable);
        assert_eq!(
            (stats.aabb_findings, stats.candidates, stats.exact, stats.cleared),
            (1, 1, 1, 1)
        );
    }

    #[test]
    fn precise_falls_through_to_next_candidate_and_reports_exact_value() {
        // 最近的巨盒（AABB 0 mm）精确距 1060 mm 清掉；下一面墙精确距 40 mm 仍是真违规。
        let raw = raw_of(
            "layout-001",
            vec![finding(1, 100.0, vec![cand(3, "PANE", 0.0), cand(2, "WALL", 30.0)])],
        );
        let exact = exact_of(&[
            (1, 3, precise::ExactOutcome::distance(1_060.0)),
            (1, 2, precise::ExactOutcome::distance(40.0)),
        ]);
        let result = finalize(raw, Some(&exact));
        assert_eq!(result.violation_total, 1);
        let violation = &result.violations[0];
        assert_eq!(violation.target.refno.0, 2);
        assert!((violation.measured_mm - 40.0).abs() < 1e-3);
        assert!((violation.margin_mm + 60.0).abs() < 1e-3);
        assert_eq!(violation.accuracy, ACCURACY_EXACT_SURFACE);
        assert_eq!(violation.exact_surface_mm, Some(40.0));
    }

    #[test]
    fn precise_keeps_aabb_violation_when_mesh_is_unavailable() {
        let raw = raw_of("layout-001", vec![finding(1, 100.0, vec![cand(3, "PANE", 0.0)])]);
        let result = finalize(raw, Some(&precise::ExactMap::new()));
        assert_eq!(result.violation_total, 1);
        assert_eq!(result.violations[0].accuracy, ACCURACY_AABB);
        assert_eq!(result.violations[0].exact_surface_mm, None);
        assert_eq!(result.precise.expect("precise stats").unavailable, 1);
    }

    #[test]
    fn precise_subtracts_insulation_pads_and_keeps_strict_gt() {
        // hyd-001-2：Gt 100，源按 INSU 外扩 50 mm。精确距 150 → 净距 100，严格大于不成立，仍违规。
        let mut insulated = finding(1, 100.0, vec![cand(3, "PANE", 0.0)]);
        insulated.source_pad_mm = 50.0;
        let kept = finalize(
            raw_of("hyd-001-2", vec![insulated.clone()]),
            Some(&exact_of(&[(1, 3, precise::ExactOutcome::distance(150.0))])),
        );
        assert_eq!(kept.violation_total, 1);
        assert!((kept.violations[0].measured_mm - 100.0).abs() < 1e-3);
        let cleared = finalize(
            raw_of("hyd-001-2", vec![insulated]),
            Some(&exact_of(&[(1, 3, precise::ExactOutcome::distance(150.5))])),
        );
        assert_eq!(cleared.violation_total, 0);
    }

    #[test]
    fn precise_vertical_metric_only_clears_and_keeps_its_own_measure() {
        // layout-004 竖向净空：精确外表面距只用来剔除，保留的违规仍报 AABB 竖向实测。
        let kept = finalize(
            raw_of("layout-004", vec![finding(1, 300.0, vec![cand(3, "PANE", 120.0)])]),
            Some(&exact_of(&[(1, 3, precise::ExactOutcome::distance(150.0))])),
        );
        assert_eq!(kept.violation_total, 1);
        assert!((kept.violations[0].measured_mm - 120.0).abs() < 1e-3);
        assert_eq!(kept.violations[0].accuracy, ACCURACY_AABB);
        assert_eq!(kept.violations[0].exact_surface_mm, Some(150.0));
        let cleared = finalize(
            raw_of("layout-004", vec![finding(1, 300.0, vec![cand(3, "PANE", 120.0)])]),
            Some(&exact_of(&[(1, 3, precise::ExactOutcome::Beyond(301.0))])),
        );
        assert_eq!(cleared.violation_total, 0);
    }

    #[test]
    fn precise_leaves_non_refinable_rules_untouched() {
        let result = finalize(
            raw_of("hvac-005", vec![finding(1, 100.0, vec![cand(3, "PANE", 400.0)])]),
            Some(&exact_of(&[(1, 3, precise::ExactOutcome::Beyond(101.0))])),
        );
        assert_eq!(result.violation_total, 1);
        assert_eq!(result.violations[0].accuracy, ACCURACY_AABB);
        let stats = result.precise.expect("precise stats");
        assert!(!stats.refinable);
        assert_eq!(stats.candidates, 0);
    }

    #[test]
    fn precise_dedups_pairs_after_refinement() {
        // layout-005 互检：(1,2) 与 (2,1) 归并成一对无序请求，复核后只报一条，且 aabb = cleared + dedup_merged + kept。
        let raws = vec![raw_of(
            "layout-005",
            vec![
                finding(1, 50.0, vec![cand(2, "TUBE", 0.0)]),
                finding(2, 50.0, vec![cand(1, "TUBE", 0.0)]),
            ],
        )];
        let (requests, capped) = collect_precise_requests(&raws, 100);
        assert_eq!(requests.len(), 1, "双向互检归并为单一无序候选对");
        assert!(capped.is_empty());

        let exact = exact_of(&[(1, 2, precise::ExactOutcome::distance(10.0))]);
        let result = finalize(raws.into_iter().next().unwrap(), Some(&exact));
        assert_eq!(result.violation_total, 1);
        assert_eq!(result.violations[0].accuracy, ACCURACY_EXACT_SURFACE);
        let stats = result.precise.expect("precise stats");
        assert_eq!(
            (stats.aabb_findings, stats.cleared, stats.dedup_merged, stats.kept),
            (2, 0, 1, 1)
        );
    }

    #[test]
    fn dedup_pairs_preserves_secondary_violation_when_nearest_pair_already_reported() {
        // B 最近违例是 A (10 mm，已由 A->B 报出)，次近还违例 D (15 mm)，而 D 最近违例是 E (5 mm，报 D->E)：
        // B 不能因 B->A 被去重而漏掉与 D 的 15 mm 真违规。
        let rule = rule_by_id("layout-005");
        let mut stub = attrs();
        for (item, bran) in [(1, 9001), (2, 9002), (4, 9004), (5, 9005)] {
            stub.brans.insert(RefU64(item), RefU64(bran));
        }
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "TUBE", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),   // 距 1 为 10 mm
            bbox(4, "TUBE", [45.0, 0.0, 0.0], [55.0, 10.0, 10.0]),   // 距 2 为 15 mm，距 1 为 35 mm (<50)
            bbox(5, "TUBE", [60.0, 0.0, 0.0], [70.0, 10.0, 10.0]),   // 距 4 为 5 mm
        ]);
        let result = evaluate(rule, &entries, &HashMap::new(), &stub);
        let reported_pairs: HashSet<(u64, u64)> = result
            .violations
            .iter()
            .map(|v| {
                let (a, b) = (v.source.refno.0, v.target.refno.0);
                if a < b { (a, b) } else { (b, a) }
            })
            .collect();
        assert!(reported_pairs.contains(&(1, 2)));
        assert!(reported_pairs.contains(&(4, 5)));
        assert!(reported_pairs.contains(&(2, 4)), "次近违规 (2,4) 不应被 (2,1) 反向去重吞掉");
    }

    #[test]
    fn site_zone_scope_narrows_only_source_items_and_keeps_external_targets() {
        use std::str::FromStr;
        let mut stub = attrs();
        let site_in = RefU64::from_str("24381_100").unwrap();
        let zone_in = RefU64::from_str("24381_200").unwrap();
        let equi_bad = RefU64::from_str("24381_999").unwrap();
        stub.nouns.insert(site_in, "SITE".into());
        stub.nouns.insert(zone_in, "ZONE".into());
        stub.nouns.insert(equi_bad, "EQUI".into());
        // 管 1 在 ZONE 24381_200 内；管 2 在另一区域（不在范围内），但与管 1 相距 10 mm < 50 mm；管 3 在范围外距墙近。
        stub.brans.insert(RefU64(1), RefU64(9001));
        stub.brans.insert(RefU64(2), RefU64(9002));
        stub.brans.insert(RefU64(3), RefU64(9003));
        stub.ancestors
            .insert((RefU64(1), "ZONE"), (zone_in, "/Z-IN".into()));
        stub.ancestors
            .insert((RefU64(2), "ZONE"), (RefU64(201), "/Z-OUT".into()));
        stub.ancestors
            .insert((RefU64(3), "SITE"), (RefU64(101), "/S-OUT".into()));

        let parsed = parse_scope_refnos(Some("24381_200, 24381/999")).unwrap().unwrap();
        let scope = resolve_site_zone_scope(&parsed, &stub);
        assert_eq!(scope.applied, vec![zone_in.to_pdms_str()]);
        assert_eq!(scope.warnings.len(), 1, "非 SITE/ZONE 节点产生告警");
        assert!(parse_scope_refnos(Some("not-a-refno")).is_err());

        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "TUBE", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
            bbox(3, "TUBE", [500.0, 0.0, 0.0], [510.0, 10.0, 10.0]),
            bbox(4, "WALL", [520.0, 0.0, 0.0], [530.0, 10.0, 10.0]), // 范围外的墙靠近范围外的管 3
            bbox(5, "WALL", [30.0, 0.0, 0.0], [40.0, 10.0, 10.0]),   // 范围外的墙靠近范围内的管 1（距 20 < 100）
        ]);

        // 1) layout-001（管对墙）：只评测 ZONE 200 内的管 1，范围外的墙 5 照常参与比对；范围外的管 3 不报
        let raw_wall = evaluate_raw_scoped(
            rule_by_id("layout-001"),
            &entries,
            &HashMap::new(),
            &HashMap::new(),
            &stub,
            false,
            Some(&scope),
            &ScopeNamingConfig::default(),
        );
        let wall_res = finalize(raw_wall, None);
        assert_eq!(wall_res.source_items, 1);
        assert_eq!(wall_res.violation_total, 1);
        assert_eq!(wall_res.violations[0].source.refno, RefU64(1));
        assert_eq!(wall_res.violations[0].target.refno, RefU64(5));

        // 2) layout-005（SameAsSource 管对管）：源收窄为管 1，但范围外的邻管 2 仍在目标集里，边界碰撞照报
        let raw_pipe = evaluate_raw_scoped(
            rule_by_id("layout-005"),
            &entries,
            &HashMap::new(),
            &HashMap::new(),
            &stub,
            false,
            Some(&scope),
            &ScopeNamingConfig::default(),
        );
        let pipe_res = finalize(raw_pipe, None);
        assert_eq!(pipe_res.source_items, 1);
        assert_eq!(pipe_res.target_items, 3);
        assert_eq!(pipe_res.violation_total, 1);
        assert_eq!(pipe_res.violations[0].target.refno, RefU64(2));
    }

    #[test]
    fn same_pipe_branch_fitting_junction_touching_is_exempt_while_parallel_run_still_reports() {
        let rule = rule_by_id("layout-005");
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), RefU64(9001));
        stub.brans.insert(RefU64(2), RefU64(9002));
        stub.brans.insert(RefU64(3), RefU64(9003));
        stub.ancestors
            .insert((RefU64(9001), "PIPE"), (RefU64(5000), "/P-A".into()));
        stub.ancestors
            .insert((RefU64(9002), "PIPE"), (RefU64(5000), "/P-A".into()));
        stub.ancestors
            .insert((RefU64(9003), "PIPE"), (RefU64(5001), "/P-B".into()));

        let entries_touch = entries_of(&[
            bbox(1, "TEE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "TUBE", [10.5, 0.0, 0.0], [20.0, 10.0, 10.0]),
            bbox(3, "TUBE", [-50.0, 0.0, 0.0], [-40.0, 10.0, 10.0]),
        ]);
        let res_touch = evaluate(rule, &entries_touch, &HashMap::new(), &stub);
        assert_eq!(res_touch.violation_total, 1);
        let mut pair = [
            res_touch.violations[0].source.refno.0,
            res_touch.violations[0].target.refno.0,
        ];
        pair.sort_unstable();
        assert_eq!(pair, [1, 3], "同 PIPE 分支件相碰免报，异 PIPE 真违规照报");

        let entries_parallel = entries_of(&[
            bbox(1, "TEE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "TUBE", [40.0, 0.0, 0.0], [50.0, 10.0, 10.0]),
        ]);
        assert_eq!(
            evaluate(rule, &entries_parallel, &HashMap::new(), &stub).violation_total,
            1
        );

        let entries_overlap_aabb = entries_of(&[
            bbox(1, "TEE", [0.0, 0.0, 0.0], [20.0, 20.0, 20.0]),
            bbox(2, "TUBE", [15.0, 0.0, 0.0], [35.0, 20.0, 20.0]),
        ]);
        let raw_precise =
            evaluate_raw(rule, &entries_overlap_aabb, &HashMap::new(), &HashMap::new(), &stub, true);
        let exact_parallel: precise::ExactMap = [(
            precise::canonical_pair(
                precise::Side::of(RefU64(1), "TEE"),
                precise::Side::of(RefU64(2), "TUBE"),
            ),
            precise::ExactOutcome::distance(30.0),
        )]
        .into_iter()
        .collect();
        let refined_parallel = finalize(raw_precise.clone(), Some(&exact_parallel));
        assert_eq!(refined_parallel.violation_total, 1, "精确距 30 mm > 1 mm，不能因 AABB=0 被误免");

        let exact_touch: precise::ExactMap = [(
            precise::canonical_pair(
                precise::Side::of(RefU64(1), "TEE"),
                precise::Side::of(RefU64(2), "TUBE"),
            ),
            precise::ExactOutcome::distance(0.0),
        )]
        .into_iter()
        .collect();
        let refined_touch = finalize(raw_precise, Some(&exact_touch));
        assert_eq!(refined_touch.violation_total, 0, "精确距 0 mm ≤ 1 mm，免报");
    }

    #[test]
    fn partial_refinement_prioritizes_tightest_pairs_and_tracks_capped_candidates() {
        let raws = vec![raw_of(
            "layout-001",
            vec![
                finding(1, 100.0, vec![cand(10, "PANE", 40.0)]),
                finding(2, 100.0, vec![cand(11, "PANE", 0.0)]),
                finding(3, 100.0, vec![cand(12, "PANE", 80.0)]),
            ],
        )];
        let (requests, capped) = collect_precise_requests(&raws, 2);
        assert_eq!(requests.len(), 2);
        assert_eq!(capped.len(), 1);
        assert_eq!(capped[0], precise::canonical_pair(
            precise::Side::of(RefU64(3), "ELBO"),
            precise::Side::of(RefU64(12), "PANE"),
        ));

        let mut map = exact_of(&[
            (2, 11, precise::ExactOutcome::Beyond(101.0)),
            (1, 10, precise::ExactOutcome::distance(55.0)),
        ]);
        for pair in capped {
            map.insert(pair, precise::ExactOutcome::Capped);
        }
        let result = finalize(raws.into_iter().next().unwrap(), Some(&map));
        let stats = result.precise.expect("precise stats");
        assert_eq!(
            (stats.aabb_findings, stats.exact, stats.capped, stats.cleared, stats.kept),
            (3, 2, 1, 1, 2)
        );
    }

    #[test]
    fn aabb_mode_omits_precise_stats() {
        let result = finalize(
            raw_of("layout-001", vec![finding(1, 100.0, vec![cand(3, "PANE", 0.0)])]),
            None,
        );
        assert!(result.precise.is_none());
        assert_eq!(result.violation_total, 1);
        assert_eq!(result.violations[0].accuracy, ACCURACY_AABB);
    }

    fn linked_pipes() -> StubAttrs {
        let mut stub = attrs();
        stub.brans.insert(RefU64(1), RefU64(9000));
        stub.brans.insert(RefU64(3), RefU64(9001));
        stub.brans.insert(RefU64(4), RefU64(9002));
        stub
    }

    #[test]
    fn bran_head_linked_to_the_other_bran_is_not_a_clearance_violation() {
        // layout-005：支管 BRAN 9001 的 HREF 指向主管 BRAN 9000，接口处两件相距 10 mm < 50 不算违规。
        let rule = rule_by_id("layout-005");
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(3, "ELBO", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
        ]);
        let mut stub = linked_pipes();
        assert_eq!(evaluate(rule, &entries, &HashMap::new(), &stub).violation_total, 1);
        stub.attrs
            .insert((RefU64(9001), "HREF"), RefU64(9000).to_pdms_str());
        assert_eq!(evaluate(rule, &entries, &HashMap::new(), &stub).violation_total, 0);
    }

    #[test]
    fn bran_tail_linked_to_the_other_element_is_not_a_clearance_violation() {
        let rule = rule_by_id("layout-005");
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(3, "ELBO", [20.0, 0.0, 0.0], [30.0, 10.0, 10.0]),
        ]);
        let mut stub = linked_pipes();
        stub.attrs
            .insert((RefU64(9000), "TREF"), RefU64(3).to_pdms_str());
        assert_eq!(evaluate(rule, &entries, &HashMap::new(), &stub).violation_total, 0);
    }

    #[test]
    fn linked_neighbor_does_not_mask_an_unlinked_violation() {
        // 管 1 与相连的支管件 3 贴合（排除），与不相连的管 4 相距 40 mm < 50 仍违规；3 与 4 相距 50 mm 过阈值。
        let rule = rule_by_id("layout-005");
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(3, "ELBO", [10.0, 0.0, 0.0], [20.0, 10.0, 10.0]),
            bbox(4, "TUBE", [-50.0, 0.0, 0.0], [-40.0, 10.0, 10.0]),
        ]);
        let mut stub = linked_pipes();
        stub.attrs
            .insert((RefU64(9001), "HREF"), RefU64(9000).to_pdms_str());
        let result = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(result.violation_total, 1);
        let mut pair = [result.violations[0].source.refno.0, result.violations[0].target.refno.0];
        pair.sort_unstable();
        assert_eq!(pair, [1, 4]);
        let raw = evaluate_raw(rule, &entries, &HashMap::new(), &HashMap::new(), &stub, true);
        let from_1: Vec<u64> = raw
            .findings
            .iter()
            .filter(|f| f.source_refno.0 == 1)
            .flat_map(|f| f.candidates.iter().map(|c| c.refno.0))
            .collect();
        assert_eq!(from_1, vec![4], "精确口径圈候选时同样排除相连件");
    }

    #[test]
    fn equipment_rules_see_equipment_through_member_primitives() {
        // 设备在空间树上没有自己的条目：变压器 /T1-TR 的几何是名下的 CYLI 10 与 BOX 11。
        let rule = rule_by_id("elec-014");
        let gap = (rule.threshold_mm / 2.0) as f32;
        let entries = entries_of(&[
            bbox(10, "CYLI", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(11, "BOX", [10.0, 0.0, 0.0], [20.0, 10.0, 10.0]),
            bbox(2, "WALL", [20.0 + gap, 0.0, 0.0], [30.0 + gap, 10.0, 10.0]),
        ]);
        let mut stub = attrs();
        stub.names.insert(RefU64(100), "/T1-TR".to_string());
        for member in [10, 11] {
            stub.ancestors
                .insert((RefU64(member), "EQUI"), (RefU64(100), "/T1-TR".to_string()));
        }
        let unions = equipment_unions(&entries, &stub);
        let merged = unions.get(&RefU64(100)).expect("equipment union");
        assert_eq!((merged.mins.x, merged.maxs.x), (0.0, 20.0));
        let result = evaluate(rule, &entries, &HashMap::new(), &stub);
        assert_eq!(result.violation_total, 1);
        assert_eq!(result.violations[0].source.refno.0, 100);
        assert_eq!(result.violations[0].source.noun, "EQUI");
        assert_eq!(result.violations[0].target.refno.0, 2);
    }

    #[test]
    fn equipment_rules_collect_every_noun_so_member_primitives_are_available() {
        assert!(rule_needs_equipment(rule_by_id("elec-014")));
        assert!(!rule_needs_equipment(rule_by_id("layout-001")));
        assert!(all_nouns(&[rule_by_id("elec-014")]).is_none());
        assert!(all_nouns(&[rule_by_id("layout-001")]).is_some());
    }

    #[test]
    fn instrument_tubing_bran_follows_insthb_site_and_itub_zone() {
        let mut stub = attrs();
        stub.ancestors
            .insert((RefU64(9000), "ZONE"), (RefU64(80), "/1RCP-ITUB".to_string()));
        stub.ancestors
            .insert((RefU64(9000), "SITE"), (RefU64(81), "/1RCP-INSTHB".to_string()));
        stub.ancestors
            .insert((RefU64(9001), "ZONE"), (RefU64(82), "/1RCP-PIPE".to_string()));
        assert!(is_instrument_tubing_bran(RefU64(9000), &stub));
        assert!(!is_instrument_tubing_bran(RefU64(9001), &stub));
    }

    #[test]
    fn copy_names_follow_the_e3d_copy_prefix() {
        assert!(is_copy_name("/Copy-of-1RCS384MP-YK/308VP"));
        assert!(is_copy_name("Copy-(2)-of-1RCV0111"));
        assert!(!is_copy_name("/1RCV0111A-60.3-TMC-R58-R230/B1"));
        assert!(!is_copy_name("/Copy-(x)-of-A"));
        assert!(!is_copy_name("/Copy-()-of-A"));
        assert!(!is_copy_name("/Copyright-of-A"));
    }

    #[test]
    fn violations_touching_a_copy_are_tagged_without_changing_the_verdict() {
        let mut stub = attrs();
        stub.ancestors.insert(
            (RefU64(1), "BRAN"),
            (RefU64(10), "/Copy-(2)-of-1RCV0111A/B1".to_string()),
        );
        stub.ancestors
            .insert((RefU64(2), "BRAN"), (RefU64(20), "/1RCV0111A/B1".to_string()));
        stub.ancestors
            .insert((RefU64(5), "PIPE"), (RefU64(50), "/Copy-of-1RCS0064".to_string()));
        stub.names.insert(RefU64(3), "/Copy-of-VALVE-7".to_string());
        let copies = copy_named_refnos(
            &[RefU64(1), RefU64(2), RefU64(3), RefU64(4), RefU64(5)],
            &stub,
        );
        assert_eq!(copies, HashSet::from([RefU64(1), RefU64(3), RefU64(5)]));

        let rules = select_rules(Some(&["layout-001".to_string()])).0;
        let entries = entries_of(&[
            bbox(1, "TUBE", [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]),
            bbox(2, "WALL", [90.0, 0.0, 0.0], [100.0, 10.0, 10.0]),
        ]);
        let mut results = vec![evaluate(rules[0], &entries, &HashMap::new(), &stub)];
        assert!(!results[0].violations[0].copy_named);
        assert!(serde_json::to_value(&results[0].violations[0]).unwrap()["copy_named"].is_null());

        tag_copy_named(&mut results, &copies);
        assert_eq!(results[0].violation_total, 1);
        assert!((results[0].violations[0].measured_mm - 80.0).abs() < 1e-3);
        assert!(results[0].violations[0].copy_named);
        assert_eq!(
            serde_json::to_value(&results[0].violations[0]).unwrap()["copy_named"],
            serde_json::Value::Bool(true)
        );
    }

    #[test]
    fn rule_catalog_and_results_expose_exact_and_related_rule_relations() {
        let catalog = rules_catalog();
        let r022 = catalog.iter().find(|r| r.id == "layout-022").unwrap();
        let r023 = catalog.iter().find(|r| r.id == "layout-023").unwrap();
        assert_eq!(
            r022.relation.map(|x| (x.kind, x.peer_id, x.is_secondary)),
            Some(("exact", "layout-023", false))
        );
        assert_eq!(
            r023.relation.map(|x| (x.kind, x.peer_id, x.is_secondary)),
            Some(("exact", "layout-022", true))
        );
        let r001 = catalog.iter().find(|r| r.id == "layout-001").unwrap();
        assert_eq!(
            r001.relation.map(|x| (x.kind, x.peer_id)),
            Some(("related", "hyd-001-2"))
        );
        // 方向相反的 layout-004 与 hyd-005、以及传感器约束相反的 inst-013 与 inst-019 不得标记为等价/关联重报
        assert!(rule_relation_of("layout-004").is_none());
        assert!(rule_relation_of("hyd-005").is_none());
        assert!(rule_relation_of("inst-013").is_none());
        assert!(rule_relation_of("inst-019").is_none());
    }

    #[test]
    fn pipe_and_hvac_flange_rules_do_not_cross_report_between_disciplines() {
        let mut st = attrs();
        // 法兰 1 属工艺管道 PIPE 500；法兰 2（SJOI）属通风风管 HVAC 600；墙 10 距两者均为 20 mm < 50 mm
        st.ancestors
            .insert((RefU64(1), "PIPE"), (RefU64(500), "/1RCV001".into()));
        st.ancestors
            .insert((RefU64(2), "HVAC"), (RefU64(600), "/1CAM-HVAC".into()));
        let entries = entries_of(&[
            bbox(1, "FLAN", [0.0, 0.0, 0.0], [50.0, 50.0, 50.0]),
            bbox(2, "SJOI", [0.0, 200.0, 0.0], [50.0, 250.0, 50.0]),
            bbox(10, "WALL", [70.0, -100.0, 0.0], [120.0, 400.0, 500.0]),
        ]);
        let r_layout = select_rules(Some(&["layout-002".to_string()])).0[0];
        let r_hyd = select_rules(Some(&["hyd-001-3".to_string()])).0[0];
        let r_hvac = select_rules(Some(&["hvac-002".to_string()])).0[0];

        let res_layout = evaluate(r_layout, &entries, &HashMap::new(), &st);
        let res_hyd = evaluate(r_hyd, &entries, &HashMap::new(), &st);
        let res_hvac = evaluate(r_hvac, &entries, &HashMap::new(), &st);

        assert_eq!(res_layout.violation_total, 1);
        assert_eq!(res_layout.violations[0].source.refno, RefU64(1));
        assert_eq!(res_hyd.violation_total, 1);
        assert_eq!(res_hyd.violations[0].source.refno, RefU64(1));
        assert_eq!(res_hvac.violation_total, 1);
        assert_eq!(res_hvac.violations[0].source.refno, RefU64(2));
    }

    #[test]
    fn memoized_element_attributes_queries_inner_at_most_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingAttrs {
            names: AtomicUsize,
            attrs: AtomicUsize,
            ancestors: AtomicUsize,
            brans: AtomicUsize,
            ispes: AtomicUsize,
        }
        impl ElementAttributes for CountingAttrs {
            fn dbnum_of(&self, _: RefU64) -> Option<u32> {
                Some(1)
            }
            fn name_of(&self, refno: RefU64) -> Option<String> {
                self.names.fetch_add(1, Ordering::Relaxed);
                Some(format!("/ITEM-{}", refno.0))
            }
            fn attr_string_of(&self, _refno: RefU64, key: &str) -> Option<String> {
                self.attrs.fetch_add(1, Ordering::Relaxed);
                (key == "INSU").then(|| "40".to_string())
            }
            fn ancestor_of_noun(&self, _refno: RefU64, noun: &str) -> Option<(RefU64, String)> {
                self.ancestors.fetch_add(1, Ordering::Relaxed);
                (noun == "SITE").then(|| (RefU64(900), "/1RCP-PIPE".to_string()))
            }
            fn branch_root_of(&self, _refno: RefU64) -> Option<RefU64> {
                self.brans.fetch_add(1, Ordering::Relaxed);
                Some(RefU64(800))
            }
            fn resolve_ispe_mm(&self, _: RefU64, _: Option<f64>, _: Option<f64>) -> Option<f32> {
                self.ispes.fetch_add(1, Ordering::Relaxed);
                Some(25.0)
            }
        }

        let inner = Arc::new(CountingAttrs {
            names: AtomicUsize::new(0),
            attrs: AtomicUsize::new(0),
            ancestors: AtomicUsize::new(0),
            brans: AtomicUsize::new(0),
            ispes: AtomicUsize::new(0),
        });
        let memo = MemoizedElementAttributes::new(inner.clone() as Arc<dyn ElementAttributes>);

        for _ in 0..10 {
            assert_eq!(memo.name_of(RefU64(1)).as_deref(), Some("/ITEM-1"));
            assert_eq!(memo.attr_string_of(RefU64(1), "INSU").as_deref(), Some("40"));
            assert_eq!(memo.attr_string_of(RefU64(1), "TEMP"), None);
            assert_eq!(memo.ancestor_of_noun(RefU64(1), "site").map(|x| x.0), Some(RefU64(900)));
            assert_eq!(memo.branch_root_of(RefU64(1)), Some(RefU64(800)));
            assert_eq!(memo.resolve_ispe_mm(RefU64(55), Some(120.0), Some(50.0)), Some(25.0));
        }

        assert_eq!(inner.names.load(Ordering::Relaxed), 1);
        assert_eq!(inner.attrs.load(Ordering::Relaxed), 2);
        assert_eq!(inner.ancestors.load(Ordering::Relaxed), 1);
        assert_eq!(inner.brans.load(Ordering::Relaxed), 1);
        assert_eq!(inner.ispes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn batch_eval_cache_matches_unmemoized_evaluate_raw_scoped_across_all_rules() {
        let mut st = attrs();
        // SITE 900 含管 1、法兰 2、风管 3、桥架 4；SITE 901 含管 5、设备 100（图元 6）、墙 10、板 11
        for id in [1u64, 2, 3, 4, 200] {
            st.ancestors
                .insert((RefU64(id), "SITE"), (RefU64(900), "/1CAM-HVACHB".into()));
        }
        for id in [5u64, 6, 10, 11, 100, 201] {
            st.ancestors
                .insert((RefU64(id), "SITE"), (RefU64(901), "/1RCV-PIPE".into()));
        }
        st.ancestors
            .insert((RefU64(1), "BRAN"), (RefU64(200), "/B200".into()));
        st.ancestors
            .insert((RefU64(2), "PIPE"), (RefU64(500), "/P500".into()));
        st.ancestors
            .insert((RefU64(3), "HVAC"), (RefU64(600), "/H600".into()));
        st.ancestors
            .insert((RefU64(4), "BRAN"), (RefU64(202), "/MV-TRAY-1".into()));
        st.ancestors
            .insert((RefU64(5), "BRAN"), (RefU64(201), "/B201".into()));
        st.ancestors
            .insert((RefU64(6), "EQUI"), (RefU64(100), "/T1-TR".into()));
        st.names.insert(RefU64(100), "/T1-TR".into());
        st.names.insert(RefU64(900), "/1CAM-HVACHB".into());
        st.attrs.insert((RefU64(200), "INSU"), "30".into());
        st.attrs.insert((RefU64(201), "TEMP"), "150".into());
        st.attrs.insert((RefU64(900), "TYPE"), "SITE".into());

        let entries = entries_of(&[
            bbox(1, "ELBO", [0.0, 0.0, 0.0], [40.0, 40.0, 40.0]),
            bbox(2, "FLAN", [60.0, 0.0, 0.0], [90.0, 40.0, 40.0]),
            bbox(3, "DUCT", [0.0, 80.0, 0.0], [50.0, 130.0, 50.0]),
            bbox(4, "FTUB", [0.0, 160.0, 0.0], [50.0, 200.0, 30.0]),
            bbox(5, "TUBE", [10.0, 10.0, 0.0], [50.0, 50.0, 40.0]),
            bbox(6, "BOX", [100.0, 0.0, 0.0], [160.0, 60.0, 80.0]),
            bbox(10, "WALL", [45.0, -50.0, 0.0], [55.0, 250.0, 300.0]),
            bbox(11, "FLOOR", [-50.0, -50.0, 60.0], [250.0, 250.0, 80.0]),
        ]);
        let mut tubes = HashMap::new();
        tubes.insert(
            RefU64(200),
            Aabb::new(Point::new(0.0, 0.0, 0.0), Point::new(42.0, 20.0, 20.0)),
        );
        tubes.insert(
            RefU64(201),
            Aabb::new(Point::new(20.0, 0.0, 0.0), Point::new(44.0, 20.0, 20.0)),
        );
        let equipment = equipment_unions(&entries, &st);
        let all_rules = select_rules(None).0;

        let scope = SiteZoneScope {
            sites: HashSet::from([RefU64(900)]),
            zones: HashSet::new(),
            applied: vec![RefU64(900).to_pdms_str()],
            warnings: Vec::new(),
        };

        let memo = MemoizedElementAttributes::new(Arc::new(st) as Arc<dyn ElementAttributes>);
        let scope_cfg = ScopeNamingConfig::default();
        for scope_opt in [None, Some(&scope)] {
            for precise_mode in [false, true] {
                let mut batch = BatchEvalCache::new(
                    &entries,
                    &tubes,
                    &equipment,
                    &memo,
                    scope_opt,
                    &scope_cfg,
                );
                for &rule in &all_rules {
                    let expected = finalize(
                        evaluate_raw_scoped(
                            rule,
                            &entries,
                            &tubes,
                            &equipment,
                            &memo,
                            precise_mode,
                            scope_opt,
                            &scope_cfg,
                        ),
                        None,
                    );
                    let actual = finalize(batch.evaluate_rule(rule, precise_mode), None);
                    assert_eq!(
                        serde_json::to_value(&actual).unwrap(),
                        serde_json::to_value(&expected).unwrap(),
                        "rule {} mismatch (scope={}, precise={precise_mode})",
                        rule.id,
                        scope_opt.is_some()
                    );
                }
            }
        }
    }

    #[test]
    fn example_rule_check_toml_parses_and_matches_defaults() {
        #[derive(Deserialize)]
        struct FullExampleToml {
            rooms: room_rules::RoomRuleConfig,
            scope_naming: ScopeNamingConfig,
        }
        let raw = include_str!("../../../scripts/templates/rule_check.example.toml");
        let parsed: FullExampleToml = toml::from_str(raw).expect("valid rule_check.example.toml");
        assert_eq!(parsed.scope_naming, ScopeNamingConfig::default());
        let def_rooms = room_rules::RoomRuleConfig::default();
        assert_eq!(parsed.rooms.cabinet_name_suffixes, def_rooms.cabinet_name_suffixes);
        assert_eq!(parsed.rooms.battery_name_keywords, def_rooms.battery_name_keywords);
        assert_eq!(parsed.rooms.transformer_name_suffixes, def_rooms.transformer_name_suffixes);
        assert_eq!(parsed.rooms.electrical_room_keywords, def_rooms.electrical_room_keywords);
    }

    #[test]
    fn h2o_liquid_root_valve_is_not_misclassified_as_gas_and_uses_spsp_fallback() {
        let mut st = attrs();
        st.brans.insert(RefU64(1), RefU64(10));
        st.attrs.insert((RefU64(1), "SPLN"), "1RCP005MP".into());
        st.attrs
            .insert((RefU64(10), ":MDSComment"), "ZD_FLUID=H2O;YKSX=1RCP005MP".into());
        st.attrs.insert((RefU64(10), "FUNC"), "H2O".into());
        st.attrs.insert((RefU64(10), "DUTY"), "LIQUID-WATER".into());

        st.brans.insert(RefU64(2), RefU64(20));
        st.attrs
            .insert((RefU64(2), "SPSP"), "YKSX=1RCP003MP;ZD_FLUID=GAS".into());
        st.attrs.insert((RefU64(20), "FUNC"), "GAS".into());

        let entries = entries_of(&[
            bbox(1, "VALV", [0.0, 0.0, 700.0], [200.0, 200.0, 1732.0]),
            bbox(2, "VALV", [500.0, 0.0, 1644.0], [700.0, 200.0, 2000.0]),
            bbox(3, "FLOOR", [-100.0, -100.0, -200.0], [1000.0, 1000.0, 0.0]),
            bbox(4, "FLOOR", [-100.0, -100.0, 3500.0], [1000.0, 1000.0, 3700.0]),
        ]);
        let rule12 = select_rules(Some(&["layout-012".to_string()])).0[0];
        let r12 = evaluate(rule12, &entries, &HashMap::new(), &st);
        assert_eq!(r12.violations.len(), 1);
        assert_eq!(r12.violations[0].source.refno, RefU64(1));

        let rule13 = select_rules(Some(&["layout-013".to_string()])).0[0];
        let r13 = evaluate(rule13, &entries, &HashMap::new(), &st);
        assert_eq!(r13.violations.len(), 1);
        assert_eq!(r13.violations[0].source.refno, RefU64(2));
    }

    #[test]
    fn olet_directed_clearance_resolves_pdms_ori_euler_ori_and_spsp_yksx_tags() {
        let mut st = attrs();
        // OLET 1: lateral +Y via PDMS ORI string, tag via :YKSX (SPLN must no longer be treated as YKSX)
        st.attrs.insert((RefU64(1), ":YKSX"), "1RCP021ST".into());
        st.attrs.insert((RefU64(1), "ORI"), "Y IS E AND Z IS N WRT /*".into());
        // OLET 2: lateral +Y via owner-chain Dabacon Euler angles:
        // owner Rz(90) * item Ry(90) * [0,0,1] = Rz(90) * [1,0,0] = [0,1,0] (+Y)
        st.owners.insert(RefU64(2), RefU64(200));
        st.attrs.insert((RefU64(200), "ORI"), "0,0,90".into());
        st.attrs.insert((RefU64(2), "SPSP"), "YKSX=1RCP022ST".into());
        st.attrs.insert((RefU64(2), "ORI"), "0,90,0".into());

        let entries = entries_of(&[
            bbox(1, "OLET", [0.0, 0.0, 1437.0], [126.0, 108.0, 1563.0]),
            bbox(10, "SCTN", [0.0, 258.0, 1437.0], [126.0, 458.0, 1563.0]),
            bbox(2, "OLET", [1000.0, 0.0, 1437.0], [1126.0, 108.0, 1563.0]),
            bbox(11, "SCTN", [1000.0, 258.0, 1437.0], [1126.0, 458.0, 1563.0]),
        ]);
        let rule24 = select_rules(Some(&["layout-024".to_string()])).0[0];
        let r24 = evaluate(rule24, &entries, &HashMap::new(), &st);
        assert_eq!(r24.violations.len(), 2);
        let refs: Vec<RefU64> = r24.violations.iter().map(|v| v.source.refno).collect();
        assert!(refs.contains(&RefU64(1)));
        assert!(refs.contains(&RefU64(2)));
    }

    #[test]
    fn resolve_cabinet_front_xy_ignores_numeric_euler_ori() {
        let mut st = attrs();
        st.attrs.insert((RefU64(1), "ORI"), "-90,0,0".into());
        st.attrs.insert((RefU64(2), "ORI"), "Y IS E AND Z IS N WRT /*".into());
        // Wide box (ext.x=1200 >= ext.y=600): default front should be [0, -1], not Euler [-1, 0]
        let box1 = Aabb::new(Point::new(0.0, 0.0, 0.0), Point::new(1200.0, 600.0, 2000.0));
        assert_eq!(
            resolve_cabinet_front_xy(&box1, RefU64(1), CABINET_DIR_ATTR_KEYS, &st),
            [0.0, -1.0]
        );
        // Explicit PDMS Z IS N string resolves to [0, 1]
        assert_eq!(
            resolve_cabinet_front_xy(&box1, RefU64(2), CABINET_DIR_ATTR_KEYS, &st),
            [0.0, 1.0]
        );
    }

    #[test]
    fn layout_006_catches_e3d_fbli_blind_flange_with_kd_and_skips_non_kd() {
        let mut st = attrs();
        st.names.insert(RefU64(1), "/RC-A-FBLI-KD-TRAP".into());
        st.names.insert(RefU64(2), "/RC-A-PCOM-NOKD-CTRL".into());
        st.brans.insert(RefU64(1), RefU64(10));
        st.brans.insert(RefU64(2), RefU64(10));

        let entries = entries_of(&[
            bbox(1, "FBLI", [0.0, 0.0, 0.0], [40.0, 100.0, 100.0]),
            bbox(2, "PCOM", [300.0, 0.0, 0.0], [340.0, 100.0, 100.0]),
        ]);
        let mut tubes = HashMap::new();
        tubes.insert(
            RefU64(20),
            Aabb::new(Point::new(0.0, 115.0, 0.0), Point::new(400.0, 172.0, 100.0)),
        );

        let rule06 = select_rules(Some(&["layout-006".to_string()])).0[0];
        let res = evaluate(rule06, &entries, &tubes, &st);
        let srcs: Vec<RefU64> = res.violations.iter().map(|v| v.source.refno).collect();
        assert!(
            srcs.contains(&RefU64(1)),
            "FBLI with KD in name at 15 mm from adjacent TUBI must fail layout-006"
        );
        assert!(
            !srcs.contains(&RefU64(2)),
            "PCOM without KD in name must be skipped by layout-006"
        );
    }

    #[test]
    fn layout_008_skips_series_valves_on_same_bran_and_flags_parallel_valves() {
        let mut st = attrs();
        // Series valves on same BRAN 10 (70 mm apart) must NOT fail layout-008
        st.brans.insert(RefU64(1), RefU64(10));
        st.brans.insert(RefU64(2), RefU64(10));
        // Parallel valve on BRAN 20 (70 mm from valve 1) MUST fail layout-008
        st.brans.insert(RefU64(3), RefU64(20));

        let entries = entries_of(&[
            bbox(1, "VALV", [0.0, 0.0, 0.0], [200.0, 200.0, 200.0]),
            bbox(2, "VALV", [290.0, 0.0, 0.0], [490.0, 200.0, 200.0]),
            bbox(3, "VALV", [0.0, 270.0, 0.0], [200.0, 470.0, 200.0]),
        ]);

        let rule08 = select_rules(Some(&["layout-008".to_string()])).0[0];
        let res = evaluate(rule08, &entries, &HashMap::new(), &st);
        assert_eq!(res.violations.len(), 1, "only cross-BRAN parallel pair fails: {:?}", res.violations);
        let pair = (res.violations[0].source.refno, res.violations[0].target.refno);
        assert!(pair == (RefU64(1), RefU64(3)) || pair == (RefU64(3), RefU64(1)));
    }

    #[test]
    fn olet_direction_reads_dir_kv_from_mds_comment_uda() {
        let mut st = attrs();
        st.attrs
            .insert((RefU64(1), ":MDSComment"), "YKSX=1RCP021ST;DIR=+Y".into());
        let entries = entries_of(&[
            bbox(1, "OLET", [0.0, 0.0, 1437.0], [126.0, 108.0, 1563.0]),
            bbox(10, "SCTN", [0.0, 258.0, 1437.0], [126.0, 458.0, 1563.0]),
        ]);
        let rule24 = select_rules(Some(&["layout-024".to_string()])).0[0];
        let res = evaluate(rule24, &entries, &HashMap::new(), &st);
        assert_eq!(res.violations.len(), 1, "OLET with :MDSComment DIR=+Y must resolve lateral +Y clearance");
    }

    #[test]
    fn layout_019_equi_skips_own_child_primitives_and_checks_external_targets() {
        let mut st = attrs();
        st.names.insert(RefU64(100), "/RC-A-EQUI-ACT-YC-PASS".into());
        st.names.insert(RefU64(200), "/RC-A-EQUI-ACT-YC-FAIL".into());
        st.ancestors
            .insert((RefU64(101), "EQUI"), (RefU64(100), "/RC-A-EQUI-ACT-YC-PASS".into()));
        st.ancestors
            .insert((RefU64(201), "EQUI"), (RefU64(200), "/RC-A-EQUI-ACT-YC-FAIL".into()));

        let entries = entries_of(&[
            // PASS EQUI (child BOX [0..400, 0..400, 0..600]) at 300 mm from external SCTN [0..400, 700..800, 0..600]
            bbox(101, "BOX", [0.0, 0.0, 0.0], [400.0, 400.0, 600.0]),
            bbox(110, "SCTN", [0.0, 700.0, 0.0], [400.0, 800.0, 600.0]),
            // FAIL EQUI (child BOX [2000..2400, 0..400, 0..600]) at 150 mm from external SCTN [2000..2400, 550..650, 0..600]
            bbox(201, "BOX", [2000.0, 0.0, 0.0], [2400.0, 400.0, 600.0]),
            bbox(210, "SCTN", [2000.0, 550.0, 0.0], [2400.0, 650.0, 600.0]),
        ]);

        let rule19 = select_rules(Some(&["layout-019".to_string()])).0[0];
        let res = evaluate(rule19, &entries, &HashMap::new(), &st);
        assert_eq!(res.violations.len(), 1, "only the 150 mm EQUI must fail: {:?}", res.violations);
        assert_eq!(res.violations[0].source.refno, RefU64(200));
        assert_eq!(res.violations[0].target.refno, RefU64(210));
        assert!((res.violations[0].measured_mm - 150.0).abs() < 0.1);
    }

    #[test]
    fn resolve_rule_check_config_path_follows_documented_precedence() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("cwd");
        let db_dir = tmp.path().join("db");
        std::fs::create_dir_all(cwd.join("resource")).unwrap();
        std::fs::create_dir_all(&db_dir).unwrap();
        let db_opt = db_dir.join("DbOption.toml");
        let resource_cfg = cwd.join("resource").join("rule_check.toml");
        let cwd_cfg = cwd.join("rule_check.toml");
        let db_cfg = db_dir.join("rule_check.toml");

        std::fs::write(&resource_cfg, "[rooms]\n").unwrap();
        assert_eq!(
            resolve_rule_check_config_path_from(None, Some(db_opt.as_os_str()), &cwd),
            (resource_cfg.clone(), false)
        );

        std::fs::write(&cwd_cfg, "[rooms]\n").unwrap();
        assert_eq!(
            resolve_rule_check_config_path_from(None, Some(db_opt.as_os_str()), &cwd),
            (cwd_cfg.clone(), false)
        );

        std::fs::write(&db_cfg, "[rooms]\n").unwrap();
        assert_eq!(
            resolve_rule_check_config_path_from(None, Some(db_opt.as_os_str()), &cwd),
            (db_cfg.clone(), false)
        );

        let explicit = tmp.path().join("custom.toml");
        assert_eq!(
            resolve_rule_check_config_path_from(
                Some(explicit.as_os_str()),
                Some(db_opt.as_os_str()),
                &cwd,
            ),
            (explicit, true)
        );
    }

    #[test]
    fn resolve_yksx_tag_ignores_spln_spool_name() {
        let mut st = attrs();
        st.attrs.insert((RefU64(1), "SPLN"), "1RCP021ST".into());
        assert_eq!(resolve_yksx_tag(RefU64(1), None, &st), None);

        st.attrs.insert((RefU64(2), ":YKSX"), "1RCP021ST".into());
        assert_eq!(resolve_yksx_tag(RefU64(2), None, &st).as_deref(), Some("1RCP021ST"));
    }

    #[test]
    fn negative_openings_excluded_from_any_other_and_except_targets() {
        let mut st = attrs();
        st.names.insert(RefU64(100), "/ACT-YC".into());
        st.ancestors
            .insert((RefU64(1), "EQUI"), (RefU64(100), "/ACT-YC".into()));
        st.names.insert(RefU64(200), "/1ZZZL001".into());
        st.ancestors
            .insert((RefU64(10), "EQUI"), (RefU64(200), "/1ZZZL001".into()));

        // Case 1: layout-019 uses TargetSpec::AnyOther (200mm threshold)
        let entries_any = entries_of(&[
            bbox(1, "BOX", [0.0, 0.0, 0.0], [500.0, 500.0, 500.0]),
            bbox(2, "NBOX", [510.0, 0.0, 0.0], [600.0, 500.0, 500.0]),
            bbox(3, "NCYL", [510.0, 0.0, 0.0], [600.0, 500.0, 500.0]),
            bbox(4, "NXTR", [510.0, 0.0, 0.0], [600.0, 500.0, 500.0]),
            bbox(5, "SCTN", [650.0, 0.0, 0.0], [800.0, 500.0, 500.0]),
        ]);
        let rule19 = rule_by_id("layout-019");
        let res19 = evaluate(rule19, &entries_any, &HashMap::new(), &st);
        assert_eq!(res19.violations.len(), 1, "layout-019 must flag SCTN only: {:?}", res19.violations);
        assert_eq!(res19.violations[0].target.refno, RefU64(5));

        let scope_cfg = ScopeNamingConfig::default();
        let tubes = HashMap::new();
        let eq_any = equipment_unions(&entries_any, &st);
        let mut batch_any = BatchEvalCache::new(&entries_any, &tubes, &eq_any, &st, None, &scope_cfg);
        let batch_any_res = finalize(batch_any.evaluate_rule(rule19, false), None);
        assert_eq!(batch_any_res.violations.len(), 1);
        assert_eq!(batch_any_res.violations[0].target.refno, RefU64(5));

        // Case 2: elec-039 uses TargetSpec::AnyOtherExcept(WALL_NOUNS) (800mm threshold)
        let entries_except = entries_of(&[
            bbox(10, "BOX", [2000.0, 0.0, 0.0], [2500.0, 500.0, 500.0]),
            bbox(11, "WALL", [2510.0, 0.0, 0.0], [2600.0, 500.0, 500.0]),
            bbox(12, "NBOX", [2510.0, 0.0, 0.0], [2600.0, 500.0, 500.0]),
            bbox(13, "NCYL", [2510.0, 0.0, 0.0], [2600.0, 500.0, 500.0]),
            bbox(14, "NXTR", [2510.0, 0.0, 0.0], [2600.0, 500.0, 500.0]),
            bbox(15, "SCTN", [2700.0, 0.0, 0.0], [2900.0, 500.0, 500.0]),
        ]);
        let rule39 = rule_by_id("elec-039");
        let res39 = evaluate(rule39, &entries_except, &HashMap::new(), &st);
        assert_eq!(res39.violations.len(), 1, "elec-039 must flag SCTN only: {:?}", res39.violations);
        assert_eq!(res39.violations[0].target.refno, RefU64(15));

        let eq_exc = equipment_unions(&entries_except, &st);
        let mut batch_exc = BatchEvalCache::new(&entries_except, &tubes, &eq_exc, &st, None, &scope_cfg);
        let batch_exc_res = finalize(batch_exc.evaluate_rule(rule39, false), None);
        assert_eq!(batch_exc_res.violations.len(), 1);
        assert_eq!(batch_exc_res.violations[0].target.refno, RefU64(15));

        assert!(!rules_need_negative_openings(&[rule19, rule39]));
        assert!(rules_need_negative_openings(&[rule_by_id("hvac-009")]));
    }

    #[test]
    fn finalize_attaches_oriented_witness_points_and_omits_on_aabb() {
        let aabb_raw = raw_of("layout-001", vec![finding(10, 100.0, vec![cand(2, "WALL", 40.0)])]);
        let aabb_res = finalize(aabb_raw.clone(), None);
        assert_eq!(aabb_res.violation_total, 1);
        assert!(aabb_res.violations[0].witness.is_none());
        let aabb_json = serde_json::to_value(&aabb_res.violations[0]).unwrap();
        assert!(aabb_json.get("witness").is_none());

        let side_small = precise::Side::of(RefU64(2), "WALL");
        let side_large = precise::Side::of(RefU64(10), "TUBE");
        let mut exact = precise::ExactMap::new();
        exact.insert(
            precise::canonical_pair(side_large, side_small),
            precise::ExactOutcome::Distance(precise::ExactHit {
                distance_mm: 42.0,
                witness: Some(precise::ExactWitness {
                    source_point: [200.0, 0.0, 0.0],
                    target_point: [242.0, 0.0, 0.0],
                    intersects: false,
                    method: "closest-points",
                }),
            }),
        );
        let refined = finalize(aabb_raw, Some(&exact));
        assert_eq!(refined.violation_total, 1);
        let witness = refined.violations[0]
            .witness
            .expect("precise violation must include oriented witness");
        assert_eq!(witness.source_point, [242.0, 0.0, 0.0]);
        assert_eq!(witness.target_point, [200.0, 0.0, 0.0]);
        assert!(!witness.intersects);
        assert_eq!(witness.method, "closest-points");

        // Non-surface-distance rule (layout-004 VerticalAbove) keeps accuracy="aabb" and must not
        // attach a 3D closest-surface witness whose segment mismatches vertical measured_mm.
        let vertical_raw = raw_of(
            "layout-004",
            vec![finding(10, 300.0, vec![cand(2, "FLOOR", 120.0)])],
        );
        let vertical_res = finalize(vertical_raw, Some(&exact));
        assert_eq!(vertical_res.violation_total, 1);
        assert_eq!(vertical_res.violations[0].accuracy, ACCURACY_AABB);
        assert_eq!(vertical_res.violations[0].exact_surface_mm, Some(42.0));
        assert!(vertical_res.violations[0].witness.is_none());
    }
}
