//! e3d-model `Route` → `plant_mbd::BranchQueryResult`：PML `isobran.getbranmems`（L236）的等价物。
//!
//! 逐成员产出 `{noun, arrive_axis(adir), leave_axis(ldir), start(apos), end(lpos), pos}`：
//!
//! - **站点成员**（`Route::members`，`walk_route` 判为串接站点的 TUBI/FTUB/ELBO/BEND/VALV… 与
//!   目录 `GTYP=ANCI` 的 ATTA）：到达 / 离开 P 点经 [`resolve_end`] + [`CataloguePoints`] 解出，
//!   走 `SPRE → SPCO.CATR → SCOM.PTRE → PTAX/PTCA`，世界系 mm。成员 k 的到达端是
//!   `tubes[k].to`、离开端是 `tubes[k+1].from`（`tubes.len() == members.len() + 1`）。
//! - **穿过件**（`Route::non_route_members`，目录 `GTYP≠ANCI` 的 ATTA、WELD 等）：PML
//!   `getisolines` L1512-1515 对它们 `skip`、不看方向，**留在序列里**——切段的成员序戳出一个洞比缺一条
//!   尺寸糟得多（rs-mbd 2026-08-20 教训）。端口取它们自己的 `ARRI` / `LEAV` 号 P 点（M2b 的附件分类、
//!   支腿与焊点读 ATTA 的 `adir / ldir`），解不出就只有 `pos`；外径照旧不给。
//! - **端口方向朝外**：`arrive_axis` 指向来流一侧、`leave_axis` 指向去流一侧，相邻成员满足
//!   `next.arrive_axis == -prev.leave_axis`。这与 e3d-model `slot_alignment` 的
//!   `ArriveCheck::Member`（拿 `−to.dir` 与槽位向量比）是同一口径。
//! - `pos` = 构件世界原点（PML `pos of $!mem wrt/*`）：`world_matrix` 的平移列。
//! - `outside_diameter`（PML `aod of $!mem`）：到达这一站的那条槽位按 `CGETOD` 取管子目录件
//!   `PARA[2]`（e3d-model `departure_tube_outer_diameter`），取不到时按 PML `isoline.getod` 的回落
//!   `min(bore × 1.1, bore + 10)` 用到达侧通径折算。Phase 4 起尺寸行位与字高都从它派生。
//! - `ppoints` = P0–P6 / P9 / P101（`CataloguePoints` 逐号解，世界系）：PML `getIsoUsedDirs`
//!   判手柄、`considerTee` 补点用 P1-P3；P0 / P9 是 PCOM 切段专属分支（plant-mbd `pcom.rs`）要的；
//!   P4–P6 是 ATTA 弯头垫板与 KD 管件四焊点、P101 是挡块两侧取点的方向（M2b）；`bore` 按 E3D 的
//!   `PPBORE`，0 即 unset、不给。`arrive_ppoint` / `leave_ppoint` 是 `walk_route` 给的到达 / 离开口编号。
//! - M2a / M2b 的其余字段（目录参数与名字、连接类型、目录原语、`vol`、`ipara`、`dmf_targets`、
//!   `navigation`，BRAN 的 `flow_direction` / `heat_tracing` / `dmf_walls`）在 [`fields`] 里读；标签、安装角度与调整焊
//!   要的事实（成员的 `ori` / `instrument_name` / `connection_target` / `crfa_targets` / `atta_support`，BRAN 的连接目标、
//!   SITE 名与编码 UDA、相邻 BRAN 的首末管）也在那里读，本 BRAN 的 `zone` 与相邻 BRAN 的管身（[`adjacent_tube`]，
//!   与隐式管身同一套门）在这里。
//! - **隐式管身**：E3D 里两个管件之间的直管不是成员（只有 FTUB 这种定长管才是），成员表收不到，
//!   而管道尺寸标注量的主要就是这些管长（PML `getcuttubi` / 线性尺寸）。这里按 E3D 画隐式管身的
//!   同一套规则（e3d-model `walk_route` 的槽位：上一站离开点 → 本站到达点，含 Head→首站、末站→Tail；
//!   长度 ≥ [`ZERO_LENGTH_TOL_MM`]；两端共轴 [`slot_alignment`]）合成 `TUBI` 成员（refno `A~B`），
//!   插在前一站之后。E3D 不画的槽位（反向 / 偏轴）这里也不合成，只记一条 Suppress issue
//!   `adapter.implied_tube_not_drawn`——那种断点（`24383_100018 → 100019` 差 50 mm 拐 85°）
//!   该在诊断里出声，不该长成一根假管。求解器（plant-mbd）不猜空隙，见其 `branch_to_split_members` 文档。
//!
//! 失败分两档（plant-mbd ADR-0002）：单个成员端口解不出 / 缺方向 → 记 `Suppress` issue、成员照常
//! 下发；整条 BRAN 没有任何带几何的成员、或连近似 Head 都建不起来 → [`BranchQueryError::RootError`]
//! （宿主映射 422）。refno 不存在 → `NotFound`（404）；不是派生隐式管身的路由容器 →
//! `NotRouteContainer`（422）；是风管那一支 → `NotPipeRoute`（422）。
//!
//! **空支管**（库里一个成员都没有，头尾之间也合成不出隐式管身——AMS 里是 `HPOS = TPOS = 0 0 0` 的测试支管）与
//! 「成员都因缺几何被跳过」是两回事（[`empty_view_verdict`]）：后者是视图不可信的根错误；前者没有东西可标，求解器
//! 对空视图有现成的答复（零图元 + `data.empty_branch`）。出图入口走 [`branch_query_for_layout`]（[`EmptyBranch::View`]），
//! 空支管照常给一份没有成员的视图、端点回 200；只要成员序的调用方（中心线）走 [`branch_query_with_diameters`]
//! （[`EmptyBranch::RootError`]），空支管仍是根错误，规则号 `adapter.branch_has_no_members`。2026-11-11 之前两种情形
//! 都报「every branch member was skipped for missing geometry」，空支管上这句话是错的（没有成员被跳过）。

mod fields;

use std::collections::HashMap;
use std::sync::Arc;

use e3d_io::db_element::{DbElementError, DbSet};
use e3d_io::refno::RefNo;
use e3d_model::CataloguePoints;
use e3d_model::category::{RouteDiscipline, derives_implied_tubes, route_discipline};
use e3d_model::route::{
    ArriveCheck, PPointResolver, RouteEnd, RoutePoint, SlotAlignment, ZERO_LENGTH_TOL_MM,
    departure_tube_outer_diameter, resolve_end, slot_alignment, tube_length, tube_outer_diameter,
    walk_route,
};
use e3d_model::transform::world_matrix;
use glam::{DMat4, DVec3};
use plant_mbd::{
    AdjacentTube, BranchMember, BranchQueryResult, ConnectionRef, MbdV2Issue, PPoint, ZoneFlags,
    root_error_issue, suppress_issue,
};

use super::host;

/// 前端 `mbd_refno` 与 plant-mbd fixtures 的 refno 写法：`w0_w1`。
pub fn wire_refno(refno: RefNo) -> String {
    format!("{}_{}", refno.word0, refno.word1 as i32)
}

#[derive(Debug)]
pub enum BranchQueryError {
    SourceChanged {
        dbnum: u32,
    },
    /// refno 在所钉会话里不存在。
    NotFound {
        refno: RefNo,
    },
    /// 元素存在，但不是派生隐式管身的路由容器（`derives_implied_tubes` 为假，如 EQUI）。
    NotRouteContainer {
        refno: RefNo,
        noun: String,
    },
    /// 是派生隐式管身的路由容器，但属主是 HVAC（`route_discipline` 为 `Hvac`）。
    ///
    /// 2026-09-18 之前这一档落在 `NotRouteContainer` 里——那时派生门自己把风管关在外面。
    /// e3d-model `f93fd66` 让风管 BRAN 也派生隐式直段（断面是矩形 / 圆两制）之后门开了，
    /// 而 MBD 是管道等轴测的量具：外径会按 `tube_outer_diameter` 回落成 `PBOR = 宽 + 高`，
    /// 答出来的尺寸标注没有意义。学科在这一层挡，不动派生门（`ledger-seg15-frameall.md` §13.5）。
    NotPipeRoute {
        refno: RefNo,
        noun: String,
    },
    /// 根错误：整条 BRAN 无法建立可信的成员结点视图；`issues` 带全部已收集的定位信息。
    RootError {
        refno: RefNo,
        issues: Vec<MbdV2Issue>,
    },
    /// 求解器拒绝（`layout_branch` 的 `Err`，目前只有「查不到分支」一种，理论上不会到这里）。
    Solver {
        refno: RefNo,
        message: String,
    },
    Db(DbElementError),
}

impl std::fmt::Display for BranchQueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SourceChanged { dbnum } => write!(f, "库 {dbnum} 在管道读取期间变化，请重新读取"),
            Self::NotFound { refno } => write!(f, "refno {refno} 在所钉会话里不存在"),
            Self::NotRouteContainer { refno, noun } => write!(
                f,
                "refno {refno}（{noun}）不是派生隐式管身的路由容器，没有管道尺寸标注"
            ),
            Self::NotPipeRoute { refno, noun } => write!(
                f,
                "refno {refno}（{noun}）的属主是 HVAC，风管不出管道尺寸标注"
            ),
            Self::RootError { refno, issues } => write!(
                f,
                "BRAN {refno} 建不起可信的成员结点视图：{}",
                issues
                    .iter()
                    .map(|issue| issue.message.as_str())
                    .collect::<Vec<_>>()
                    .join("；")
            ),
            Self::Solver { refno, message } => write!(f, "BRAN {refno} 求解器拒绝：{message}"),
            Self::Db(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for BranchQueryError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Db(error) => Some(error),
            _ => None,
        }
    }
}

impl From<DbElementError> for BranchQueryError {
    fn from(error: DbElementError) -> Self {
        Self::Db(error)
    }
}

/// 一条 BRAN 的成员结点视图。
pub fn branch_query(set: &Arc<DbSet>, refno: RefNo) -> Result<BranchQueryResult, BranchQueryError> {
    branch_query_with_diameters(set, refno).map(|query| query.result)
}

/// Host-side evidence is kept outside the frozen plant-mbd solver contract.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DiameterEvidence {
    pub source: &'static str,
    pub catalogue_od_mm: Option<f64>,
    pub arrive_bore_mm: Option<f64>,
}

pub struct BranchQueryWithDiameters {
    pub result: BranchQueryResult,
    pub diameters: HashMap<String, DiameterEvidence>,
    pub source_version: BranchReadVersion,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DatabaseReadVersion {
    pub dbnum: u32,
    pub sesno: u32,
    pub db_type: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BranchReadVersion {
    pub dbnum: u32,
    pub sesno: u32,
    /// All files actually opened by this read, including catalogue/owner dependencies.
    pub databases: Vec<DatabaseReadVersion>,
}

/// 空支管怎么答（模块文档「空支管」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyBranch {
    /// 根错误（`adapter.branch_has_no_members`）：要成员序的调用方用。
    RootError,
    /// 照常给一份没有成员的视图：出图入口用，求解器对空视图出 `data.empty_branch`。
    View,
}

/// 成员视图为空时是哪一种情形（纯逻辑）。`e3d_members` 是库里 BRAN 的成员数，`view_members` 是视图里的成员数
/// （含合成的隐式管身）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmptyVerdict {
    /// 视图里有成员。
    NotEmpty,
    /// 库里就没有成员，头尾之间也没有画得出的隐式管身：空支管，没有东西可标。
    EmptyBranch,
    /// 库里有成员，一个都没进视图（都因缺几何被跳过）：视图不可信，根错误。
    AllSkipped,
}

pub fn empty_view_verdict(e3d_members: usize, view_members: usize) -> EmptyVerdict {
    if view_members > 0 {
        EmptyVerdict::NotEmpty
    } else if e3d_members == 0 {
        EmptyVerdict::EmptyBranch
    } else {
        EmptyVerdict::AllSkipped
    }
}

/// 一条 BRAN 的成员结点视图与读取版本；空支管是根错误（[`EmptyBranch::RootError`]）。
pub fn branch_query_with_diameters(
    set: &Arc<DbSet>,
    refno: RefNo,
) -> Result<BranchQueryWithDiameters, BranchQueryError> {
    branch_query_inner(set, refno, EmptyBranch::RootError, false)
}

/// 出图入口用的 [`branch_query_with_diameters`]：空支管照常给一份没有成员的视图（[`EmptyBranch::View`]）。
pub fn branch_query_for_layout(
    set: &Arc<DbSet>,
    refno: RefNo,
) -> Result<BranchQueryWithDiameters, BranchQueryError> {
    branch_query_inner(set, refno, EmptyBranch::View, false)
}

/// 规则校验专用入口（#416）：允许构建属主为 `HVAC` 的风管 BRAN 成员链（MBD 入口照旧拦截风管）；
/// 风管上不回落填充管道外径 `outside_diameter`（避免 `PBOR = 宽 + 高` 被误当管径使用）。
pub fn branch_query_for_rule_check(
    set: &Arc<DbSet>,
    refno: RefNo,
) -> Result<BranchQueryWithDiameters, BranchQueryError> {
    branch_query_inner(set, refno, EmptyBranch::RootError, true)
}

fn branch_query_inner(
    set: &Arc<DbSet>,
    refno: RefNo,
    empty_branch: EmptyBranch,
    allow_hvac: bool,
) -> Result<BranchQueryWithDiameters, BranchQueryError> {
    let container = set.element(refno);
    if !container.exists()? {
        return Err(BranchQueryError::NotFound { refno });
    }
    let container_noun = container.element_type()?;
    if !derives_implied_tubes(&container)? {
        return Err(BranchQueryError::NotRouteContainer {
            refno,
            noun: container_noun,
        });
    }
    let is_hvac = route_discipline(&container)? == RouteDiscipline::Hvac;
    if is_hvac && !allow_hvac {
        return Err(BranchQueryError::NotPipeRoute {
            refno,
            noun: container_noun,
        });
    }

    let branch_refno = wire_refno(refno);
    let route = walk_route(&container)?;
    let resolver = CataloguePoints;
    let mut issues: Vec<MbdV2Issue> = Vec::new();
    let mut diameters = HashMap::new();
    if route.pass_through_unresolved > 0 {
        // 模板里没有 SPKBRK（老模板）的 ATTA 被按穿过件处理。E3D 按 ATTA 自己的 SPKBRK 定它断不断管身：
        // MDS 梯架支撑的 DATUM / SREF 那种置真的本该是站点、两侧断管——读不到这个属性时
        // 它们会静默降级成穿过件，管身少几段。出声，别让人去怪切段。
        issues.push(suppress_issue(
            &branch_refno,
            &branch_refno,
            "adapter.atta_catalogue_unresolved",
            &format!(
                "{} ATTA member(s) have no SPKBRK in their template and were treated as pass-through; \
                 tube-breaking supports among them would be stations",
                route.pass_through_unresolved
            ),
        ));
    }
    let mut members: Vec<BranchMember> =
        Vec::with_capacity(route.members.len() + route.non_route_members.len());

    // 站点成员在链上的下标：成员 k 的到达端 = tubes[k].to，离开端 = tubes[k+1].from。
    let station_index: HashMap<(u32, u32), usize> = route
        .members
        .iter()
        .enumerate()
        .map(|(index, member)| (refno_key(member.refno()), index))
        .collect();

    // Head：BRAN 真实的 HPOS/HDIR（PML L1493-1494）。`container_head` 会把缺 HDIR 补成 +Z，
    // 这里分开读，缺了就如实缺、走兜底并留痕。
    let head_pos = container.get_position("HPOS")?;
    let head_dir = container.get_direction("HDIR")?;
    let tail_pos = container.get_position("TPOS")?;
    let tail_dir = container.get_direction("TDIR")?;

    // 这四个读数是**属主相对**的，而构件端走 `CataloguePoints` / `world_matrix(&member)` 给的是
    // 世界系。两端不折到同一个系里，属主链非单位阵的支管上头 / 尾段整条都落在系与系之间
    // （e3d-model `route::container_point` 是同一处修复）。折不出来时如实记一笔，不拿单位阵冒充。
    let container_world = match world_matrix(&container) {
        Ok(matrix) => matrix,
        Err(DbElementError::DbNotRegistered { .. } | DbElementError::NotFound { .. }) => {
            issues.push(suppress_issue(
                &branch_refno,
                &branch_refno,
                "adapter.container_frame_unresolved",
                "the container's owner chain could not be folded into world; head / tail points are \
                 reported in the owner frame",
            ));
            DMat4::IDENTITY
        }
        Err(error) => return Err(error.into()),
    };
    // 交给求解器的 Head / Tail 同样要世界系：PML 一律 `hpos / hdir / tpos / tdir of bran wrt/*`（isobran L1493-1494、
    // L4237 / L4255，isoDim L468 / L473，isoTag L21 / L25），求解器拿它们当 Head / Tail 虚拟成员的坐标，与成员同系。
    // 2026-11-12 之前给的是原值：属主链不是单位阵的 BRAN（AMS 有 4 个 ZONE 带 POS / ORI，名下 340 条——
    // `/1RX02-LCT` 抬高 80、`/Copy-of-2#主泵辅助管线` 绕 Z 转 120°…）Head / Tail 就落在别处，首末尺寸点、连接标签
    // 里写的坐标、Tail 的取舍都跟着错。属主链是单位阵时两者相同。
    let head_world = head_pos.map(|pos| world_point(container_world, pos));
    let head_dir_world = head_dir.map(|dir| world_direction(container_world, dir));
    let tail_world = tail_pos.map(|pos| world_point(container_world, pos));
    let tail_dir_world = tail_dir.map(|dir| world_direction(container_world, dir));

    // 隐式管身的起点：上一站的离开点（Head 从 HPOS 起步；HDIR 缺时只判长度不判共轴）。
    let mut last_leave: Option<(String, RoutePoint, bool)> = head_pos.map(|pos| {
        (
            "Head".to_string(),
            RoutePoint {
                pos: container_world.transform_point3(DVec3::from_array(pos)),
                dir: head_dir
                    .map(|d| container_world.transform_vector3(DVec3::from_array(d)))
                    .unwrap_or(DVec3::Z),
                bore: container.get_double("HBOR").ok().flatten(),
            },
            head_dir.is_some(),
        )
    });

    // 成员的 `vol`：本库 SPAMAP 里的世界包围盒（`fields` 模块文档）。表读不动不碍别的字段，留一笔。
    let spamap = match host::spamap_index(set, refno.dbno()) {
        Ok(index) => index,
        Err(error) => {
            issues.push(fields::info_issue(
                &branch_refno,
                &branch_refno,
                "adapter.spamap_unreadable",
                format!("member world boxes (vol) are left out: {error}"),
            ));
            None
        }
    };
    // 穿过件 → 它所在槽位的起点站（导航的 `pre / next tubi` 用）；成员 `DMFARR` 的目标（BRAN 级 `dmf_walls` 用）。
    let mut slot_from: HashMap<String, String> = HashMap::new();
    let mut dmf_targets: Vec<RefNo> = Vec::new();

    // 文件原序（PML `coll all bran mem`），站点与穿过件混排；隐式管身插在前一站之后。
    // order = 输出序列下标（含合成管身）。
    let mut e3d_members = 0usize;
    for member in container.members()? {
        e3d_members += 1;
        let object_refno = wire_refno(member.refno());
        let noun = member.element_type()?;
        let station = station_index.get(&refno_key(member.refno())).copied();

        let (arrive, leave) = match station {
            Some(k) => (
                resolve_port(
                    &route.tubes[k].to,
                    &resolver,
                    &branch_refno,
                    &object_refno,
                    "arrive",
                    &mut issues,
                )?,
                resolve_port(
                    &route.tubes[k + 1].from,
                    &resolver,
                    &branch_refno,
                    &object_refno,
                    "leave",
                    &mut issues,
                )?,
            ),
            None => (None, None),
        };

        // CGETOD：到达这一站的槽位（Head→首站也算）离开侧选中的管子目录件外径；风管不取管道外径。
        let slot_od = match (is_hvac, station) {
            (false, Some(k)) => catalogue_od(&route.tubes[k].from)?,
            _ => None,
        };

        if let (Some(_), Some(arrive_point), Some((from_refno, from, from_dir_known))) =
            (station, arrive, last_leave.as_ref())
        {
            let before = members.len();
            push_implied_tube(
                &mut members,
                &mut diameters,
                &mut issues,
                &branch_refno,
                from_refno,
                from,
                *from_dir_known,
                &object_refno,
                &arrive_point,
                ArriveCheck::Member,
                slot_od,
            );
            if is_hvac && members.len() > before {
                if let Some(last) = members.last_mut() {
                    last.outside_diameter = None;
                }
            }
        }

        let world = match world_matrix(&member) {
            Ok(matrix) => Some(matrix),
            Err(DbElementError::DbNotRegistered { .. } | DbElementError::NotFound { .. }) => None,
            Err(error) => return Err(error.into()),
        };
        let pos = world.map(|matrix| matrix.w_axis.truncate());
        // P1 / P2 / P3：isoDim 的手柄判定与 TEE 补点要它们；解不出的号就不填。
        let ppoints = catalogue_ppoints(&member, &resolver)?;
        // 焊缝：DTXR 含 SHOP 为车间焊（isobran.getwelds L4211-4216）——它是伪属性，按属性名读不到，在 `fields` 里沿
        // 目录链读（`SPRE → DETA → RTEX`）；编号是项目 UDA :ZD_WLDN（L4665），字典里没有这个 UDA 就当没有。
        // 调整焊的附加长度是另一个 UDA `:PIPE-ADLONGTH`（isoadjustweld.pmlobj L187-193，mm）；
        // 缺省 50 由求解器套，宿主只给库里存的原值（UDA 未定义与「值就是 50」在这里不可区分）。
        // 焊口号不只 WELD 有：ATTA 与 KD 管件（PCOM）的焊点也从各自的 `:ZD_WLDN` 领号（[`carries_weld_number`]）。
        let weld_number = if carries_weld_number(&noun) {
            optional_text(&member, ":ZD_WLDN")?
        } else {
            None
        };
        let adjust_len = if noun == "WELD" {
            optional_double(&member, ":PIPE-ADLONGTH")?
        } else {
            None
        };
        // 位号标签（isoTag / isobran.gettags，plant-mbd ADR-0009）要的文本：库里存的 NAME 原文；ATTA 的 STEX
        // （SITE 名含 INST 的是仪表支架，PML 走所属支架 :ZD_BZBM 那条路，`fields` 读成 `atta_support`、不给 STEX）；
        // TEE / OLET 支管口 CREF 连到的对象。
        let name = member.stored_name()?;
        let instrument_atta = noun == "ATTA" && ancestor_name_contains(&member, "SITE", "INST")?;
        let stext = if noun == "ATTA" && !instrument_atta {
            optional_text(&member, "STEX")?
        } else {
            None
        };
        let connection = if matches!(noun.as_str(), "TEE" | "OLET") {
            connection_ref(member.get_element("CREF")?, false)?
        } else {
            None
        };
        let (arrive_ppoint, leave_ppoint) = match station {
            Some(k) => (
                route_end_ppoint(&route.tubes[k].to),
                route_end_ppoint(&route.tubes[k + 1].from),
            ),
            None => (None, None),
        };

        // 端口：站点取槽位端；穿过件取自己的 ARRI / LEAV 号 P 点（切段不看，M2b 的附件分类、支腿与焊点要
        // ATTA 的 adir / ldir）。外径只认站点的槽位，穿过件照旧不给（求解器按导航取所在管的外径）。
        let (port_in, port_out) = match station {
            Some(_) => (arrive, leave),
            None => pass_through_ports(
                &member,
                &resolver,
                &branch_refno,
                &object_refno,
                &mut issues,
            ),
        };
        let start = port_in.map(|point| point.pos).or(pos);
        let end = port_out.map(|point| point.pos).or(pos);
        let (Some(start), Some(end)) = (start, end) else {
            // 连世界原点都算不出：这个成员没有任何坐标可用，跳过并留痕。
            issues.push(suppress_issue(
                &branch_refno,
                &object_refno,
                "adapter.member_geometry_missing",
                &format!("{noun} has neither resolvable ports nor a world origin; skipped"),
            ));
            continue;
        };
        if station.is_some() && (arrive.is_none() || leave.is_none()) {
            issues.push(suppress_issue(
                &branch_refno,
                &object_refno,
                "adapter.member_directions_missing",
                &format!("{noun} port direction is missing; member kept without a direction"),
            ));
        }

        let extra = fields::member_fields(
            &fields::MemberSite {
                member: &member,
                noun: &noun,
                world,
                arrive_ppoint,
                leave_ppoint,
                instrument_atta,
            },
            spamap.as_deref(),
            &branch_refno,
            &mut issues,
        );
        dmf_targets.extend(extra.dmf_targets.iter().copied());
        if station.is_none()
            && let Some((from_refno, _, _)) = last_leave.as_ref()
        {
            slot_from.insert(object_refno.clone(), from_refno.clone());
        }

        diameters.insert(
            object_refno.clone(),
            diameter_evidence(slot_od, arrive.and_then(|point| point.bore)),
        );
        let mut branch_member = BranchMember {
            refno: object_refno.clone(),
            owner_refno: branch_refno.clone(),
            start: start.to_array(),
            end: end.to_array(),
            noun: Some(noun),
            arrive_axis: port_in.map(|point| point.dir.to_array()),
            leave_axis: port_out.map(|point| point.dir.to_array()),
            pos: pos.map(|origin: DVec3| origin.to_array()),
            arrive_refno: None,
            order: members.len() as u32,
            outside_diameter: if is_hvac {
                None
            } else {
                outside_diameter(slot_od, arrive.and_then(|point| point.bore))
            },
            arrive_noun: None,
            ppoints,
            arrive_ppoint,
            leave_ppoint,
            adjust_len,
            weld_number,
            name,
            stext,
            connection,
            ..BranchMember::default()
        };
        // `dtxr` 与 M2a / M2b 的字段一起由 `fields` 给。
        extra.apply(&mut branch_member);
        members.push(branch_member);

        if station.is_some() {
            // 站点：下一段隐式管身从它的离开点起；离开点解不出就断掉这一段（不猜）。
            last_leave = leave.map(|point| (object_refno.clone(), point, true));
        }
    }

    // 末站→Tail 的尾管（TPOS；TDIR 缺时只判离开侧，同 e3d-model `build_route_tubes`）。
    if let (Some(tail), Some((from_refno, from, from_dir_known))) = (tail_pos, last_leave.as_ref())
    {
        let tail_point = RoutePoint {
            pos: container_world.transform_point3(DVec3::from_array(tail)),
            dir: tail_dir
                .map(|d| container_world.transform_vector3(DVec3::from_array(d)))
                .unwrap_or(DVec3::Z),
            bore: container.get_double("TBOR").ok().flatten(),
        };
        let arrive_check = if tail_dir.is_some() {
            ArriveCheck::Member
        } else {
            ArriveCheck::Skip
        };
        let tail_slot_od = if is_hvac {
            None
        } else {
            route
                .tubes
                .last()
                .map(|slot| catalogue_od(&slot.from))
                .transpose()?
                .flatten()
        };
        let before = members.len();
        push_implied_tube(
            &mut members,
            &mut diameters,
            &mut issues,
            &branch_refno,
            from_refno,
            from,
            *from_dir_known,
            "Tail",
            &tail_point,
            arrive_check,
            tail_slot_od,
        );
        if is_hvac && members.len() > before {
            if let Some(last) = members.last_mut() {
                last.outside_diameter = None;
            }
        }
    }
    fields::assign_navigation(&mut members, &slot_from);

    let (head_pos, head_dir) = match (head_world, head_dir_world) {
        (Some(pos), Some(dir)) => (Some(pos), Some(dir)),
        _ => {
            // 兜底：首个带到达方向的成员——它的 apos 就是 Head 侧管身的终点，
            // Head 的离开方向（顺流）是它到达方向（朝外、逆流）的反向。
            let fallback = members
                .iter()
                .find_map(|member| member.arrive_axis.map(|axis| (member.start, axis)));
            match fallback {
                Some((start, axis)) => {
                    issues.push(suppress_issue(
                        &branch_refno,
                        &branch_refno,
                        "adapter.head_attrs_missing",
                        "BRAN has no HPOS/HDIR; Head falls back to the first member's arrive port",
                    ));
                    (Some(start), Some([-axis[0], -axis[1], -axis[2]]))
                }
                None => (None, None),
            }
        }
    };

    let verdict = empty_view_verdict(e3d_members, members.len());
    // 空支管交给求解器答（`data.empty_branch`）时不要 Head：没有成员，也就没有要从 Head 起算的东西。
    let empty_view = verdict == EmptyVerdict::EmptyBranch && empty_branch == EmptyBranch::View;
    let mut root_errors = Vec::new();
    if head_pos.is_none() && !empty_view {
        root_errors.push(root_error_issue(
            &branch_refno,
            &branch_refno,
            "adapter.head_port_missing",
            "branch has neither HPOS/HDIR nor a member arrive port to seed Head",
        ));
    }
    match verdict {
        EmptyVerdict::NotEmpty => {}
        EmptyVerdict::AllSkipped => root_errors.push(root_error_issue(
            &branch_refno,
            &branch_refno,
            "adapter.no_members_with_geometry",
            "every branch member was skipped for missing geometry",
        )),
        EmptyVerdict::EmptyBranch if empty_view => {}
        EmptyVerdict::EmptyBranch => root_errors.push(root_error_issue(
            &branch_refno,
            &branch_refno,
            "adapter.branch_has_no_members",
            "the branch has no members and no tube between its head and tail: there is nothing to dimension",
        )),
    }
    if !root_errors.is_empty() {
        root_errors.extend(issues);
        return Err(BranchQueryError::RootError {
            refno,
            issues: root_errors,
        });
    }

    // Tail：PML 对 Tail 的位置一律取 `tpos of bran`（L1812/L1901/L4255）；切段不读它（L1504 注释掉了），
    // 只影响链尺寸终点。缺了不兜底——`branch_to_split_members` 会退回最后一个成员的 lpos。
    // `volume $!bran` 的中心不在这里算：那要建整条 BRAN 的几何。求解器按成员坐标的包围盒中心近似，
    // 它只决定 E/N/W/S 的排序（`CalculateDimChardirs`）。
    // 管道名称标签（isobran.getbranmlabel L5375-5383）：NAME 第一段 + 口径 UDA :ZD_GDWJ；
    // Head / Tail 的连接标签（isoTag L18-77）：HREF / TREF 连到的对象。
    let name = container.stored_name()?;
    let label_bore_text = optional_text(&container, ":ZD_GDWJ")?;
    let zone = zone_flags(&container)?;
    let in_instrument_zone = zone.itub || zone.inst;
    let head_connection = connection_ref(container.get_element("HREF")?, in_instrument_zone)?;
    let tail_connection = connection_ref(container.get_element("TREF")?, in_instrument_zone)?;
    // 流向 / 伴热与墙体定位的墙板、连接目标与相邻 BRAN 的首末管；墙板与相邻 BRAN 可能在别的设计库，要赶在下面清点
    // 打开过的库之前读。
    let branch_extra = fields::branch_fields(&container, &dmf_targets, &branch_refno, &mut issues);

    let mut databases = Vec::new();
    for (dbnum, source) in set.opened_sources()? {
        if !source.is_current().unwrap_or(false) {
            return Err(BranchQueryError::SourceChanged { dbnum });
        }
        databases.push(DatabaseReadVersion {
            dbnum,
            sesno: source.sesno,
            db_type: set.db_type(dbnum).unwrap_or_default(),
        });
    }
    databases.sort_by_key(|database| database.dbnum);
    let sesno = set
        .pinned_sesno(refno.dbno())
        .ok_or(BranchQueryError::SourceChanged {
            dbnum: refno.dbno(),
        })?;
    let source_version = BranchReadVersion {
        dbnum: refno.dbno(),
        sesno,
        databases,
    };
    Ok(BranchQueryWithDiameters {
        result: BranchQueryResult {
            branch_refno,
            members,
            head_pos,
            head_dir,
            tail_pos: tail_world,
            tail_dir: tail_dir_world,
            volume_center: None,
            name,
            label_bore_text,
            head_connection,
            tail_connection,
            flow_direction: branch_extra.flow_direction,
            heat_tracing: branch_extra.heat_tracing,
            dmf_walls: branch_extra.dmf_walls,
            zone,
            head_connection_target: branch_extra.head_connection_target,
            tail_connection_target: branch_extra.tail_connection_target,
            site_name: branch_extra.site_name,
            drawing_number: branch_extra.drawing_number,
            document_code: branch_extra.document_code,
            head_adjacent_tube: branch_extra.head_adjacent_tube,
            tail_adjacent_tube: branch_extra.tail_adjacent_tube,
            split_members: None,
            issues,
            ..BranchQueryResult::default()
        },
        diameters,
        source_version,
    })
}

/// 引用目标在别的库、库没注册 / 元素不在所钉会话：按「没有」，不算错（同 [`catalogue_od`]）。
fn soft<T>(result: Result<T, DbElementError>) -> Result<Option<T>, BranchQueryError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(DbElementError::DbNotRegistered { .. } | DbElementError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// PML `name of`：有存名给原文（`/…`），没有给 refno 写法 `=w0/w1`。
fn pml_name(element: &e3d_io::db_element::DbElement) -> Result<Option<String>, BranchQueryError> {
    Ok(soft(element.stored_name())?.map(|stored| {
        stored.unwrap_or_else(|| {
            let refno = element.refno();
            format!("={}/{}", refno.word0, refno.word1 as i32)
        })
    }))
}

/// owner 链上第一个 `noun` 祖先（`zone of` / `site of`）的存名里含不含 `needle`。走不到 / 没名字按不含。
fn ancestor_name_contains(
    element: &e3d_io::db_element::DbElement,
    noun: &str,
    needle: &str,
) -> Result<bool, BranchQueryError> {
    let mut cursor = soft(element.owner())?.flatten();
    for _ in 0..32 {
        let Some(current) = cursor else {
            return Ok(false);
        };
        let Some(current_noun) = soft(current.element_type())? else {
            return Ok(false);
        };
        if current_noun == noun {
            return Ok(soft(current.stored_name())?
                .flatten()
                .is_some_and(|name| name.to_ascii_uppercase().contains(needle)));
        }
        cursor = soft(current.owner())?.flatten();
    }
    Ok(false)
}

/// 元素所在 ZONE 的名字含不含 ITUB / INST（plant-mbd `ZoneFlags`）：与 [`connection_ref`] 过滤同一口径。
fn zone_flags(element: &e3d_io::db_element::DbElement) -> Result<ZoneFlags, BranchQueryError> {
    Ok(ZoneFlags {
        itub: ancestor_name_contains(element, "ZONE", "ITUB")?,
        inst: ancestor_name_contains(element, "ZONE", "INST")?,
    })
}

/// PML `isoTag` L37-68 / L107-124：连接对象（HREF / TREF / CREF 的目标）的显示名与备注。
///
/// NOZZ 用喷嘴自己的名字；BRAN 用 BRAN 名；其它构件用属主 BRAN 的名字；备注是那条 BRAN 的 `:ZD_NBBM`。
/// 目标落在 `*ITUB*` / `*INST*` 区域（仪表管，L50-57 / L102-105）按没有连接。`hide_nozzle`：NOZZ 看的是本 BRAN
/// 的区域（L37-41），在这两类区里同样不出——PML 写成 `not ITUB OR INST`，按 BRAN 目标的口径修正（plant-mbd D-PIPE-022）。
fn connection_ref(
    target: Option<e3d_io::db_element::DbElement>,
    hide_nozzle: bool,
) -> Result<Option<ConnectionRef>, BranchQueryError> {
    let Some(target) = target else {
        return Ok(None);
    };
    let Some(noun) = soft(target.element_type())? else {
        return Ok(None);
    };
    if noun == "NOZZ" {
        if hide_nozzle {
            return Ok(None);
        }
        return Ok(pml_name(&target)?.map(|name| ConnectionRef { name, note: None }));
    }
    let bran = if noun == "BRAN" {
        Some(target)
    } else {
        soft(target.owner())?.flatten()
    };
    let Some(bran) = bran else {
        return Ok(None);
    };
    if ancestor_name_contains(&bran, "ZONE", "ITUB")?
        || ancestor_name_contains(&bran, "ZONE", "INST")?
    {
        return Ok(None);
    }
    let Some(name) = pml_name(&bran)? else {
        return Ok(None);
    };
    let note = match bran.get_string(":ZD_NBBM") {
        Ok(value) => value
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty()),
        Err(
            DbElementError::UnknownAttribute { .. }
            | DbElementError::DbNotRegistered { .. }
            | DbElementError::NotFound { .. },
        ) => None,
        Err(error) => return Err(error.into()),
    };
    Ok(Some(ConnectionRef { name, note }))
}

fn refno_key(refno: RefNo) -> (u32, u32) {
    (refno.word0, refno.word1)
}

/// `RouteEnd` 上的 P 点编号（`LEAV` / `ARRI`）；容器头尾没有。
fn route_end_ppoint(end: &RouteEnd) -> Option<u32> {
    match end {
        RouteEnd::MemberLeave { ppoint, .. } | RouteEnd::MemberArrive { ppoint, .. } => *ppoint,
        RouteEnd::ContainerHead(_) | RouteEnd::ContainerTail(_) => None,
    }
}

/// 槽位离开侧的管子目录件外径（`CGETOD` 的 A 段）。目录库没开 / 目标不在所钉会话都算「取不到」。
fn catalogue_od(from: &RouteEnd) -> Result<Option<f64>, BranchQueryError> {
    match departure_tube_outer_diameter(from) {
        Ok(od) => Ok(od),
        Err(DbElementError::DbNotRegistered { .. } | DbElementError::NotFound { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// PML `aod`：目录外径优先；只有通径时按 `isoline.getod` 的回落 `min(bore × 1.1, bore + 10)` 折算成外径。
fn outside_diameter(catalogue_od: Option<f64>, arrive_bore: Option<f64>) -> Option<f64> {
    match tube_outer_diameter(catalogue_od, None, None) {
        Some(od) => Some(od),
        None => arrive_bore
            .filter(|bore| bore.is_finite() && *bore > 0.0)
            .map(|bore| (bore * 1.1).min(bore + 10.0)),
    }
}

fn diameter_evidence(catalogue_od: Option<f64>, arrive_bore: Option<f64>) -> DiameterEvidence {
    let catalogue_od_mm = tube_outer_diameter(catalogue_od, None, None);
    let arrive_bore_mm = arrive_bore.filter(|value| value.is_finite() && *value > 0.0);
    DiameterEvidence {
        source: if catalogue_od_mm.is_some() {
            "catalogue"
        } else if arrive_bore_mm.is_some() {
            "bore-estimate"
        } else {
            "missing"
        },
        catalogue_od_mm,
        arrive_bore_mm,
    }
}

/// P1 / P2 / P3 + P0 / P9 + P4–P6 / P101（世界系）。目录链走不到 / 点不存在 / 方向解不出都不填，不算错。
///
/// P0 / P9 只喂 PCOM 切段专属分支用（plant-mbd `pcom.rs`：RJ 型用 P0/P1/P3/P9，
/// `isobran.pmlobj` L1523-1543）；P4–P6 / P101 是 M2b 的 ATTA 弯头垫板、KD 四焊点与挡块方向。其余构件类型的
/// 目录 PTSET 里大多没有这几个号，`resolver.leave` 解不出就是 `Ok(None)`，按现有口径不填、不算错——额外的号
/// 不会让别的构件多出意料之外的 issue。`bore` 照 E3D 设计级 `PPBORE`：PBOR 未设与求出 0 一律是 unset
/// （e3d-model 交出的点集同一口径），不给。
fn catalogue_ppoints(
    member: &e3d_io::db_element::DbElement,
    resolver: &CataloguePoints,
) -> Result<Vec<PPoint>, BranchQueryError> {
    let mut points = Vec::with_capacity(9);
    for number in [0, 1, 2, 3, 4, 5, 6, 9, 101] {
        match resolver.leave(member, Some(number)) {
            Ok(Some(point)) => points.push(PPoint {
                number,
                pos: point.pos.to_array(),
                dir: point.dir.to_array(),
                bore: point.bore.filter(|bore| bore.is_finite() && *bore > 0.0),
            }),
            Ok(None) => {}
            Err(DbElementError::DbNotRegistered { .. } | DbElementError::NotFound { .. }) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(points)
}

/// E3D 不画的槽位短于这个长度就不记诊断（建模噪声）；达到它的断口记 `adapter.implied_tube_not_drawn`。
pub const IMPLIED_TUBE_DIAGNOSTIC_MIN_MM: f64 = 10.0;

/// 一段隐式管身：按 E3D 画管的两道门（长度 ≥ 1 mm、两端共轴）决定合成还是留痕。
///
/// 合成的 `TUBI` 成员方向按几何取——`leave_axis` 顺流、`arrive_axis` 朝外（逆流），与真实成员
/// 的口径一致；`pos` 取中点；`outside_diameter` 按 `CGETOD`：槽位管子目录件外径 `catalogue_od`，
/// 取不到回落到到达侧通径。
#[allow(clippy::too_many_arguments)]
fn push_implied_tube(
    members: &mut Vec<BranchMember>,
    diameters: &mut HashMap<String, DiameterEvidence>,
    issues: &mut Vec<MbdV2Issue>,
    branch_refno: &str,
    from_refno: &str,
    from: &RoutePoint,
    from_dir_known: bool,
    to_refno: &str,
    to: &RoutePoint,
    arrive_check: ArriveCheck,
    catalogue_od: Option<f64>,
) {
    let refno = format!("{from_refno}~{to_refno}");
    let length = tube_length(from.pos, to.pos);
    match tube_gate(from, from_dir_known, to, arrive_check) {
        // 两站贴着（法兰对阀门之类）：没有管身，也不值得记一条。
        TubeGate::Touching => return,
        TubeGate::Skewed { deviation_deg } => {
            // 几毫米的装配余量 / 目录 P 点与构件端面的错位（现场 1.4 mm 偏 0.33°、15 mm 反向重叠）
            // 是建模噪声，E3D 不画也没人在意；只有够长的断口才值得在诊断里出声。
            if length >= IMPLIED_TUBE_DIAGNOSTIC_MIN_MM {
                issues.push(suppress_issue(
                    branch_refno,
                    &refno,
                    "adapter.implied_tube_not_drawn",
                    &format!(
                        "implied tube {from_refno} -> {to_refno} ({length:.1} mm) is not coaxial with its ports \
                         ({deviation_deg:.2}° off); E3D draws no tube here, so no tube length is dimensioned"
                    ),
                ));
            }
            return;
        }
        TubeGate::Drawn => {}
    }
    let dir = (to.pos - from.pos) / length;
    diameters.insert(refno.clone(), diameter_evidence(catalogue_od, to.bore));
    members.push(BranchMember {
        refno,
        owner_refno: branch_refno.to_string(),
        start: from.pos.to_array(),
        end: to.pos.to_array(),
        noun: Some("TUBI".to_string()),
        arrive_axis: Some((-dir).to_array()),
        leave_axis: Some(dir.to_array()),
        pos: Some(((from.pos + to.pos) * 0.5).to_array()),
        arrive_refno: None,
        order: members.len() as u32,
        outside_diameter: outside_diameter(catalogue_od, to.bore),
        arrive_noun: None,
        ppoints: Vec::new(),
        arrive_ppoint: None,
        leave_ppoint: None,
        dtxr: None,
        adjust_len: None,
        weld_number: None,
        name: None,
        stext: None,
        connection: None,
        ..BranchMember::default()
    });
}

/// E3D 画隐式管身的两道门（长度 ≥ [`ZERO_LENGTH_TOL_MM`]、两端共轴 [`slot_alignment`]）的结论。
enum TubeGate {
    /// 两站贴着：没有管身。
    Touching,
    /// 反向 / 偏轴：E3D 不画。
    Skewed {
        deviation_deg: f64,
    },
    Drawn,
}

/// `from_dir_known` 为假（Head 没有 HDIR）时只判长度不判共轴。
fn tube_gate(
    from: &RoutePoint,
    from_dir_known: bool,
    to: &RoutePoint,
    arrive_check: ArriveCheck,
) -> TubeGate {
    if !(tube_length(from.pos, to.pos) >= ZERO_LENGTH_TOL_MM) {
        return TubeGate::Touching;
    }
    if from_dir_known {
        match slot_alignment(from, to, arrive_check) {
            SlotAlignment::Aligned { .. } | SlotAlignment::Indeterminate => {}
            SlotAlignment::Misaligned { deviation_deg }
            | SlotAlignment::Reversed { deviation_deg } => {
                return TubeGate::Skewed { deviation_deg };
            }
        }
    }
    TubeGate::Drawn
}

/// 相邻 BRAN 从哪一头找管：HREF 那条取最后一根（PML `last tubi of $!head`），TREF 那条取第一根（`first tubi`）。
#[derive(Debug, Clone, Copy)]
enum AdjacentEnd {
    Last,
    First,
}

/// HREF / TREF 指到 BRAN 时，那条 BRAN 的末 / 首根隐式管身（调整焊 `isoadjustweld` L45-53 / L66-75，plant-mbd
/// `AdjacentTube`）。
///
/// 从那一头往里找第一根过得了 [`tube_gate`] 的槽位，与本 BRAN 合成隐式管身同一套门（Head 没有 HDIR 只判长度，
/// Tail 没有 TDIR 不判到达侧）；端点解不出（目录没开、目标不在所钉会话）的槽位跳过。目标不是 BRAN、或整条都没有
/// 画得出的管给 `None`。外径同成员表里的隐式管身：槽位离开侧的管子目录件外径，取不到按到达侧通径折算。
fn adjacent_tube(
    target: &e3d_io::db_element::DbElement,
    end: AdjacentEnd,
) -> Result<Option<AdjacentTube>, BranchQueryError> {
    let is_bran =
        soft(target.element_type())?.is_some_and(|noun| noun.trim().eq_ignore_ascii_case("BRAN"));
    if !is_bran {
        return Ok(None);
    }
    let Some(route) = soft(walk_route(target))? else {
        return Ok(None);
    };
    let head_dir_known = soft(target.get_direction("HDIR"))?.flatten().is_some();
    let tail_dir_known = soft(target.get_direction("TDIR"))?.flatten().is_some();
    let resolver = CataloguePoints;
    let order: Vec<usize> = match end {
        AdjacentEnd::First => (0..route.tubes.len()).collect(),
        AdjacentEnd::Last => (0..route.tubes.len()).rev().collect(),
    };
    for index in order {
        let slot = &route.tubes[index];
        let from = soft(resolve_end(&slot.from, &resolver))?.flatten();
        let to = soft(resolve_end(&slot.to, &resolver))?.flatten();
        let (Some(from), Some(to)) = (from, to) else {
            continue;
        };
        let from_dir_known = !matches!(slot.from, RouteEnd::ContainerHead(_)) || head_dir_known;
        let arrive_check = match slot.to {
            RouteEnd::ContainerTail(_) if !tail_dir_known => ArriveCheck::Skip,
            _ => ArriveCheck::Member,
        };
        if !matches!(
            tube_gate(&from, from_dir_known, &to, arrive_check),
            TubeGate::Drawn
        ) {
            continue;
        }
        return Ok(Some(AdjacentTube {
            branch_refno: wire_refno(target.refno()),
            refno: format!("{}~{}", station_label(&slot.from), station_label(&slot.to)),
            start: from.pos.to_array(),
            end: to.pos.to_array(),
            outside_diameter: outside_diameter(catalogue_od(&slot.from)?, to.bore),
        }));
    }
    Ok(None)
}

/// 槽位一端站在谁身上，按成员表里隐式管身 refno 的写法：容器头尾是 `Head` / `Tail`，构件是 `w0_w1`。
fn station_label(end: &RouteEnd) -> String {
    match end {
        RouteEnd::ContainerHead(_) => "Head".to_string(),
        RouteEnd::ContainerTail(_) => "Tail".to_string(),
        RouteEnd::MemberLeave { member, .. } | RouteEnd::MemberArrive { member, .. } => {
            wire_refno(member.refno())
        }
    }
}

/// 哪些成员读焊口号 UDA `:ZD_WLDN`（PML `isobran.getwelds`，普通管道的编号一支）：WELD 自己（L4665）；ATTA——护板 /
/// 支腿 / 挡块的焊点，一个 ATTA 一串号 `A1-3` / `M1;M2`（L4597-4649、L4693-4717）；KD 管件 PCOM——一个件几个焊口，
/// `;` 分开（L4669-4691）。求解器 `welds::number_welds` 三种都从 `weld_number` 领（plant-mbd 字段字典
/// 「`weld_number`(ATTA / PCOM)」）。2026-11-12 之前只给 WELD 读，另两种的焊点在带这个 UDA 的项目上永远没有编号。
pub fn carries_weld_number(noun: &str) -> bool {
    matches!(noun, "WELD" | "ATTA" | "PCOM")
}

/// 存在 BRAN 标架里的点（`HPOS` / `TPOS`）折进世界系。属主链是单位阵时原样给：不经一次乘法，数值逐位不变。
fn world_point(world: DMat4, local: [f64; 3]) -> [f64; 3] {
    if world == DMat4::IDENTITY {
        return local;
    }
    world.transform_point3(DVec3::from_array(local)).to_array()
}

/// 同 [`world_point`]，方向（`HDIR` / `TDIR`）：只转不平移。
fn world_direction(world: DMat4, local: [f64; 3]) -> [f64; 3] {
    if world == DMat4::IDENTITY {
        return local;
    }
    world.transform_vector3(DVec3::from_array(local)).to_array()
}

/// 可选的文本属性：字典里没有（UDA 未定义）或没写都算没有；读库出错照常上抛。
fn optional_text(
    member: &e3d_io::db_element::DbElement,
    name: &str,
) -> Result<Option<String>, BranchQueryError> {
    match member.get_string(name) {
        Ok(value) => Ok(value
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())),
        Err(DbElementError::UnknownAttribute { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// 可选的数值属性：字典里没有（UDA 未定义）或没写都算没有；读库出错照常上抛。
///
/// 调整焊附加长度（`:PIPE-ADLONGTH`）走这条；缺省值（PML 的 50）不由宿主补，
/// 见 `plant_mbd::adjust_weld::effective_adjust_len`。
fn optional_double(
    member: &e3d_io::db_element::DbElement,
    name: &str,
) -> Result<Option<f64>, BranchQueryError> {
    match member.get_double(name) {
        Ok(value) => Ok(value.filter(|number| number.is_finite())),
        Err(DbElementError::UnknownAttribute { .. }) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// 穿过件自己的到达 / 离开口：`ARRI` / `LEAV` 号的目录 P 点（PML `apos / adir / lpos / ldir of $!mem wrt/*`，
/// 世界系、方向朝外）。目录链走不到就没有、不留痕（切段本来就跳过穿过件）；读库出错也只记一条 Info，不让整条 BRAN 失败。
fn pass_through_ports(
    member: &e3d_io::db_element::DbElement,
    resolver: &CataloguePoints,
    branch_refno: &str,
    object_refno: &str,
    issues: &mut Vec<MbdV2Issue>,
) -> (Option<RoutePoint>, Option<RoutePoint>) {
    let arrive = resolver.arrive(member, fields::whole_number(member, "ARRI"));
    let leave = resolver.leave(member, fields::whole_number(member, "LEAV"));
    let mut keep = |side: &str, resolved: Result<Option<RoutePoint>, DbElementError>| match resolved
    {
        Ok(point) => point,
        Err(DbElementError::DbNotRegistered { .. } | DbElementError::NotFound { .. }) => None,
        Err(error) => {
            issues.push(fields::info_issue(
                branch_refno,
                object_refno,
                &format!("adapter.pass_through_{side}_unreadable"),
                format!("the {side} port of a pass-through member could not be read: {error}"),
            ));
            None
        }
    };
    (keep("arrive", arrive), keep("leave", leave))
}

/// 解一个端口；目录库没开 / 目标不在所钉会话 / 目录链走不到 P 点都算「解不出」——记一条
/// 局部抑制、成员留在序列里。其它错误是读库出了问题，原样上抛。
fn resolve_port(
    end: &RouteEnd,
    resolver: &CataloguePoints,
    branch_refno: &str,
    object_refno: &str,
    side: &str,
    issues: &mut Vec<MbdV2Issue>,
) -> Result<Option<RoutePoint>, BranchQueryError> {
    match resolve_end(end, resolver) {
        Ok(point) => Ok(point),
        Err(DbElementError::DbNotRegistered { dbno }) => {
            issues.push(suppress_issue(
                branch_refno,
                object_refno,
                "adapter.member_port_unresolved",
                &format!("{side} port needs catalogue db {dbno}, which is not registered"),
            ));
            Ok(None)
        }
        Err(DbElementError::NotFound { dbno, .. }) => {
            issues.push(suppress_issue(
                branch_refno,
                object_refno,
                "adapter.member_port_unresolved",
                &format!("{side} port catalogue target is missing in db {dbno}"),
            ));
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}
