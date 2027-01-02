use crate::room::predicate::{
    ElementShape, LazyElement, MemberRelation, Membership, aabb_is_usable, candidate_bounds, center_distance,
    element_membership,
};
use crate::room::resident::ResidentRoomModel;
use aios_core::RefnoEnum;
use aios_core::options::DbOption;
use aios_core::shape::pdms_shape::PlantMesh;
use aios_core::{GeomInstQuery, RefU64, SUL_DB};
use anyhow::Context as _;
use bevy_transform::components::Transform;
use glam::{DMat4, Mat4, Vec3};
use itertools::Itertools;
use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::math::{Point, Real};
use parry3d::shape::TriMesh;
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use crate::store_ops::dbnum_state::escape_surql_str;

/// 一条 `room_relate` 行。`relation` / `overlap_fraction` 缺（老回执读回的边、体积求交做不了）写 `NONE`，
/// 不补值：主房间读者（`query_service::read_room_memberships`、aios-server `room_membership_api`）按
/// `overlap_fraction` 降序排，缺比例的边落到有比例的边后面。
fn render_room_edge_row(
    panel: RefnoEnum,
    element: RefnoEnum,
    room_num: &str,
    member: &RoomMember,
) -> String {
    let relation = member
        .relation
        .map_or_else(|| "NONE".to_string(), |relation| format!("'{}'", relation.as_str()));
    let fraction = member
        .overlap_fraction
        .map_or_else(|| "NONE".to_string(), |fraction| fraction.to_string());
    format!(
        "{{ id: room_relate:{panel}_{element}, in: {}, out: {}, room_num: '{}', \
         inside_count: {}, center_dist: {}, relation: {relation}, overlap_fraction: {fraction} }}",
        panel.to_pe_key(),
        element.to_pe_key(),
        escape_surql_str(room_num),
        member.inside_count,
        member.center_dist,
    )
}

pub use aios_rule_check::{RoomPanelMap, RoomPanels};

/// 单一登记直接采用，共用墙必须能由房号唯一消歧。
pub(crate) fn resolve_panel_room(map: &RoomPanelMap, panel: RefnoEnum, number: &str) -> Option<RefnoEnum> {
    let mut candidates = map.rooms.iter().filter(|r| r.panels.contains(&panel));
    let first = candidates.next()?;
    let Some(second) = candidates.next() else { return Some(first.room) };
    let mut matching = [first, second].into_iter().chain(candidates).filter(|r| r.room_num == number);
    let room = matching.next()?.room;
    matching.next().is_none().then_some(room)
}

/// 房间命名规则按项目在编译期选定。
/// 只在启用了某个 project 特性时才存在——无 project 构建下房间子系统的入口全部
#[cfg(any(feature = "project_hd", feature = "project_hh"))]
pub(crate) fn configured_match_room_fn() -> fn(&str) -> bool {
    #[cfg(feature = "project_hd")]
    return match_room_name_hd;

    #[cfg(feature = "project_hh")]
    return match_room_name_hh;
}

/// 只读地加载房间 → 面板映射，供增量路径使用。
/// 与 [`build_room_panels_relate`] 的区别只在于不写 `room_panel_relate`：增量重算
pub async fn load_room_panel_map(db_option: &DbOption) -> anyhow::Result<RoomPanelMap> {
    #[cfg(not(any(feature = "project_hd", feature = "project_hh")))]
    {
        let _ = db_option;
        anyhow::bail!("房间子系统需要 project_hd 或 project_hh 特性，当前构建两者皆未启用");
    }
    #[cfg(any(feature = "project_hd", feature = "project_hh"))]
    {
        load_room_panel_groups_by_mode(&db_option.get_room_key_word(), configured_match_room_fn())
            .await
    }
}

/// hd 的房间号命名规则（正则原文）。判定（[`match_room_name_hd`]）与给人看的现行规则
/// （[`room_rule`]）读的是这同一个常量，说的和判的不会分家。
pub(crate) const ROOM_NAME_RULE_HD: &str = r"^[A-Z]\d{3}$";

/// [`ROOM_NAME_RULE_HD`] 的说明文字。房间号的取法见 `room::topology::room_panel_groups`。
pub(crate) const ROOM_NAME_RULE_HD_TEXT: &str =
    "房间号（名称里最后一个 - 之后的一段）须为 1 位大写字母加 3 位数字，如 R972";

/// hh 不校验房间号（[`match_room_name_hh`] 恒真）。
pub(crate) const ROOM_NAME_RULE_HH_TEXT: &str = "不校验房间号";

/// hd 正则匹配是否满足房间命名规则
pub fn match_room_name_hd(room_name: &str) -> bool {
    static RULE: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(ROOM_NAME_RULE_HD).expect("房间命名规则是合法正则"));
    RULE.is_match(room_name)
}

/// hh 正则匹配是否满足房间命名规则
pub fn match_room_name_hh(room_name: &str) -> bool {
    true
}

/// 运行期房间号匹配器：持有已编译正则（或 `None` = 不校验）与对应的规则原文/中文说明，
/// 保证「判定的正则」与「`/health` 对外说的规则」永远同源。
#[derive(Clone)]
pub struct RoomNameMatcher {
    pattern: Option<String>,
    regex: Option<Regex>,
    text: String,
}

impl RoomNameMatcher {
    pub fn from_pattern(pattern: Option<&str>) -> Result<Self, String> {
        let trimmed = pattern.map(str::trim).filter(|s| !s.is_empty());
        match trimmed {
            None => Ok(Self {
                pattern: None,
                regex: None,
                text: ROOM_NAME_RULE_HH_TEXT.to_string(),
            }),
            Some(pat) => {
                let regex = regex::RegexBuilder::new(pat)
                    .build()
                    .map_err(|e| format!("房间号命名正则「{pat}」不合法: {e}"))?;
                let text = if pat == ROOM_NAME_RULE_HD {
                    ROOM_NAME_RULE_HD_TEXT.to_string()
                } else {
                    format!("房间号须匹配正则 {pat}")
                };
                Ok(Self {
                    pattern: Some(pat.to_string()),
                    regex: Some(regex),
                    text,
                })
            }
        }
    }

    pub fn configured() -> Self {
        let default_pat = if cfg!(feature = "project_hd") {
            Some(ROOM_NAME_RULE_HD)
        } else {
            None
        };
        let effective = crate::options::effective_room_name_rule(default_pat);
        Self::from_pattern(effective.as_deref())
            .unwrap_or_else(|_| Self::from_pattern(default_pat).expect("默认房间命名正则合法"))
    }

    pub fn is_match(&self, room_name: &str) -> bool {
        match &self.regex {
            Some(re) => re.is_match(room_name),
            None => true,
        }
    }

    pub fn pattern(&self) -> Option<&str> {
        self.pattern.as_deref()
    }

    pub fn text(&self) -> &str {
        &self.text
    }
}

/// 运行期房间号提取器：从房间节点全名中提取房间号。
/// - `pattern = None`（默认）：按 `-` 分割取最后一段（`name.rsplit('-').next()`）。
/// - `pattern = Some(re)`：用正则匹配节点全名；若有第 1 捕获组则取第 1 组，否则取整段匹配；不匹配返回 `None`。
#[derive(Clone, Default)]
pub struct RoomNumExtractor {
    pattern: Option<String>,
    regex: Option<Regex>,
}

impl RoomNumExtractor {
    pub fn from_pattern(pattern: Option<&str>) -> Result<Self, String> {
        let trimmed = pattern.map(str::trim).filter(|s| !s.is_empty());
        match trimmed {
            None => Ok(Self {
                pattern: None,
                regex: None,
            }),
            Some(pat) => {
                let regex = regex::RegexBuilder::new(pat)
                    .build()
                    .map_err(|e| format!("房间号提取正则「{pat}」不合法: {e}"))?;
                Ok(Self {
                    pattern: Some(pat.to_string()),
                    regex: Some(regex),
                })
            }
        }
    }

    pub fn configured() -> Self {
        let effective = crate::options::effective_room_extract_rule();
        Self::from_pattern(effective.as_deref()).unwrap_or_default()
    }

    pub fn extract(&self, full_name: &str) -> Option<String> {
        match &self.regex {
            None => Some(
                full_name
                    .rsplit('-')
                    .next()
                    .unwrap_or_default()
                    .to_string(),
            ),
            Some(re) => {
                let caps = re.captures(full_name)?;
                let matched = caps.get(1).or_else(|| caps.get(0))?;
                let s = matched.as_str().trim();
                if s.is_empty() {
                    None
                } else {
                    Some(s.to_string())
                }
            }
        }
    }

    pub fn pattern(&self) -> Option<&str> {
        self.pattern.as_deref()
    }
}

/// 现行房间认定规则，给人看的那一份（`/health` 与重新初始化回执）。只描述、不判定：节点类型与
/// 面板层数取自层级口径，命名规则取自上面的常量——与判定同源。
pub(crate) fn room_rule(
    hierarchy: crate::room::topology::RoomHierarchy,
    room_key_words: &[String],
) -> crate::room::load::RoomRule {
    use crate::room::topology::RoomHierarchy;
    let (name_rule, name_rule_text) = match &hierarchy {
        RoomHierarchy::Hd => (
            Some(ROOM_NAME_RULE_HD.to_string()),
            ROOM_NAME_RULE_HD_TEXT.to_string(),
        ),
        RoomHierarchy::Hh | RoomHierarchy::Custom { .. } => {
            (None, ROOM_NAME_RULE_HH_TEXT.to_string())
        }
    };
    crate::room::load::RoomRule {
        room_noun: hierarchy.room_noun().to_string(),
        panel_depth: hierarchy.panel_depth(),
        key_words: room_key_words.to_vec(),
        extract_rule: None,
        name_rule,
        name_rule_text,
    }
}

/// 带显式运行期命名匹配器的房间认定规则（`PUT /api/v1/rooms/rule` 热更新后使用）。
pub fn room_rule_with_matcher(
    hierarchy: &crate::room::topology::RoomHierarchy,
    room_key_words: &[String],
    matcher: &RoomNameMatcher,
) -> crate::room::load::RoomRule {
    let extractor = RoomNumExtractor::configured();
    crate::room::load::RoomRule {
        room_noun: hierarchy.room_noun().to_string(),
        panel_depth: hierarchy.panel_depth(),
        key_words: room_key_words.to_vec(),
        extract_rule: extractor.pattern().map(str::to_string),
        name_rule: matcher.pattern().map(str::to_string),
        name_rule_text: matcher.text().to_string(),
    }
}

fn render_panel_room_topology_statements(
    panel: RefnoEnum,
    room: Option<&RoomPanels>,
) -> Vec<String> {
    let panel_key = panel.to_pe_key();
    let mut statements = vec![format!("DELETE {panel_key}<-room_panel_relate")];
    if let Some(room) = room {
        statements.push(format!(
            "INSERT RELATION INTO room_panel_relate [{{ id: room_panel_relate:{}_{panel}, in: {}, out: {panel_key}, room_num: '{}' }}]",
            room.room,
            room.room.to_pe_key(),
            escape_surql_str(&room.room_num),
        ));
    }
    statements
}

pub fn render_unregistered_panel_statements(panel: RefnoEnum) -> Vec<String> {
    let mut statements = vec![format!("DELETE {}->room_relate", panel.to_pe_key())];
    statements.extend(render_panel_room_topology_statements(panel, None));
    statements
}

/// 房间 → 面板现状的来源（ADR-053 / ADR-056 N7 的房间面）：从 MDB 的设计库文件实时读
/// （`room_topology`）。一行 SurrealDB 都不读——legacy「noun 表 + `pe_owner`」那条读路由
async fn load_room_panel_groups_by_mode<F>(
    room_key_word: &Vec<String>,
    match_room_fn: F,
) -> anyhow::Result<RoomPanelMap>
where
    F: Fn(&str) -> bool,
{
    let hierarchy = crate::room::topology::RoomHierarchy::configured()
        .ok_or_else(|| anyhow::anyhow!("房间子系统需要 project_hd 或 project_hh 特性"))?;
    crate::room::topology::load_room_panel_map_from_files(
        room_key_word,
        hierarchy,
        match_room_fn,
    )
    .await
}

pub(crate) fn room_panel_map_from_groups<F>(
    room_groups: Vec<(RefnoEnum, String, Vec<RefnoEnum>)>,
    match_room_fn: F,
) -> RoomPanelMap
where
    F: Fn(&str) -> bool,
{
    let mut map = RoomPanelMap::default();
    for (room_refno, room_num_str, panel_refnos) in room_groups {
        map.all_panels.extend(panel_refnos.iter().copied());
        // 判断 room_num是否符合规则
        if !match_room_fn(&room_num_str) {
            continue;
        }
        map.rooms.push(RoomPanels {
            room: room_refno,
            room_num: room_num_str,
            panels: panel_refnos,
        });
    }
    map
}

/// 一个构件相对某块面板的归属，附带排序用的强度。
/// `fn::room_code` 是 `limit 1` 取首条。没有排序键时取到哪条由存储顺序决定——
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoomMember {
    pub refno: RefnoEnum,
    /// 元素 AABB 八顶点落在面板内的个数（0–8）。老读者的排序键，照旧写；新口径里是第二键。
    pub inside_count: u8,
    /// 元素中心到面板中心的距离，平局时越小越强。
    pub center_dist: f32,
    /// 精确关系（包含 / 相交 / 包住）；老回执读回的边没有，为 `None`。
    pub relation: Option<MemberRelation>,
    /// 元素体积落在房间内的比例（0–1），主房间排序的第一键；体积求交做不了时为 `None`。
    pub overlap_fraction: Option<f64>,
}

/// 归属强度全序（主房间口径）：体积比例降序（没有比例的排在有比例的后面）→ `inside_count` 降序 →
/// `center_dist` 升序。房间号那一级由按边排序的调用方接上（[`room_edge_strength_order`]）。
pub(crate) fn member_strength_order(a: &RoomMember, b: &RoomMember) -> std::cmp::Ordering {
    let strength = |m: &RoomMember| crate::room::strength::RoomStrength {
        overlap_fraction: m.overlap_fraction,
        inside_count: Some(m.inside_count),
        center_dist: Some(m.center_dist),
    };
    strength(a).strongest_first(strength(b))
}

/// 一个构件的多条边按主房间口径排：强的在前，同强度按 `room_num` 升序，全序。
pub(crate) fn room_edge_strength_order(a: &ElementRoomEdge, b: &ElementRoomEdge) -> std::cmp::Ordering {
    member_strength_order(&a.member, &b.member).then_with(|| a.room_num.cmp(&b.room_num))
}

impl RoomMember {
    /// 同一个件可能在多次实例遍历中被算到，保留更强的那次（[`member_strength_order`]）。
    fn stronger(self, other: Self) -> Self {
        if member_strength_order(&other, &self).is_lt() {
            other
        } else {
            self
        }
    }
}

/// 一轮 drain 复用的在册面板几何：元素分支的候选面板从这里选，**不经过空间树**。
/// 为什么不用树：两条重算分支对树的依赖方向是相反的。整间分支拿面板自己的包围盒去
/// 树上捞成员，面板在不在树上都算得出来；元素分支反过来要在树上按 `noun == "PANE"`
/// 对账）时，启动的全量重建照样写得出 `room_relate`，而每一个元素任务都会捞不到候选，
#[derive(Default)]
pub struct PanelIndex {
    entries: Vec<PanelEntry>,
    /// 与 `entries` 同序的世界包围盒，交集筛选用。
    boxes: Vec<Aabb>,
    /// 面板网格所在目录，随索引一起定下来——缓存好的三角网只对这个目录有效。
    mesh_dir: PathBuf,
    /// 在册、但没能进索引的面板：`query_insts` 没返回行，或世界包围盒不可用。
    missing: Vec<RefnoEnum>,
    /// 这一轮的面板侧几何来自哪份常驻模型（`None` = 今天那条库内查询）。
    /// 存在索引里而不是逐次传参，是为了让**两条分支同源**这条既有纪律在类型上兜住：
    /// （`run_room_task`），两边不可能一个走常驻、一个走库内查询。
    resident: Option<Arc<ResidentRoomModel>>,
}

/// 一块在册面板：库内查询那条路上是**一条** `inst_relate` 行（同一个 refno 可能有多条，
/// 各占一块）；常驻那条路上是模型里那**一块**面板（同 refno 的多行已在
struct PanelEntry {
    panel: RefnoEnum,
    /// 面板所属房间的 refno；复核账的问题行带出去，面板据此跳到 plant-ui 房间树。
    room: RefnoEnum,
    room_num: String,
    /// 候选相交与 `center_dist` 排序键的基准。
    world_aabb: Aabb,
    /// 库内查询那条路上的原始行；常驻那条路上是 `None`（网格从模型的 `MeshCache` 取）。
    inst: Option<GeomInstQuery>,
    /// 本轮第一次用到这块面板时构建，之后整轮复用（见 [`PanelIndex::meshes`]）。
    mesh_cache: OnceLock<PanelMeshes>,
}

/// 一块面板在世界坐标系下的三角网，以及构建过程中判不了的部分。
#[derive(Default)]
struct PanelMeshes {
    /// 与 `tri_meshes` 同序：这一片三角网所属那条实例行的世界包围盒。整间分支拿它当树查询
    world_aabbs: Vec<Aabb>,
    /// `Arc` 是为了让常驻那条路把 `MeshCache` 里那一份直接递过来，不再逐面板复制。
    tri_meshes: Vec<Arc<TriMesh>>,
    failures: Vec<String>,
}

impl PanelMeshes {
    /// 今天那条路：库内 `inst_relate` 行，每块面板各读一次 `.mesh` 再三角化。
    /// 世界包围盒不可用的行是**失败**，不是「跳过」（共识 D-A (a)，2026-09-08）：这一行的盒既是
    /// 树查询范围又是 `center_dist` 基准，拿一个 NaN / 无穷的盒去树上捞候选只会捞到空、然后把
    fn from_rows(rows: &[GeomInstQuery], mesh_dir: &Path) -> Self {
        let mut built = Self::default();
        for inst in rows {
            if !aabb_is_usable(&inst.world_aabb) {
                built.failures.push(format!(
                    "面板 {} 的一条实例世界包围盒不可用，判不了",
                    inst.refno
                ));
                continue;
            }
            for geo in &inst.insts {
                let file_path = mesh_dir.join(format!("{}.mesh", geo.geo_hash));
                let mesh = match crate::model::mesh_store::read_mesh_file(&file_path) {
                    Ok(mesh) => mesh,
                    Err(error) => {
                        built
                            .failures
                            .push(format!("{}: {error}", file_path.display()));
                        continue;
                    }
                };
                let tri_mesh = match crate::room::predicate::panel_tri_mesh_checked(
                    &mesh,
                    (inst.world_trans * geo.transform).to_matrix(),
                ) {
                    Ok(tri_mesh) => tri_mesh,
                    Err(refusal) => {
                        built
                            .failures
                            .push(format!("{}: {refusal}", file_path.display()));
                        continue;
                    }
                };
                built.world_aabbs.push(inst.world_aabb);
                built.tri_meshes.push(Arc::new(tri_mesh));
            }
        }
        built
    }

    /// 常驻那条路：三角网一律经 `MeshCache` 取（键 = `geo_hash` + 世界矩阵位模式，
    /// `.mesh` 内容寻址不可变，命中即复用、永不陈旧），**这里不许再出现按面板读 `.mesh`**
    fn from_resident(model: &ResidentRoomModel, panel: RefnoEnum, mesh_dir: &Path) -> Self {
        let world_aabb = match model.panel(panel) {
            Some(entry) => entry.world_aabb,
            None => {
                return Self {
                    failures: vec![format!("面板 {panel} 不在常驻模型里（不在册或没有几何）")],
                    ..Default::default()
                };
            }
        };
        match model.panel_tri_meshes(panel, mesh_dir) {
            Ok(tri_meshes) => Self {
                world_aabbs: vec![world_aabb; tri_meshes.len()],
                tri_meshes,
                failures: Vec::new(),
            },
            Err(failures) => Self {
                failures,
                ..Default::default()
            },
        }
    }
}

/// 只扩构件查询盒，接触与否由原始网格决定。
fn intersecting_panel_slots(panel_boxes: &[Aabb], element_aabb: &Aabb) -> Vec<usize> {
    let query = candidate_bounds(element_aabb);
    panel_boxes
        .iter()
        .enumerate()
        .filter(|(_, panel)| panel.intersects(&query))
        .map(|(slot, _)| slot)
        .collect()
}

impl PanelIndex {
    /// 在册且几何可用的面板块数。为 0 时元素分支算出来的必然是空集——那与全量重建
    pub fn usable_panels(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| entry.panel)
            .unique()
            .count()
    }

    /// 在册却没能进索引的那些面板：`query_insts` 没返回行，或世界包围盒不可用。
    /// 元素分支拿它当**替换范围的排除集**——指向这些面板的存量边本次不算、也不删
    pub fn missing_panels(&self) -> &[RefnoEnum] {
        &self.missing
    }

    fn mesh_dir(&self) -> &Path {
        &self.mesh_dir
    }

    fn candidate_slots(&self, element_aabb: &Aabb) -> Vec<usize> {
        intersecting_panel_slots(&self.boxes, element_aabb)
    }

    fn entry(&self, slot: usize) -> &PanelEntry {
        &self.entries[slot]
    }

    /// 一块候选面板的世界坐标三角网，**一轮只构建一次**。
    /// 房里，同一块墙板的 `.mesh` 于是被读盘并三角化上百遍。[`PanelIndex`] 此前只把面板
    fn meshes<'a>(&'a self, entry: &'a PanelEntry) -> &'a PanelMeshes {
        entry.mesh_cache.get_or_init(|| {
            match (self.resident.as_deref(), entry.inst.as_ref()) {
                (Some(model), _) => PanelMeshes::from_resident(model, entry.panel, &self.mesh_dir),
                (None, Some(inst)) => {
                    PanelMeshes::from_rows(std::slice::from_ref(inst), &self.mesh_dir)
                }
                // 构造函数只产这两种形状；真出现第三种，按「判不了」处置而不是当成空网格
                (None, None) => PanelMeshes {
                    failures: vec![format!(
                        "面板 {} 既没有库内实例行也没有常驻模型",
                        entry.panel
                    )],
                    ..Default::default()
                },
            }
        })
    }
}

#[cfg(test)]
fn fill_panel_index_from_rows(
    index: &mut PanelIndex,
    rooms: &RoomPanelMap,
    registered: &[RefnoEnum],
    insts: Vec<GeomInstQuery>,
) {
    let mut indexed: HashSet<RefnoEnum> = HashSet::new();
    let mut invalid: HashSet<RefnoEnum> = HashSet::new();
    for inst in insts {
        let Some(owner) = rooms.room_of_panel(inst.refno) else {
            continue;
        };
        if !aabb_is_usable(&inst.world_aabb) {
            invalid.insert(inst.refno);
            continue;
        }
        indexed.insert(inst.refno);
        index.boxes.push(inst.world_aabb);
        index.entries.push(PanelEntry {
            panel: inst.refno,
            room: owner.room,
            room_num: owner.room_num.clone(),
            world_aabb: inst.world_aabb,
            inst: Some(inst),
            mesh_cache: OnceLock::new(),
        });
    }
    index.missing = registered
        .iter()
        .copied()
        .filter(|panel| !indexed.contains(panel) || invalid.contains(panel))
        .collect();
    index.missing.sort_by_key(RefnoEnum::to_string);
}

/// 常驻那条路：一块在册面板一个索引块（同 refno 的多行模型里已并好）。
/// `missing` 的口径与今天同一句话——「一条几何行都没拿到，或世界包围盒不可用」：模型
fn fill_panel_index_from_resident(
    index: &mut PanelIndex,
    rooms: &RoomPanelMap,
    registered: &[RefnoEnum],
    model: &ResidentRoomModel,
) {
    for panel in registered {
        let Some(owner) = rooms.room_of_panel(*panel) else {
            continue;
        };
        let Some(entry) = model.panel(*panel) else {
            continue;
        };
        index.boxes.push(entry.world_aabb);
        index.entries.push(PanelEntry {
            panel: *panel,
            room: owner.room,
            room_num: owner.room_num.clone(),
            world_aabb: entry.world_aabb,
            inst: None,
            mesh_cache: OnceLock::new(),
        });
    }
    index.missing = registered
        .iter()
        .copied()
        .filter(|panel| model.panel(*panel).is_none())
        .collect();
    index.missing.sort_by_key(RefnoEnum::to_string);
}

/// 一轮 drain 复用的构件现存归属快照：整页元素的 `room_relate` 入边，一条 SELECT 查完。
/// 两个消费者读的本来就是同一份边——元素分支的归属变化日志要旧**房间号**，同轮吸收的
/// 查不到 `room_num` 的边照样记下面板：房间号只服务日志，而封闭性检查一条边都不能漏
/// 走图遍历的边目标（`{pe_key}<-room_relate`），**不要**写成
/// `WHERE out IN [..]`：谓词形式拿不到边索引，退化成边表全扫，成本随全库边数线性涨
/// 而与本页元素数无关。8000 实测（`room_relate` 13.7 万条边）：一页 12 个元素的同一
/// `store_ops::relate_delete::render_room_membership_delete`。
fn render_element_room_history(elements: &[RefnoEnum]) -> String {
    let targets = elements
        .iter()
        .map(|element| format!("{}<-room_relate", element.to_pe_key()))
        .collect::<Vec<_>>()
        .join(", ");
    format!("SELECT in AS panel, out AS element, room_num FROM {targets};")
}

#[derive(Debug, Default)]
pub struct ElementRoomHistory {
    edges: HashMap<RefnoEnum, Vec<(RefnoEnum, Option<String>)>>,
}

impl ElementRoomHistory {
    pub async fn load(elements: &[RefnoEnum]) -> anyhow::Result<Self> {
        let mut history = Self::default();
        if elements.is_empty() {
            return Ok(history);
        }
        #[derive(Deserialize)]
        struct EdgeRow {
            panel: RefnoEnum,
            element: RefnoEnum,
            #[serde(default)]
            room_num: Option<String>,
        }
        let mut response = SUL_DB
            .query(render_element_room_history(elements))
            .await
            .map_err(|error| {
                anyhow::anyhow!("查询 {} 个构件的现存房间归属失败: {error}", elements.len())
            })?
            .check()
            .map_err(|error| anyhow::anyhow!("查询构件现存房间归属语句失败: {error}"))?;
        for row in response
            .take::<Vec<EdgeRow>>(0)
            .map_err(|error| anyhow::anyhow!("解析构件现存房间归属失败: {error}"))?
        {
            history
                .edges
                .entry(row.element)
                .or_default()
                .push((row.panel, row.room_num));
        }
        Ok(history)
    }

    /// 一个构件当前挂在哪些房间。有序集合：日志渲染押在确定性上。
    pub fn room_nums_of(&self, element: RefnoEnum) -> BTreeSet<String> {
        self.edges
            .get(&element)
            .into_iter()
            .flatten()
            .filter_map(|(_, room_num)| room_num.clone())
            .collect()
    }

    /// 一个构件的现存归属边指向哪些面板。
    pub fn panels_of(&self, element: RefnoEnum) -> HashSet<RefnoEnum> {
        self.edges
            .get(&element)
            .into_iter()
            .flatten()
            .map(|(panel, _)| *panel)
            .collect()
    }

    /// 该构件现存边中、指向 `panels` 里那些面板的房间号。
    /// 元素分支的 DELETE 会绕开判不了的面板，于是这部分边原样留在库里。归属变化日志
    pub fn room_nums_on(&self, element: RefnoEnum, panels: &[RefnoEnum]) -> BTreeSet<String> {
        if panels.is_empty() {
            return BTreeSet::new();
        }
        self.edges
            .get(&element)
            .into_iter()
            .flatten()
            .filter(|(panel, _)| panels.contains(panel))
            .filter_map(|(_, room_num)| room_num.clone())
            .collect()
    }
}

/// 元素分支算出一条边时的合并：同一块面板的多条实例只留归属更强的那次。
fn merge_element_edge(
    edges: &mut HashMap<RefnoEnum, ElementRoomEdge>,
    candidate: &PanelEntry,
    element: RefnoEnum,
    element_aabb: &Aabb,
    membership: Membership,
) {
    let member = RoomMember {
        refno: element,
        inside_count: membership.inside_count,
        center_dist: center_distance(&candidate.world_aabb, element_aabb),
        relation: Some(membership.relation),
        overlap_fraction: membership.overlap_fraction,
    };
    edges
        .entry(candidate.panel)
        .and_modify(|edge| edge.member = edge.member.stronger(member))
        .or_insert(ElementRoomEdge {
            panel: candidate.panel,
            room_num: candidate.room_num.clone(),
            member,
        });
}

/// 元素分支算出来的一条归属边。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ElementRoomEdge {
    pub panel: RefnoEnum,
    pub room_num: String,
    pub member: RoomMember,
}

/// 房间归属判定对一件几何的全部要求：挂在哪个构件上、世界盒、网格与「网格 → 世界」的变换。
/// 两种来源都实现它——投影记录（本进程生成的根，[`crate::model::memory_store::ProjectedGeometry`]）
/// （[`MemoryRoomCalculator::calculate_for_root`]）与渲染（[`MemoryRoomCalculator::render_root_room_edges`]）
pub(crate) trait RoomInput {
    /// 归属挂在哪个构件上（隐式管身挂容器）。
    fn element(&self) -> RefnoEnum;
    /// 报错点名用：投影记录 id / 库行的构件与网格。
    fn label(&self) -> String;
    fn world_bounds(&self) -> [[f32; 3]; 2];
    fn mesh_id(&self) -> &str;
    /// 网格顶点 → 世界：烘焙实体只有世界变换，标准图元把本地摆放折进去。
    fn mesh_to_world(&self) -> DMat4;
}

impl RoomInput for crate::model::memory_store::ProjectedGeometry {
    fn element(&self) -> RefnoEnum {
        crate::model_domain::generation_root::refno_from_e3d(self.source_refno)
    }

    fn label(&self) -> String {
        self.record_id.clone()
    }

    fn world_bounds(&self) -> [[f32; 3]; 2] {
        self.world_bounds
    }

    fn mesh_id(&self) -> &str {
        &self.mesh_id
    }

    fn mesh_to_world(&self) -> DMat4 {
        projected_mesh_to_world(
            self.world_transform,
            match &self.shape {
                crate::model::memory_store::ProjectedShape::Baked => None,
                crate::model::memory_store::ProjectedShape::Canonical {
                    local_transform,
                    ..
                } => Some(*local_transform),
            },
            self.tube.is_some(),
        )
    }
}

/// 投影记录的「网格 → 世界」：烘焙实体只有世界变换；标准图元把本地摆放折进去（`world × local`）。
/// （`model::service::persisted_transform`），再与库行回读（[`durable_room_inputs`]）同一个乘法、同一个
/// f32，所以向它对齐：直接用 e3d-model 的 f64 矩阵会与库行合成的差几微米，正好贴着房间边界的构件（AMS SCTN
/// `tubi_relate` 行读回的实例变换也是单位阵（`model::record_reader::projection_record_to_query` /
/// [`durable_room_inputs`]）。这里若再乘一次本地摆放，标准管身的判定点就落到 Plant UI 画的网格之外，
pub(crate) fn projected_mesh_to_world(
    world_transform: DMat4,
    canonical_local: Option<DMat4>,
    implied_tube: bool,
) -> DMat4 {
    use crate::model::types::persisted_transform;
    let local = match canonical_local {
        Some(local_transform) if !implied_tube => persisted_transform(local_transform),
        _ => Transform::IDENTITY,
    };
    (persisted_transform(world_transform) * local)
        .to_matrix()
        .as_dmat4()
}

/// bake 时手上的一件几何（`model::service::BakedElement` 折成房间判定要的形状，B/T2）：与它随后
/// 变成的投影记录字段相同——`element` 同 `geometry_source_refno`、`label` 同投影记录 id、世界盒同一份、
/// `mesh_to_world` 同 [`projected_mesh_to_world`]（世界变换取发布时存下的那一个）。判定点不读盘：
#[derive(Debug, Clone)]
pub(crate) struct BakedRoomInput {
    pub element: RefnoEnum,
    pub label: String,
    pub world_bounds: [[f32; 3]; 2],
    pub mesh_id: String,
    pub mesh_to_world: DMat4,
}

impl RoomInput for BakedRoomInput {
    fn element(&self) -> RefnoEnum {
        self.element
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn world_bounds(&self) -> [[f32; 3]; 2] {
        self.world_bounds
    }

    fn mesh_id(&self) -> &str {
        &self.mesh_id
    }

    fn mesh_to_world(&self) -> DMat4 {
        self.mesh_to_world
    }
}

/// 库上读回的一件几何（`model::record_reader::durable_records_of_root` 一行里的一条实例），已折成房间
#[derive(Debug, Clone)]
pub(crate) struct DurableRoomGeometry {
    element: RefnoEnum,
    label: String,
    world_bounds: [[f32; 3]; 2],
    mesh_id: String,
    mesh_to_world: DMat4,
}

impl RoomInput for DurableRoomGeometry {
    fn element(&self) -> RefnoEnum {
        self.element
    }

    fn label(&self) -> String {
        self.label.clone()
    }

    fn world_bounds(&self) -> [[f32; 3]; 2] {
        self.world_bounds
    }

    fn mesh_id(&self) -> &str {
        &self.mesh_id
    }

    fn mesh_to_world(&self) -> DMat4 {
        self.mesh_to_world
    }
}

/// 把库上的模型行折成房间判定的输入：一行一条或多条实例（`insts_flat`，旧行走 `geo_relate`），每条实例
/// 一件几何、共用该行的世界盒；「网格 → 世界」= 行上的世界变换 × 实例的本地变换——烘焙实体（`booled_id`）
/// 与管身（`tubi_relate`）读回来的本地变换是单位阵，落库时本地摆放已折进世界变换，与投影记录的 `Baked`
/// 同义（`model::record_reader::projection_record_to_query` 的反向）。读回的行已由 SQL 过滤掉没有世界盒 /
/// 世界变换的（`aabb_d != NONE AND world_trans_d != NONE`）。
pub(crate) fn durable_room_inputs(rows: &[GeomInstQuery]) -> Vec<DurableRoomGeometry> {
    rows.iter()
        .flat_map(|row| {
            let (mins, maxs) = (row.world_aabb.mins, row.world_aabb.maxs);
            let world_bounds = [[mins.x, mins.y, mins.z], [maxs.x, maxs.y, maxs.z]];
            row.insts.iter().map(move |inst| DurableRoomGeometry {
                element: row.refno,
                label: format!("{}:{}", row.refno, inst.geo_hash),
                world_bounds,
                mesh_id: inst.geo_hash.clone(),
                mesh_to_world: (row.world_trans * inst.transform)
                    .to_matrix()
                    .as_dmat4(),
            })
        })
        .collect()
}

/// Fixed room-definition view. Construction and calculation have no database
/// handle, global spatial tree or historical-membership dependency.
// `pub`：它出现在 `model::db_adapter::frozen_room_calculator` / `persist_roots_batched` 的公开签名里，
// `e3d_persist_smoke --batched` 要拿着它传；字段仍然私有。
pub struct MemoryRoomCalculator {
    panels: PanelIndex,
    /// 仅由纯内存构造口（[`Self::from_memory_panels`]）填充；走常驻模型（[`Self::new`]）时为 `None`。
    inline_map: Option<RoomPanelMap>,
    /// 可选的纯内存构件网格表（`mesh_id -> PlantMesh`），用于在跨面板边界触发
    /// `NeedsPointCheck` 时直接经 [`world_points_of`] 取世界判定点、免磁盘 `.mesh` I/O；
    /// 未命中时回退至 `panels.mesh_dir()`。
    inline_component_meshes: HashMap<String, PlantMesh>,
    definition_version: String,
}

// 它随任务回执（`batch_worker::DataBatchTaskResult::room_calculator`）走一段，回执要 `Debug`；索引本体不打印，
// 只报代号——日志里认的就是它。
impl std::fmt::Debug for MemoryRoomCalculator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryRoomCalculator")
            .field("definition_version", &self.definition_version)
            .finish_non_exhaustive()
    }
}

/// 一个闭合且朝外的盒子。`TriMeshFlags::ORIENTED` 下 `contains_point` 依赖法线朝向，
/// 从 `room_fixture.rs` 搬过来的（房间流程退役，t-678）：本文件与 `room_predicate` 的
#[cfg(test)]
pub(crate) fn box_mesh_for_test(min: Vec3, max: Vec3) -> PlantMesh {
    let vertices = vec![
        Vec3::new(min.x, min.y, min.z),
        Vec3::new(max.x, min.y, min.z),
        Vec3::new(max.x, max.y, min.z),
        Vec3::new(min.x, max.y, min.z),
        Vec3::new(min.x, min.y, max.z),
        Vec3::new(max.x, min.y, max.z),
        Vec3::new(max.x, max.y, max.z),
        Vec3::new(min.x, max.y, max.z),
    ];
    #[rustfmt::skip]
    let indices = vec![
        0, 2, 1,  0, 3, 2, // -z
        4, 5, 6,  4, 6, 7, // +z
        0, 1, 5,  0, 5, 4, // -y
        3, 7, 6,  3, 6, 2, // +y
        0, 4, 7,  0, 7, 3, // -x
        1, 2, 6,  1, 6, 5, // +x
    ];
    let mut mesh = PlantMesh {
        indices,
        vertices,
        normals: Vec::new(),
        wire_vertices: Vec::new(),
        aabb: None,
    };
    mesh.aabb = mesh.cal_aabb();
    mesh
}

#[cfg(test)]
mod memory_calculation_tests {
    use super::*;
    use crate::model::memory_store::{ProjectedGeometry, ProjectedShape};
    use crate::room::resident::{MeshCache, ResidentForm, ResidentManifest};

    fn record(id: u32, min: f32, max: f32) -> ProjectedGeometry {
        let source = e3d_io::refno::RefNo::new(8000, id);
        ProjectedGeometry {
            record_id: format!("r{id}"),
            geometry_id: e3d_model::elmodl::GeometryId::Element { refno: source.to_string(), },
            source_refno: source,
            dbnum: 8000,
            source_sesno: 12,
            noun: "EQUI".into(),
            mesh_id: format!("mesh{id}"),
            world_transform: glam::DMat4::IDENTITY,
            world_bounds: [[min, 400., 400.], [max, 600., 600.]],
            ancestors: vec![],
            shape: ProjectedShape::Baked,
            tube: None,
        }
    }

    #[test]
    fn component_points_match_the_previous_triangle_mesh_vertices() {
        let dir = tempfile::tempdir().unwrap();
        let mut mesh = box_mesh_for_test(Vec3::ZERO, Vec3::splat(1.));
        mesh.vertices.push(Vec3::splat(1234.));
        mesh.ser_to_file(&dir.path().join("mesh1.mesh")).unwrap();
        let mut input = record(1, 0., 1.);
        input.world_transform = glam::DMat4::from_scale_rotation_translation(
            glam::DVec3::new(2., 3., 4.),
            glam::DQuat::from_rotation_z(0.31),
            glam::DVec3::new(100., 200., 300.),
        );
        let new = memory_model_world_points(&input, dir.path()).unwrap();
        let old = crate::room::resident::build_tri_mesh(
            dir.path(),
            "mesh1",
            input.mesh_to_world().as_mat4(),
        )
        .unwrap();
        let bits = |points: &[Point<Real>]| {
            points
                .iter()
                .map(|p| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()])
                .collect::<BTreeSet<_>>()
        };
        assert_eq!(bits(&new), bits(old.vertices()));
        assert_eq!(new, old.vertices());
    }

    /// 与 flush 时从盘上 `.mesh` 回读取点，**逐位相等**——两边都是 [`world_points_of`] 一处定义（f32 变换、
    /// 含 `inside_count` / `center_dist` 两个排序键。跨面板边的构件（`NeedsPointCheck`）与同构件多实例各一例。
    #[test]
    fn component_points_from_the_in_memory_mesh_equal_the_disk_read_back() {
        let dir = tempfile::tempdir().unwrap();
        // 一块 1000³ 的面板；构件网格是个歪放的单位盒，非平凡变换让 f32 舍入真的参与进来。
        box_mesh_for_test(Vec3::ZERO, Vec3::splat(1000.))
            .ser_to_file(&dir.path().join("panel.mesh"))
            .unwrap();
        let mut component = box_mesh_for_test(Vec3::ZERO, Vec3::splat(1.));
        component.vertices.push(Vec3::splat(4321.)); // 未被引用的顶点：两边都不算
        component
            .ser_to_file(&dir.path().join("mesh30.mesh"))
            .unwrap();
        let panel: RefnoEnum = "7000_1".into();
        let map = RoomPanelMap {
            rooms: vec![RoomPanels {
                room: "7000_2".into(),
                room_num: "R1".into(),
                panels: vec![panel],
            }],
            all_panels: HashSet::from([panel]),
        };
        let mut panel_record = record(1, 0., 1000.);
        panel_record.source_refno = e3d_io::refno::RefNo::new(7000, 1);
        panel_record.dbnum = 7000;
        panel_record.world_bounds = [[0.; 3], [1000.; 3]];
        panel_record.mesh_id = "panel".into();
        let model = Arc::new(ResidentRoomModel::from_projection(
            ResidentManifest {
                form: ResidentForm::Latest,
                key: "source".into(),
            },
            vec![],
            map,
            &[panel_record],
            Arc::<MeshCache>::default(),
        ));
        let calc = MemoryRoomCalculator::new(model, dir.path().to_path_buf()).unwrap();

        // 跨在面板 x=1000 那一面上的构件：盒 900..1100，顶点经变换后一部分在内、一部分在外 → 必走点检查。
        let mut straddling = record(30, 900., 1100.);
        straddling.world_transform = glam::DMat4::from_scale_rotation_translation(
            glam::DVec3::new(200., 200., 200.),
            glam::DQuat::from_rotation_z(0.31),
            glam::DVec3::new(900., 400., 400.),
        );
        // 同一构件的第二个实例，完全在内：与第一个实例合并后 `stronger` 留 inside_count 更大的那条。
        let mut second = record(30, 400., 600.);
        second.record_id = "second-instance".into();
        second.mesh_id = "mesh30".into();
        second.world_transform = glam::DMat4::from_scale_rotation_translation(
            glam::DVec3::new(200., 200., 200.),
            glam::DQuat::IDENTITY,
            glam::DVec3::new(400., 400., 400.),
        );
        let records = [straddling.clone(), second.clone()];

        let from_disk = memory_model_world_points(&straddling, dir.path()).unwrap();
        let from_memory = world_points_of(&component, straddling.mesh_to_world()).unwrap();
        assert_eq!(
            from_memory.len(),
            8,
            "单位盒 8 个被引用的顶点，多出的那个不算"
        );
        let bits = |points: &[Point<Real>]| {
            points
                .iter()
                .map(|p| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()])
                .collect::<Vec<_>>()
        };
        assert_eq!(
            bits(&from_memory),
            bits(&from_disk),
            "取点是同一处定义，逐位相等"
        );
        let per_element = records
            .iter()
            .flat_map(|record| {
                calc.edges_for_record(record, || {
                    ElementShape::from_mesh(component.clone(), record.mesh_to_world())
                })
                .unwrap()
            })
            .collect::<Vec<_>>();
        let from_bake = merge_root_edges(per_element);
        let from_flush = calc.calculate_for_root(&records).unwrap();
        assert_eq!(
            from_bake, from_flush,
            "两条路的边逐字相同（含 inside_count / center_dist）"
        );
        assert_eq!(from_flush.len(), 1, "同构件两实例合并成一条");
        assert_eq!(from_flush[0].member.inside_count, 8, "留下完全在内的那一次");

        assert!(
            calc.edges_for_record(&straddling, || anyhow::bail!("no points"))
                .is_err(),
            "跨面板边的构件要点检查"
        );
        assert_eq!(
            calc.edges_for_record(&second, || panic!("fully inside must not take points"))
                .unwrap().len(),
            1
        );
    }

    /// （有边没边都在册、去重、升序）与收拢后的边装成一份；JSON 来回相等；旧回执没有 `room` 一格 → `None`。
    #[test]
    fn carried_room_edges_round_trip_and_list_every_element_of_the_root() {
        use crate::model::memory_store::{CarriedRoomEdges, RootReceipt};
        let edge = |element: u32, panel: u32, inside: u8, dist: f32| ElementRoomEdge {
            panel: RefnoEnum::from(RefU64::from_two_nums(7000, panel)),
            room_num: format!("R{panel}"),
            member: RoomMember {
                refno: RefnoEnum::from(RefU64::from_two_nums(8000, element)),
                inside_count: inside,
                center_dist: dist,
                relation: Some(MemberRelation::Intersecting),
                overlap_fraction: Some(0.25),
            },
        };
        let a = edge(30, 1, 4, 12.5);
        assert_eq!(ElementRoomEdge::from_carried(&a.to_carried()), a, "wire 形来回不变");

        let elements = [8000u32, 8000, 30, 30, 10]
            .into_iter()
            .map(|seq| RefnoEnum::from(RefU64::from_two_nums(8000, seq)))
            .collect::<Vec<_>>();
        let carried = carry_root_edges(
            "gen-1",
            elements,
            [a.clone(), edge(30, 1, 8, 3.0), edge(10, 2, 2, 9.0)],
        );
        assert_eq!(carried.generation, "gen-1");
        assert_eq!(
            carried.elements,
            ["8000_10", "8000_30", "8000_8000"]
                .into_iter().map(String::from).collect::<Vec<_>>(),
            "全部构件去重升序，没边的 8000_8000 也在册"
        );
        assert_eq!(carried.edges.len(), 2, "同 (构件, 面板) 收成一条");
        let strongest = carried
            .edges
            .iter()
            .find(|e| e.member == "8000_30")
            .expect("30 的那条");
        assert_eq!((strongest.inside_count, strongest.center_dist), (8, 3.0));

        let json = serde_json::to_string(&carried).unwrap();
        let back: CarriedRoomEdges = serde_json::from_str(&json).unwrap();
        assert_eq!(back, carried, "JSON 来回相等");
        let old_receipt: RootReceipt = serde_json::from_str(
            r#"{"source_sesno":12,"model_target":null,"manifest_hash":"m","geometry_count":1}"#,
        )
        .unwrap();
        assert_eq!(
            old_receipt.room, None,
            "旧产物没有 room 一格 → None，flush 走兜底现算"
        );
    }

    #[test]
    fn memory_projection_calculates_without_database_or_global_tree() {
        let dir = tempfile::tempdir().unwrap();
        box_mesh_for_test(Vec3::ZERO, Vec3::splat(1000.))
            .ser_to_file(&dir.path().join("panel.mesh"))
            .unwrap();
        let panel: RefnoEnum = "7000_1".into();
        let map = RoomPanelMap {
            rooms: vec![RoomPanels {
                room: "7000_2".into(),
                room_num: "R1".into(),
                panels: vec![panel],
            }],
            all_panels: HashSet::from([panel]),
        };
        let mut panel_record = record(1, 0., 1000.);
        panel_record.source_refno = e3d_io::refno::RefNo::new(7000, 1);
        panel_record.dbnum = 7000;
        panel_record.world_bounds = [[0.; 3], [1000.; 3]];
        panel_record.mesh_id = "panel".into();
        let model = Arc::new(ResidentRoomModel::from_projection(
            ResidentManifest {
                form: ResidentForm::Latest,
                key: "source".into(),
            },
            vec![],
            map,
            &[panel_record],
            Arc::<MeshCache>::default(),
        ));
        let model_sesno = 12;
        let rooms_version = model.input_version();
        let calc = MemoryRoomCalculator::new(model, dir.path().to_path_buf()).unwrap();
        let inside = record(10, 400., 600.);
        let outside = record(20, 1400., 1600.);
        let full = calc
            .calculate_with_points(
                8000,
                model_sesno,
                &rooms_version,
                &[inside.clone(), outside.clone()],
                |_| panic!("fully inside/outside must not load mesh points"),
            )
            .unwrap();
        assert_eq!(full.len(), 1);
        assert_eq!(full[0].member.inside_count, 8);
        let moved = record(10, 1400., 1600.);
        assert!(
            calc.calculate(8000, model_sesno, &rooms_version, &[moved])
                .unwrap()
                .is_empty()
        );
        assert!(
            calc.calculate(8000, model_sesno, &rooms_version, &[])
                .unwrap()
                .is_empty()
        );
        // Multiple instances of the same element keep their individual boxes.
        let mut far = record(10, 2400., 2600.);
        far.record_id = "second-instance".into();
        let split = calc
            .calculate(8000, model_sesno, &rooms_version, &[inside, far])
            .unwrap();
        assert_eq!(split.len(), 1);
        assert_eq!(split[0].member.center_dist, full[0].member.center_dist);
        let straddling = record(30, 900., 1100.);
        let edges = calc
            .calculate_with_points(
                8000,
                model_sesno,
                &rooms_version,
                &[straddling.clone()],
                |_| Ok(ElementShape::from_points(vec![Point::new(950., 500., 500.)])),
            )
            .unwrap();
        assert_eq!(edges.len(), 1);
        assert!(
            calc.calculate_with_points(8000, model_sesno, &rooms_version, &[straddling], |_| {
                anyhow::bail!("local mesh missing")
            })
            .is_err()
        );
        assert!(calc.calculate(8000, model_sesno, "old-rooms", &[]).is_err());
        assert!(calc.calculate(8000, -1, &rooms_version, &[]).is_err());
        assert!(
            calc.calculate(7000, model_sesno, &rooms_version, &[outside])
                .is_err()
        );
        let fully_inside = [record(11, 400., 600.)];
        let sql = calc.render_root_room_edges(
            &fully_inside,
            &calc.calculate_for_root(&fully_inside).unwrap(),
        );
        assert!(
            !sql.contains(ROOM_PROTECTED_PANELS_VAR) && !sql.contains("NOT IN"),
            "面板齐备时不该出现保护集: {sql}"
        );
    }

    /// 整批根「room calculator unavailable」判死（0.1.25 现场：1112 `18/18`、7997 `6772/6772`）。
    /// 保护集一根只绑一次（`LET $room_protected_panels`），每个构件的 `DELETE` 引用它。
    #[test]
    fn a_registered_panel_without_geometry_is_protected_not_blocking() {
        let dir = tempfile::tempdir().unwrap();
        box_mesh_for_test(Vec3::ZERO, Vec3::splat(1000.))
            .ser_to_file(&dir.path().join("panel.mesh"))
            .unwrap();
        let panel: RefnoEnum = "7000_1".into();
        let bare: RefnoEnum = "7000_3".into();
        let map = RoomPanelMap {
            rooms: vec![
                RoomPanels {
                    room: "7000_2".into(),
                    room_num: "R1".into(),
                    panels: vec![panel],
                },
                RoomPanels {
                    room: "7000_4".into(),
                    room_num: "R2".into(),
                    panels: vec![bare],
                },
            ],
            all_panels: HashSet::from([panel, bare]),
        };
        let mut panel_record = record(1, 0., 1000.);
        panel_record.source_refno = e3d_io::refno::RefNo::new(7000, 1);
        panel_record.dbnum = 7000;
        panel_record.world_bounds = [[0.; 3], [1000.; 3]];
        panel_record.mesh_id = "panel".into();
        let model = Arc::new(ResidentRoomModel::from_projection(
            ResidentManifest {
                form: ResidentForm::Latest,
                key: "source".into(),
            },
            vec![],
            map,
            &[panel_record],
            Arc::<MeshCache>::default(),
        ));
        assert_eq!(
            model.missing_panels,
            vec![bare],
            "夹具前提：7000_3 在册、没几何"
        );

        let calc = MemoryRoomCalculator::new(model, dir.path().to_path_buf())
            .expect("缺几何的面板不阻断计算器（ADR-073 D9）");
        assert_eq!(calc.missing_panels(), &[bare]);
        let ordinary: RefnoEnum = "7000_5".into();
        let targeted = crate::room::edge_recompute::render_recalc_panel_topology_statements(
            &calc, [panel, ordinary, panel],
        );
        let cleanup = format!("DELETE {}<-room_relate WHERE in NOT IN [{}]", panel.to_pe_key(), bare.to_pe_key());
        assert_eq!(targeted.matches(&cleanup).count(), 1, "{targeted}");
        assert!(!targeted.contains(&format!("{}<-room_relate", ordinary.to_pe_key())));
        assert!(targeted.contains("INSERT RELATION INTO room_panel_relate"));
        let inside = record(10, 400., 600.);
        let far = record(20, 5400., 5600.);
        let records = [inside.clone(), far.clone()];
        let edges = calc.calculate_for_root(&records).unwrap();
        assert_eq!(edges.len(), 1, "有几何的面板照常判定");

        let sql = calc.render_root_room_edges(&records, &edges);
        let binding = format!(
            "LET {ROOM_PROTECTED_PANELS_VAR} = [{}];\n",
            bare.to_pe_key()
        );
        assert!(sql.starts_with(&binding), "一根一句保护集绑定: {sql}");
        assert_eq!(
            sql.matches(&format!("LET {ROOM_PROTECTED_PANELS_VAR}"))
                .count(),
            1,
            "两个构件共用同一句绑定: {sql}"
        );
        let deletes = sql.lines().filter(|line| line.starts_with("DELETE ") && line.contains("<-room_relate")).collect::<Vec<_>>();
        assert_eq!(deletes.len(), 1, "一根的构件入边合成一句多目标 DELETE: {sql}");
        assert!(
            deletes[0].ends_with(&format!(" WHERE in NOT IN {ROOM_PROTECTED_PANELS_VAR};")),
            "那一句 DELETE 必须让开保护集: {sql}"
        );
        for record in &records {
            let element =
                crate::model_domain::generation_root::refno_from_e3d(record.source_refno);
            assert!(
                deletes[0].contains(&format!("{}<-room_relate", element.to_pe_key())),
                "构件 {element} 必须是那一句 DELETE 的目标: {sql}"
            );
        }
        assert!(
            sql.contains("INSERT RELATION INTO room_relate"),
            "有几何的面板的边照常写回: {sql}"
        );
        assert_eq!(sql.matches(bare.to_pe_key().as_str()).count(), 1, "保护集名单只在绑定里出现一次，不逐构件展开: {sql}");
    }

    /// 不同文件版本 → 同代（一个 DESI 前进却没动房间 / 面板时旧 ACK 照旧有效）；面板几何变了 → 换代。
    #[test]
    fn the_resident_generation_follows_the_calculation_input_not_the_file_composite() {
        let dir = tempfile::tempdir().unwrap();
        let panel: RefnoEnum = "7000_1".into();
        let map = || RoomPanelMap {
            rooms: vec![RoomPanels {
                room: "7000_2".into(),
                room_num: "R1".into(),
                panels: vec![panel],
            }],
            all_panels: HashSet::from([panel]),
        };
        let mut panel_record = record(1, 0., 1000.);
        panel_record.source_refno = e3d_io::refno::RefNo::new(7000, 1);
        panel_record.dbnum = 7000;
        panel_record.world_bounds = [[0.; 3], [1000.; 3]];
        panel_record.mesh_id = "panel".into();
        let build = |key: &str, record: &ProjectedGeometry| {
            Arc::new(ResidentRoomModel::from_projection(
                ResidentManifest {
                    form: ResidentForm::Latest,
                    key: key.into(),
                },
                vec![],
                map(),
                std::slice::from_ref(record),
                Arc::<MeshCache>::default(),
            ))
        };
        let v1 =
            MemoryRoomCalculator::new(build("files-v1", &panel_record), dir.path().to_path_buf())
                .unwrap();
        let v2 =
            MemoryRoomCalculator::new(build("files-v2", &panel_record), dir.path().to_path_buf())
                .unwrap();
        assert_eq!(v1.resident_generation(), v2.resident_generation(), "文件前进但房间 / 面板没变：同代");
        let mut moved = panel_record.clone();
        moved.world_transform = glam::DMat4::from_translation(glam::DVec3::new(10., 0., 0.));
        let v3 =
            MemoryRoomCalculator::new(build("files-v2", &moved), dir.path().to_path_buf()).unwrap();
        assert_ne!(v1.resident_generation(), v3.resident_generation(), "面板几何变了：换代");
    }

    /// 判据版本参与代号：同一份房间 / 面板输入，换判据版本就换代（判据改动自动触发整库重算）。
    #[test]
    fn the_resident_generation_changes_when_the_predicate_version_changes() {
        let dir = tempfile::tempdir().unwrap();
        let panel: RefnoEnum = "7000_1".into();
        let map = RoomPanelMap {
            rooms: vec![RoomPanels {
                room: "7000_2".into(),
                room_num: "R1".into(),
                panels: vec![panel],
            }],
            all_panels: HashSet::from([panel]),
        };
        let mut panel_record = record(1, 0., 1000.);
        panel_record.source_refno = e3d_io::refno::RefNo::new(7000, 1);
        panel_record.dbnum = 7000;
        panel_record.world_bounds = [[0.; 3], [1000.; 3]];
        panel_record.mesh_id = "panel".into();
        let model = Arc::new(ResidentRoomModel::from_projection(
            ResidentManifest {
                form: ResidentForm::Latest,
                key: "files-v1".into(),
            },
            vec![],
            map,
            std::slice::from_ref(&panel_record),
            Arc::<MeshCache>::default(),
        ));
        let calculator = MemoryRoomCalculator::new(model.clone(), dir.path().to_path_buf()).unwrap();
        assert_eq!(
            calculator.resident_generation(),
            model.input_version_with(crate::room::predicate::PREDICATE_VERSION),
            "常驻代号就是按当前判据版本算的摘要"
        );
        assert_ne!(
            model.input_version_with(crate::room::predicate::PREDICATE_VERSION),
            model.input_version_with("room-predicate-some-other-version"),
            "判据版本变了：换代"
        );
    }
}

impl MemoryRoomCalculator {
    #[cfg(test)]
    pub(crate) fn calculate_with_component_bvh(
        &self,
        dbnum: u32,
        model_sesno: i32,
        room_definition_version: &str,
        records: &[crate::model::memory_store::ProjectedGeometry],
    ) -> anyhow::Result<Vec<ElementRoomEdge>> {
        self.calculate_with_points(
            dbnum,
            model_sesno,
            room_definition_version,
            records,
            |record| memory_model_shape(record, self.panels.mesh_dir()),
        )
    }

    /// 从任务开工时冻住的常驻模型建索引。**在册却没几何的面板不阻断**（ADR-073 D9，2026-09-16）：
    /// 事；房间体制本身没起来由 [`crate::room::resident::ensure_ready`] 在取模型时拦。
    pub(crate) fn new(model: Arc<ResidentRoomModel>, mesh_dir: PathBuf) -> anyhow::Result<Self> {
        let registered: Vec<_> = model
            .map
            .rooms
            .iter()
            .flat_map(|room| room.panels.iter().copied())
            .unique()
            .collect();
        let mut panels = PanelIndex {
            mesh_dir,
            resident: Some(model.clone()),
            ..Default::default()
        };
        fill_panel_index_from_resident(&mut panels, &model.map, &registered, &model);
        Ok(Self {
            panels,
            inline_map: None,
            inline_component_meshes: HashMap::new(),
            definition_version: model.input_version(),
        })
    }

    /// 纯内存构造最小房间计算器：仅接收房间面板映射与面板内存三角网（`(panel, mesh, world_transform)`），
    /// 无需常驻模型、E3D 文件或磁盘 `.mesh` 目录，可直接传入
    /// [`crate::model::db_adapter::recompute_dbnum_room_edges`]。
    /// - `definition_version` 由房间映射与全部在册可用面板的包围盒/网格指纹经 SHA-256 确定性算出。
    pub fn from_memory_panels(
        map: RoomPanelMap,
        panel_meshes: impl IntoIterator<Item = (RefnoEnum, PlantMesh, Mat4)>,
    ) -> anyhow::Result<Self> {
        use sha2::{Digest, Sha256};

        let mut grouped: std::collections::BTreeMap<RefnoEnum, (Aabb, PanelMeshes)> =
            std::collections::BTreeMap::new();
        for (panel, mesh, transform) in panel_meshes {
            if map.room_num_of(panel).is_none() {
                continue;
            }
            let tri_mesh = crate::room::predicate::panel_tri_mesh_checked(&mesh, transform)
                .map_err(|refusal| anyhow::anyhow!("invalid in-memory room panel mesh: {panel}: {refusal}"))?;
            let piece_aabb = *tri_mesh.local_aabb();
            anyhow::ensure!(
                aabb_is_usable(&piece_aabb),
                "invalid in-memory room panel bounds: {panel}"
            );
            let entry = grouped.entry(panel).or_insert_with(|| {
                (
                    piece_aabb,
                    PanelMeshes {
                        world_aabbs: Vec::new(),
                        tri_meshes: Vec::new(),
                        failures: Vec::new(),
                    },
                )
            });
            entry.0.merge(&piece_aabb);
            anyhow::ensure!(aabb_is_usable(&entry.0), "invalid merged room panel bounds: {panel}");
            entry.1.world_aabbs.push(piece_aabb);
            entry.1.tri_meshes.push(Arc::new(tri_mesh));
        }

        let registered: Vec<RefnoEnum> = map
            .rooms
            .iter()
            .flat_map(|room| room.panels.iter().copied())
            .unique()
            .collect();
        let mut panels = PanelIndex::default();
        let mut geom_fingerprint: Vec<(String, [u32; 6], Vec<(usize, usize)>)> = Vec::new();
        for panel in &registered {
            let Some(owner) = map.room_of_panel(*panel) else {
                continue;
            };
            if let Some((world_aabb, built_meshes)) = grouped.remove(panel) {
                let mesh_sig: Vec<(usize, usize)> = built_meshes
                    .tri_meshes
                    .iter()
                    .map(|tri| (tri.vertices().len(), tri.indices().len()))
                    .collect();
                geom_fingerprint.push((
                    panel.to_string(),
                    [
                        world_aabb.mins.x.to_bits(),
                        world_aabb.mins.y.to_bits(),
                        world_aabb.mins.z.to_bits(),
                        world_aabb.maxs.x.to_bits(),
                        world_aabb.maxs.y.to_bits(),
                        world_aabb.maxs.z.to_bits(),
                    ],
                    mesh_sig,
                ));
                panels.boxes.push(world_aabb);
                panels.entries.push(PanelEntry {
                    panel: *panel,
                    room: owner.room,
                    room_num: owner.room_num.clone(),
                    world_aabb,
                    inst: None,
                    mesh_cache: OnceLock::from(built_meshes),
                });
            } else {
                panels.missing.push(*panel);
            }
        }
        panels.missing.sort_by_key(RefnoEnum::to_string);

        let mut rooms_sig: Vec<_> = map
            .rooms
            .iter()
            .map(|room| {
                let mut sorted_panels = room.panels.clone();
                sorted_panels.sort();
                (room.room.to_string(), room.room_num.clone(), sorted_panels)
            })
            .collect();
        rooms_sig.sort();
        let mut excluded_sig: Vec<_> = map.all_panels.iter().copied().collect();
        excluded_sig.sort();
        geom_fingerprint.sort_by(|a, b| a.0.cmp(&b.0));

        let mut digest = Sha256::new();
        digest.update(b"room-memory-inline-v1");
        digest.update(crate::room::predicate::PREDICATE_VERSION.as_bytes());
        digest.update([0u8]);
        digest.update(format!("{rooms_sig:?}:{excluded_sig:?}:{geom_fingerprint:?}").as_bytes());
        let definition_version = hex::encode(digest.finalize());

        Ok(Self {
            panels,
            inline_map: Some(map),
            inline_component_meshes: HashMap::new(),
            definition_version,
        })
    }

    /// 附加纯内存构件网格查找表（`mesh_id -> PlantMesh`），使跨面板边界触发
    pub fn with_component_meshes(mut self, meshes: HashMap<String, PlantMesh>) -> Self {
        self.inline_component_meshes = meshes;
        self
    }

    /// 本台计算器冻结的房间定义版本摘要（与落库回执 `PublicationAck::room_generation` 同源）。
    pub fn definition_version(&self) -> &str {
        &self.definition_version
    }

    /// 在册但无可用几何的保护集面板列表（ADR-073 D9）。
    pub fn missing_panel_refnos(&self) -> &[RefnoEnum] {
        self.missing_panels()
    }

    /// 在册却没进索引的面板（[`PanelIndex::missing_panels`] 同一份）：逐根写边的保护集，
    pub(crate) fn missing_panels(&self) -> &[RefnoEnum] {
        self.panels.missing_panels()
    }

    /// 这台计算器背后的常驻模型覆盖的 MDB 设计库清单——`/rooms/rebuild` 逐库循环与
    /// `/health` 欠账点名的「期望集」口径（`run_rooms_rebuild` 拿的是
    /// `RebuildOutcome::expected_dbnums()`，两边同源：都来自冻结令牌枚举出的库）。
    /// 库内查询那条路（无常驻）拿不到这份清单，给 `None`。
    pub(crate) fn expected_dbnums(&self) -> Option<&[u32]> {
        self.panels
            .resident
            .as_deref()
            .map(|model| model.expected_dbnums.as_slice())
    }

    fn resolve_element_shape<G: RoomInput>(&self, record: &G) -> anyhow::Result<ElementShape> {
        if let Some(mesh) = self.inline_component_meshes.get(record.mesh_id()) {
            ElementShape::from_mesh(mesh.clone(), record.mesh_to_world())
                .with_context(|| format!("in-memory component mesh {}", record.mesh_id()))
        } else {
            memory_model_shape(record, self.panels.mesh_dir())
        }
    }

    /// `model_sesno`：记录的 `source_sesno` 不得越过它（算的是哪一版模型）；
    /// `room_definition_version`：调用方以为的面板索引版本，与本计算器建索引时的那一版不符就拒算。
    /// （原先这两格装在 `dbnum_state` 的房间输入版本结构里，那个结构随第三枚水位退了，ADR-073 D2。）
    pub(crate) fn calculate(
        &self,
        dbnum: u32,
        model_sesno: i32,
        room_definition_version: &str,
        records: &[crate::model::memory_store::ProjectedGeometry],
    ) -> anyhow::Result<Vec<ElementRoomEdge>> {
        #[cfg(test)]
        let mut reads = HashMap::<String, usize>::new();
        let result = self.calculate_with_points(
            dbnum,
            model_sesno,
            room_definition_version,
            records,
            |record| {
                #[cfg(test)]
                {
                    *reads.entry(record.mesh_id.clone()).or_default() += 1;
                }
                self.resolve_element_shape(record)
            },
        );
        #[cfg(test)]
        println!(
            "ROOM_MESH_READS dbnum={dbnum} records={} reads={} unique={}",
            records.len(),
            reads.values().sum::<usize>(),
            reads.len()
        );
        result
    }

    fn calculate_with_points(
        &self,
        dbnum: u32,
        model_sesno: i32,
        room_definition_version: &str,
        records: &[crate::model::memory_store::ProjectedGeometry],
        shape: impl FnMut(
            &crate::model::memory_store::ProjectedGeometry,
        ) -> anyhow::Result<ElementShape>,
    ) -> anyhow::Result<Vec<ElementRoomEdge>> {
        anyhow::ensure!(
            model_sesno >= 0
                && !room_definition_version.is_empty()
                && room_definition_version == self.definition_version,
            "room definition version changed"
        );
        for record in records {
            anyhow::ensure!(
                record.dbnum == dbnum && i64::from(record.source_sesno) <= i64::from(model_sesno),
                "room model input is outside the frozen file window"
            );
        }
        self.calculate_edges(records, shape)
    }

    /// 逐根房间归属（ADR-073 D1）：一根的模型算完，紧接着用它的内存投影算这一根名下每个
    /// 的 `room_stage`）。
    pub(crate) fn calculate_for_root<G: RoomInput>(
        &self,
        records: &[G],
    ) -> anyhow::Result<Vec<ElementRoomEdge>> {
        self.calculate_edges(records, |record| self.resolve_element_shape(record))
    }

    /// 这台计算器冻结的 resident generation——**计算输入的摘要**（`ResidentRoomModel::input_version`：
    /// 防止旧房间拓扑冒充新代：一个 DESI 前进却没动任何房间 / 面板时摘要不变，旧 ACK 照旧有效；
    pub(crate) fn resident_generation(&self) -> &str {
        &self.definition_version
    }

    /// 冻结那一刻的房间 → 面板现状（谁是面板、面板属于哪间在册的房）。
    pub(crate) fn room_panel_map(&self) -> &RoomPanelMap {
        if let Some(model) = self.panels.resident.as_deref() {
            &model.map
        } else {
            self.inline_map
                .as_ref()
                .expect("a memory room calculator always carries a room panel map")
        }
    }

    /// 不做成员判定的面板：冻结那一刻的全部房间面板（`RoomPanelMap::all_panels`，在册与命名不合规的都算）。
    /// [`Self::edges_for_record`] 跳过的就是这个集合；不属于任何房间的 PANE（甲板、舱壁一类结构板）照常算成员。
    /// 反查（`room::reverse::affected_roots`）剔树上候选时必须用同一个集合。
    pub(crate) fn room_panels(&self) -> &HashSet<RefnoEnum> {
        &self.room_panel_map().all_panels
    }

    /// 房间号为空或不合命名规则、装载时被筛掉的房间的面板数：它们不进成员判定，里面的构件不会有房间号。
    pub(crate) fn unnumbered_room_panels(&self) -> usize {
        let map = self.room_panel_map();
        let numbered: HashSet<RefnoEnum> = map.rooms.iter().flat_map(|room| room.panels.iter().copied()).collect();
        map.all_panels.iter().filter(|panel| !numbered.contains(panel)).count()
    }

    /// 一根的两张房间边，拼进该根落库的**同一笔**事务（ADR-073 D1 / W2；模型行在前、这一段在后）。
    /// 先删后插：这一根投影里全部构件合成**一句**多目标 `DELETE a<-room_relate, b<-room_relate, …`
    /// （每个目标只删 `out` = 该构件的边，提到整根最前不会误删本根后面写回的边），再逐构件把算出来的
    /// 成员边 `INSERT RELATION` 回去——新归属为空的构件只剩那句 DELETE，旧边随之清掉。构件本身是
    /// 面板（在册与否都算）时再补 `room_panel_relate` 那一半：删掉指向它的旧 `房间 → 面板` 入边，
    /// 构件不在 `records` 里，它的边由对账删除那一半清（`model::db_adapter::room_edges_to_clear`）。
    /// 语句以 `;\n` 收尾，直接 `push_str` 进发布事务的语句串。
    /// 必然算不出指向它们的边，`DELETE` 若照样清掉就是拿「没算」当「算出来是空的」。保护集非空时
    /// 这一根先 `LET $room_protected_panels = [...]` 一句，每个构件的 `DELETE` 带
    /// `WHERE in NOT IN $room_protected_panels`——一根一份名单，不逐构件重复整张列表（几何覆盖稀疏的
    pub(crate) fn render_root_room_edges<G: RoomInput>(
        &self,
        records: &[G],
        edges: &[ElementRoomEdge],
    ) -> String {
        self.render_element_edges(records.iter().map(RoomInput::element), edges)
    }

    pub(crate) fn render_element_edges(
        &self,
        elements: impl IntoIterator<Item = RefnoEnum>,
        edges: &[ElementRoomEdge],
    ) -> String {
        let map = self.room_panel_map();
        let mut by_element = std::collections::BTreeMap::<RefnoEnum, Vec<ElementRoomEdge>>::new();
        for element in elements {
            by_element.entry(element).or_default();
        }
        for edge in edges {
            by_element
                .entry(edge.member.refno)
                .or_default()
                .push(edge.clone());
        }
        let mut out = String::new();
        let protected = self.missing_panels();
        let guard = if by_element.is_empty() || protected.is_empty() {
            None
        } else {
            out.push_str(&render_protected_panels_binding(protected));
            out.push_str(";\n");
            Some(ROOM_PROTECTED_PANELS_VAR)
        };
        if !by_element.is_empty() {
            let elements = by_element.keys().copied().collect::<Vec<_>>();
            out.push_str(&render_room_relate_delete(&elements, guard));
            out.push_str(";\n");
        }
        for (element, edges) in &by_element {
            let mut statements = Vec::from_iter(render_room_relate_insert(*element, edges));
            if map.all_panels.contains(element) {
                statements.extend(render_panel_room_topology_statements(
                    *element,
                    map.room_of_panel(*element),
                ));
            }
            for statement in statements {
                out.push_str(&statement);
                out.push_str(";\n");
            }
        }
        out
    }

    /// 一块面板此刻的 `room_panel_relate` 那一半（与 [`Self::render_root_room_edges`] 对面板元素写的同一句：先删指向它的
    /// 旧入边，在册再写回本代的；不在册 = 只删）。定向重算拿它给要反查的面板（`PanelDelta::recalc`）补自己的拓扑边
    pub(crate) fn render_panel_topology_statements(&self, panel: RefnoEnum) -> Vec<String> {
        let map = self.room_panel_map();
        let mut statements = render_panel_room_topology_statements(panel, map.room_of_panel(panel));
        // 定向反查已排除在册面板，面板自己的根可能不会重写。与逐根发布一样，
        // 在同一笔事务里清掉它作为普通成员时的旧入边，保留缺几何面板的保护边。
        // 连续撤销/恢复取最后一代身份，已退出面板集合的普通构件不能再清。
        if map.all_panels.contains(&panel) {
            let protected = self.missing_panels();
            let guard = (!protected.is_empty())
                .then(|| format!("[{}]", render_protected_panel_keys(protected)));
            statements.insert(0, render_room_relate_delete(&[panel], guard.as_deref()));
        }
        statements
    }

    fn calculate_edges<G: RoomInput>(
        &self,
        records: &[G],
        mut shape: impl FnMut(&G) -> anyhow::Result<ElementShape>,
    ) -> anyhow::Result<Vec<ElementRoomEdge>> {
        let mut edges = Vec::new();
        for record in records {
            edges.extend(self.edges_for_record(record, || shape(record))?);
        }
        Ok(merge_root_edges(edges))
    }

    /// **一件几何**对着候选面板的归属边（未与同构件的其它实例合并；合并见 [`merge_root_edges`]）。
    /// （它另有 `room_panel_relate` 那一半，见 [`Self::render_root_room_edges`]）；世界盒不可用 `Err`；
    /// 盒 → 候选面板（[`PanelIndex::candidate_slots`]）→ 每片面板网格 [`membership_by_aabb`]，只有
    /// 不影响结果——盘上回读（[`memory_model_world_points`]）与 bake 手上的网格都经 [`world_points_of`]
    /// 同一个函数取点，数值一个不差（源码钉 `component_points_from_the_in_memory_mesh_equal_the_disk_read_back`）。
    /// 细判一律经 [`element_membership`]（与复核判定器同一份精确关系）：包围盒定不了的面板才取元素几何，
    /// 一件几何最多取一次。
    pub(crate) fn edges_for_record<G: RoomInput>(
        &self,
        record: &G,
        shape: impl FnOnce() -> anyhow::Result<ElementShape>,
    ) -> anyhow::Result<Vec<ElementRoomEdge>> {
        let element = record.element();
        if self.room_panel_map().all_panels.contains(&element) {
            return Ok(Vec::new());
        }
        let [mins, maxs] = record.world_bounds();
        let bounds = Aabb::new(mins.into(), maxs.into());
        anyhow::ensure!(
            aabb_is_usable(&bounds),
            "invalid room input bounds: {}",
            record.label()
        );
        let mut edges = HashMap::<RefnoEnum, ElementRoomEdge>::new();
        let mut element_shape = LazyElement::new(shape);
        for slot in self.panels.candidate_slots(&bounds) {
            let candidate = self.panels.entry(slot);
            let meshes = self.panels.meshes(candidate);
            anyhow::ensure!(
                meshes.failures.is_empty() && !meshes.tri_meshes.is_empty(),
                "room panel mesh incomplete: {}",
                candidate.panel
            );
            for mesh in &meshes.tri_meshes {
                let membership = element_membership(mesh, &bounds, &mut element_shape)
                    .with_context(|| format!("{} against panel {}", record.label(), candidate.panel))?;
                if let Some(membership) = membership {
                    merge_element_edge(&mut edges, candidate, element, &bounds, membership);
                }
            }
        }
        Ok(edges.into_values().collect())
    }
}

/// 复核（只读，[`crate::room::audit`]）：一件几何对着生产粗筛的每片候选面板网格，生产判据怎么说、判定器怎么说。
impl MemoryRoomCalculator {
    pub(crate) fn audit_room_meshes(&self) -> std::collections::BTreeMap<String, Vec<PlantMesh>> {
        let mut rooms = std::collections::BTreeMap::<String, Vec<PlantMesh>>::new();
        for entry in &self.panels.entries {
            let meshes = self.panels.meshes(entry);
            rooms.entry(entry.room.to_string()).or_default().extend(
                meshes.tri_meshes.iter().map(|tri| crate::room::predicate::plant_mesh_of(tri))
            );
        }
        rooms
    }

    pub(crate) fn mesh_dir(&self) -> &Path {
        self.panels.mesh_dir()
    }

    /// `production` 就是 [`Self::edges_for_record`] 对这块面板写的那条边（未与同构件的其它实例合并）。
    /// 元素网格只在有候选面板时取。构件本身是房间面板时与生产一样不判，没有行。
    pub(crate) fn audit_record<G: RoomInput>(
        &self,
        record: &G,
        element_mesh: impl FnOnce() -> anyhow::Result<PlantMesh>,
    ) -> anyhow::Result<Vec<crate::room::audit::AuditRow>> {
        let element = record.element();
        if self.room_panels().contains(&element) {
            return Ok(Vec::new());
        }
        let [mins, maxs] = record.world_bounds();
        let bounds = Aabb::new(mins.into(), maxs.into());
        anyhow::ensure!(aabb_is_usable(&bounds), "invalid room input bounds: {}", record.label());
        // 复核要独立于生产的粗筛：候选取「存的世界盒」和「真实网格的世界盒」两边的并集，
        // 存的盒子偏了也照样拿网格判，漏判不会被记成「房间号缺失」。
        let element_mesh = element_mesh()?;
        let mesh_to_world = record.mesh_to_world();
        let element_tri = crate::room::predicate::element_tri_mesh(&element_mesh, mesh_to_world.as_mat4());
        anyhow::ensure!(element_tri.is_some(), "element mesh does not build a trimesh: {}", record.label());
        let mut slots = self.panels.candidate_slots(&bounds);
        if let Some(tri) = element_tri.as_ref() {
            for slot in self.panels.candidate_slots(tri.local_aabb()) {
                if !slots.contains(&slot) {
                    slots.push(slot);
                }
            }
        }
        if slots.is_empty() {
            return Ok(Vec::new());
        }
        let production: HashMap<RefnoEnum, crate::room::audit::ProductionEdge> = self
            .edges_for_record(record, || ElementShape::from_mesh(element_mesh.clone(), mesh_to_world))?
            .into_iter()
            .map(|edge| {
                let edge_member = edge.member;
                (
                    edge.panel,
                    crate::room::audit::ProductionEdge {
                        center_dist: edge_member.center_dist,
                        inside_count: edge_member.inside_count,
                        relation: edge_member.relation,
                        overlap_fraction: edge_member.overlap_fraction,
                    },
                )
            })
            .collect();
        let (element_name, label) = (element.to_string(), record.label());
        let mut rows = Vec::new();
        for slot in slots {
            let candidate = self.panels.entry(slot);
            let pieces = self
                .panels
                .meshes(candidate)
                .tri_meshes
                .iter()
                .map(|piece| {
                    crate::room::audit::judge_piece(piece, element_tri.as_ref(), &element_mesh, mesh_to_world)
                })
                .collect();
            rows.extend(crate::room::audit::rows_for_panel(
                (&element_name, &label, &candidate.panel.to_string(), &candidate.room.to_string(), &candidate.room_num),
                production.get(&candidate.panel).copied(),
                pieces,
            ));
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;
    use crate::room::audit::{AuditClass, Relation};

    /// F1 穿房直管：盒角全在房外（`inside_count` 0），但表面相交——生产现在与判定器同源，写出相交边，复核判一致。
    #[test]
    fn a_pipe_through_the_room_is_written_and_the_audit_agrees() {
        let panel: RefnoEnum = "7000_1".into();
        let map = RoomPanelMap {
            rooms: vec![RoomPanels { room: "7000_2".into(), room_num: "R1".into(), panels: vec![panel] }],
            all_panels: HashSet::from([panel]),
        };
        let calc = MemoryRoomCalculator::from_memory_panels(
            map,
            [(panel, box_mesh_for_test(Vec3::ZERO, Vec3::splat(1000.0)), Mat4::IDENTITY)],
        )
        .unwrap();
        let pipe = box_mesh_for_test(Vec3::new(-500.0, 450.0, 450.0), Vec3::new(1500.0, 550.0, 550.0));
        let input = BakedRoomInput {
            element: "8000_10".into(),
            label: "pipe".into(),
            world_bounds: [[-500.0, 450.0, 450.0], [1500.0, 550.0, 550.0]],
            mesh_id: "pipe".into(),
            mesh_to_world: DMat4::IDENTITY,
        };
        let rows = calc.audit_record(&input, || Ok(pipe.clone())).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        let row = &rows[0];
        assert_eq!(row.panel, panel.to_string());
        assert_eq!(row.room_num, "R1");
        let production = row.production.as_ref().expect("生产必须写出这条相交边");
        assert_eq!(production.inside_count, 0);
        assert_eq!(production.relation, Some(MemberRelation::Intersecting));
        assert!((production.overlap_fraction.unwrap() - 0.5).abs() < 1e-6, "{row:?}");
        assert_eq!(row.relation, Relation::Intersecting);
        assert!(row.panel_closed);
        assert!((row.overlap_fraction.unwrap() - 0.5).abs() < 1e-6, "{row:?}");
        assert_eq!(row.class, AuditClass::Agree);
    }

    fn audit_boxes(panels: Vec<PlantMesh>, mesh: PlantMesh, bounds: [[f32; 3]; 2])
        -> anyhow::Result<Vec<crate::room::audit::AuditRow>>
    {
        let panel: RefnoEnum = "7000_1".into();
        let map = RoomPanelMap {
            rooms: vec![RoomPanels { room: "7000_2".into(), room_num: "R1".into(), panels: vec![panel] }],
            all_panels: HashSet::from([panel]),
        };
        let calc = MemoryRoomCalculator::from_memory_panels(
            map,
            panels.into_iter().map(|mesh| (panel, mesh, Mat4::IDENTITY)),
        )?;
        let input = BakedRoomInput {
            element: "8000_11".into(),
            label: "audit-box".into(),
            world_bounds: bounds,
            mesh_id: "box".into(),
            mesh_to_world: DMat4::IDENTITY,
        };
        calc.audit_record(&input, || Ok(mesh))
    }

    fn cube(min: f32, max: f32) -> PlantMesh {
        box_mesh_for_test(Vec3::splat(min), Vec3::splat(max))
    }

    fn shells(mut first: PlantMesh, second: PlantMesh) -> PlantMesh {
        let offset = first.vertices.len() as u32;
        first.vertices.extend(second.vertices);
        first.indices.extend(second.indices.into_iter().map(|i| i + offset));
        first.aabb = first.cal_aabb();
        first
    }

    #[test]
    fn partial_enclosure_of_a_multi_shell_panel_counts_in_either_order() {
        for panel in [shells(cube(1., 3.), cube(8., 10.)), shells(cube(8., 10.), cube(1., 3.))] {
            let rows = audit_boxes(vec![panel.clone()], cube(0., 4.), [[0.; 3], [4.; 3]]).unwrap();
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            assert_eq!(row.relation, Relation::Intersecting);
            let edge = row.production.expect("只包住一块闭壳也有归属");
            assert_eq!(edge.relation, Some(MemberRelation::Intersecting));
            assert!((edge.overlap_fraction.unwrap() - 0.125).abs() < 1e-9);
            assert_eq!(row.class, AuditClass::Agree);

            let both = audit_boxes(vec![panel], cube(0., 11.), [[0.; 3], [11.; 3]]).unwrap();
            assert_eq!(both[0].relation, Relation::Encloses);
            assert!((both[0].production.unwrap().overlap_fraction.unwrap() - 16. / 1331.).abs() < 1e-9);
        }
        let rows = audit_boxes(vec![cube(1., 3.), cube(8., 10.)], cube(0., 4.), [[0.; 3], [4.; 3]]).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.class == AuditClass::Agree));
        assert!((rows[0].production.unwrap().overlap_fraction.unwrap() - 0.125).abs() < 1e-9);
    }

    #[test]
    fn an_element_spanning_a_void_is_not_fully_inside() {
        let mut void = cube(4., 6.);
        for triangle in void.indices.chunks_exact_mut(3) {
            triangle.swap(1, 2);
        }
        let panel = shells(cube(0., 10.), void);
        let rows = audit_boxes(vec![panel.clone()], cube(3., 7.), [[3.; 3], [7.; 3]]).unwrap();
        let edge = rows[0].production.unwrap();
        assert_eq!(edge.inside_count, 8);
        assert_eq!(edge.relation, Some(MemberRelation::Intersecting));
        assert!((edge.overlap_fraction.unwrap() - 0.875).abs() < 1e-9);
        assert_eq!(rows[0].class, AuditClass::Agree);
        let rows = audit_boxes(vec![panel], cube(4.5, 5.5), [[4.5; 3], [5.5; 3]]).unwrap();
        assert!(rows[0].production.is_none());
        assert_eq!(rows[0].relation, Relation::Disjoint);
        assert_eq!(rows[0].overlap_fraction, Some(0.));
        assert_eq!(rows[0].class, AuditClass::Agree);
    }

    #[test]
    fn short_bounds_reach_exact_contact_test_and_real_gaps_do_not_create_edges() {
        let bounds = [[1000.01, 400., 400.], [1100., 600., 600.]];
        for x in [1000., 999.99, 1000.01] {
            let mesh = box_mesh_for_test(Vec3::new(x, 400., 400.), Vec3::new(1100., 600., 600.));
            let rows = audit_boxes(vec![cube(0., 1000.)], mesh, bounds).unwrap();
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            assert_eq!(row.class, AuditClass::Agree, "{row:?}");
            if x > 1000. {
                assert!(row.production.is_none());
                assert_eq!(row.relation, Relation::Disjoint);
                continue;
            }
            let edge = row.production.expect("实际接触或穿入");
            assert_eq!(edge.relation, Some(MemberRelation::Intersecting));
            assert_eq!(edge.inside_count, 0);
            assert_eq!(edge.center_dist, (1000.01_f32 + 1100.) * 0.5 - 500.);
            let fraction = edge.overlap_fraction.unwrap();
            assert!((fraction - ((1000. - x) / (1100. - x)) as f64).abs() < 1e-8);
        }
    }

    #[test]
    fn invalid_bounds_fail_instead_of_returning_empty_edges() {
        for bounds in [
            [[5., 0., 0.], [4., 1., 1.]],
            [[0.; 3], [f32::INFINITY; 3]],
            [[f32::NAN; 3], [0.; 3]],
            [[f32::MAX; 3], [f32::MAX; 3]],
        ] {
            let error = audit_boxes(vec![cube(0., 10.)], cube(3., 7.), bounds).unwrap_err();
            assert!(error.to_string().contains("invalid room input bounds"), "{error}");
        }
    }

    /// 库里的世界盒偏到房外、真实网格却在房里：复核不能只信存的盒子，要按网格重算候选，判出漏判。
    #[test]
    fn an_element_whose_stored_box_misses_the_room_is_still_judged_by_its_real_mesh() {
        let panel: RefnoEnum = "7000_1".into();
        let map = RoomPanelMap {
            rooms: vec![RoomPanels { room: "7000_2".into(), room_num: "R1".into(), panels: vec![panel] }],
            all_panels: HashSet::from([panel]),
        };
        let calc = MemoryRoomCalculator::from_memory_panels(
            map,
            [(panel, box_mesh_for_test(Vec3::ZERO, Vec3::splat(1000.0)), Mat4::IDENTITY)],
        )
        .unwrap();
        let inside = box_mesh_for_test(Vec3::splat(400.0), Vec3::splat(600.0));
        let input = BakedRoomInput {
            element: "8000_11".into(),
            label: "stale-box".into(),
            world_bounds: [[5000.0, 5000.0, 5000.0], [5100.0, 5100.0, 5100.0]],
            mesh_id: "stale-box".into(),
            mesh_to_world: DMat4::IDENTITY,
        };
        let rows = calc.audit_record(&input, || Ok(inside.clone())).unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert!(rows[0].production.is_none(), "{rows:?}");
        assert_eq!(rows[0].class, AuditClass::FalseNegative, "{rows:?}");
    }
}

impl ElementRoomEdge {
    /// 进根回执的 wire 形（[`crate::model::memory_store::CarriedRoomEdge`]）。
    pub(crate) fn to_carried(&self) -> crate::model::memory_store::CarriedRoomEdge {
        crate::model::memory_store::CarriedRoomEdge {
            panel: self.panel.to_string(),
            room_num: self.room_num.clone(),
            member: self.member.refno.to_string(),
            inside_count: self.member.inside_count,
            center_dist: self.member.center_dist,
            relation: self.member.relation.map(|relation| relation.as_str().to_string()),
            overlap_fraction: self.member.overlap_fraction,
        }
    }

    /// 从根回执的 wire 形读回。
    pub(crate) fn from_carried(
        carried: &crate::model::memory_store::CarriedRoomEdge,
    ) -> Self {
        Self {
            panel: RefnoEnum::from(carried.panel.as_str()),
            room_num: carried.room_num.clone(),
            member: RoomMember {
                refno: RefnoEnum::from(carried.member.as_str()),
                inside_count: carried.inside_count,
                center_dist: carried.center_dist,
                relation: carried.relation.as_deref().and_then(MemberRelation::from_wire),
                overlap_fraction: carried.overlap_fraction,
            },
        }
    }
}

/// 一根在 bake 时算出的边收成随回执走的那一份（B/T3）：`elements` = 这一根**全部**几何的构件（有边没边都算，
pub(crate) fn carry_root_edges(
    generation: &str,
    elements: impl IntoIterator<Item = RefnoEnum>,
    edges: impl IntoIterator<Item = ElementRoomEdge>,
) -> crate::model::memory_store::CarriedRoomEdges {
    let elements: BTreeSet<String> = elements.into_iter().map(|e| e.to_string()).collect();
    crate::model::memory_store::CarriedRoomEdges {
        generation: generation.to_string(),
        elements: elements.into_iter().collect(),
        edges: merge_root_edges(edges)
            .iter()
            .map(ElementRoomEdge::to_carried)
            .collect(),
    }
}

/// 一根的归属边收拢：同一 `(构件, 面板)` 的多条（同构件多个实例、同面板多片网格）按
pub(crate) fn merge_root_edges(
    edges: impl IntoIterator<Item = ElementRoomEdge>,
) -> Vec<ElementRoomEdge> {
    let mut merged = std::collections::BTreeMap::<(RefnoEnum, RefnoEnum), ElementRoomEdge>::new();
    for edge in edges {
        merged
            .entry((edge.member.refno, edge.panel))
            .and_modify(|kept| kept.member = kept.member.stronger(edge.member))
            .or_insert(edge);
    }
    merged.into_values().collect()
}

/// 盘上回读一件几何的判定几何：读 `{mesh_id}.mesh`，再经 [`ElementShape::from_mesh`]。
fn memory_model_shape<G: RoomInput>(record: &G, mesh_dir: &Path) -> anyhow::Result<ElementShape> {
    let path = mesh_dir.join(format!("{}.mesh", record.mesh_id()));
    let mesh = PlantMesh::des_mesh_file(&path)?;
    ElementShape::from_mesh(mesh, record.mesh_to_world())
        .with_context(|| format!("component mesh {}", path.display()))
}

/// 盘上回读一件几何的判定点：读 `{mesh_id}.mesh`，再经 [`world_points_of`]。
#[cfg(test)]
fn memory_model_world_points<G: RoomInput>(
    record: &G,
    mesh_dir: &Path,
) -> anyhow::Result<Vec<Point<Real>>> {
    let path = mesh_dir.join(format!("{}.mesh", record.mesh_id()));
    let mesh = crate::model::mesh_store::read_mesh_file(&path)?;
    world_points_of(&mesh, record.mesh_to_world())
        .with_context(|| format!("component mesh {}", path.display()))
}

/// 网格 → 这件几何的世界判定点。**全仓只有这一处定义**：盘上回读（[`memory_model_world_points`]）与
/// bake 时手上那份就要写盘的网格（`model::service::bake_element`）都走它——增量算出的边要与从零
/// 判定已改走 [`ElementShape`]；留着它只为测试对拍「盘上回读与手上网格取到同一组点」。
#[cfg(test)]
pub(crate) fn world_points_of(
    mesh: &PlantMesh,
    mesh_to_world: DMat4,
) -> anyhow::Result<Vec<Point<Real>>> {
    anyhow::ensure!(
        mesh.indices.len() >= 3
            && mesh.indices.len() % 3 == 0
            && mesh
                .indices
                .iter()
                .all(|&i| (i as usize) < mesh.vertices.len()),
        "invalid component mesh"
    );
    let transform = mesh_to_world.as_mat4();
    let vertices: Vec<Point<Real>> = mesh
        .vertices
        .iter()
        .map(|p| transform.transform_point3(*p).into())
        .collect();
    let mut seen = HashSet::new();
    let mut points = Vec::new();
    for &index in &mesh.indices {
        let point = vertices[index as usize];
        if seen.insert(parry3d::utils::HashablePartialEq::new(point)) {
            points.push(point);
        }
    }
    Ok(points)
}

/// 逐根路径上保护集绑定的变量名（ADR-073 D9）：一根一句 `LET`，构件的 `DELETE` 引用它。
const ROOM_PROTECTED_PANELS_VAR: &str = "$room_protected_panels";

/// 保护集的记录 id 列表：排序、`pe:` 键，逐字确定。
fn render_protected_panel_keys(protected_panels: &[RefnoEnum]) -> String {
    protected_panels
        .iter()
        .map(RefnoEnum::to_pe_key)
        .sorted()
        .join(", ")
}

/// `LET $room_protected_panels = [pe:…, …]`（不带 `;`）：逐根事务里保护集只发一份。
fn render_protected_panels_binding(protected_panels: &[RefnoEnum]) -> String {
    format!(
        "LET {ROOM_PROTECTED_PANELS_VAR} = [{}]",
        render_protected_panel_keys(protected_panels)
    )
}

/// 渲染构件级联 `room_relate` 删写语句。`guard` 为保护集表达式原文（`None` = 不带排除子句）。
fn render_element_relate_statements_guarded(
    element: RefnoEnum,
    edges: &[ElementRoomEdge],
    guard: Option<&str>,
) -> Vec<String> {
    let mut statements = vec![render_room_relate_delete(&[element], guard)];
    statements.extend(render_room_relate_insert(element, edges));
    statements
}

/// 一句删掉多个构件的 `room_relate` 入边：`DELETE a<-room_relate, b<-room_relate [WHERE in NOT IN …]`。
/// 多目标走的仍是边目标遍历（与 [`render_element_room_history`] 同一写法），不退化成边表全扫；
/// 一根一句而不是一个构件一句——离线重放 7997 冷跑 49723 句单行 DELETE 占提交约 1.8 s，按语句数计费。
fn render_room_relate_delete(elements: &[RefnoEnum], guard: Option<&str>) -> String {
    let targets = elements
        .iter()
        .map(|element| format!("{}<-room_relate", element.to_pe_key()))
        .collect::<Vec<_>>()
        .join(", ");
    let mut delete = format!("DELETE {targets}");
    if let Some(guard) = guard {
        delete.push_str(&format!(" WHERE in NOT IN {guard}"));
    }
    delete
}

/// 一个构件本代算出的成员边写回；没有边时为 `None`。
fn render_room_relate_insert(element: RefnoEnum, edges: &[ElementRoomEdge]) -> Option<String> {
    let mut edges: Vec<&ElementRoomEdge> = edges.iter().collect();
    edges.sort_by_key(|edge| edge.panel.to_string());
    let rows = edges
        .iter()
        .map(|edge| {
            render_room_edge_row(edge.panel, element, &edge.room_num, &edge.member)
        })
        .collect::<Vec<_>>();
    (!rows.is_empty()).then(|| format!("INSERT RELATION INTO room_relate [{}]", rows.join(",")))
}

/// 写入层的幂等性守护（ADR-010 §8）。
#[cfg(test)]
mod tests {
    use super::*;

    /// 生产段（`#[cfg(test)]` 之前）的源码，行尾已归一成 `\n`。
    /// `room_startup.rs::production_source`）。
    fn production_source() -> &'static str {
        static SOURCE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
            let normalized = include_str!("model.rs").replace("\r\n", "\n");
            normalized
                .split_once("#[cfg(test)]\nmod tests {")
                .expect("tests follow production code")
                .0
                .to_string()
        });
        &SOURCE
    }

    #[test]
    fn the_room_name_rule_is_stated_and_judged_from_one_constant() {
        use crate::room::topology::RoomHierarchy;

        let source = production_source();
        let judge = source
            .split_once("pub fn match_room_name_hd(")
            .expect("hd 判定")
            .1
            .split_once("\n}\n")
            .expect("函数总有结尾").0;
        assert!(
            judge.contains("Regex::new(ROOM_NAME_RULE_HD)"),
            "hd 判定由常量构造: {judge}"
        );
        assert_eq!(
            source.matches("Regex::new(").count(),
            1,
            "生产段只有这一处构造正则——第二处就是第二份命名规则"
        );
        assert_eq!(
            source.matches(r#"r"^[A-Z]\d{3}$""#).count(),
            1,
            "正则原文只写在常量那一处"
        );

        let hd = room_rule(RoomHierarchy::Hd, &["-RM".to_string()]);
        assert_eq!(hd.room_noun, "FRMW");
        assert_eq!(hd.panel_depth, 2);
        assert_eq!(hd.key_words, vec!["-RM".to_string()]);
        assert_eq!(hd.name_rule.as_deref(), Some(ROOM_NAME_RULE_HD));
        assert_eq!(hd.name_rule_text, ROOM_NAME_RULE_HD_TEXT);
        let stated = Regex::new(hd.name_rule.as_deref().expect("hd 校验房间号")).expect("合法正则");
        for room_num in [
            "R972", "A001", "Z999", "r972", "R97", "R9720", "RM12", "", "R97A", " R972", "R972 ",
        ] {
            assert_eq!(
                match_room_name_hd(room_num),
                stated.is_match(room_num),
                "{room_num:?}：判定与说出去的规则不一致"
            );
        }
        assert!(match_room_name_hd("R972") && !match_room_name_hd("RM12"));

        let hh = room_rule(RoomHierarchy::Hh, &[]);
        assert_eq!(hh.room_noun, "SBFR");
        assert_eq!(hh.panel_depth, 1);
        assert!(hh.key_words.is_empty());
        assert_eq!(hh.name_rule, None, "hh 不校验房间号，就不能说出一条规则");
        assert_eq!(hh.name_rule_text, ROOM_NAME_RULE_HH_TEXT);
        for room_num in ["R972", "anything", ""] {
            assert!(match_room_name_hh(room_num));
        }
    }

    /// 当前构建实际用的判定与实际说出去的规则是一对：层级口径与命名判定各由同一组 project 特性选出，
    #[cfg(any(feature = "project_hd", feature = "project_hh"))]
    #[test]
    fn the_configured_name_judge_matches_the_configured_rule() {
        use crate::room::topology::RoomHierarchy;

        let hierarchy = RoomHierarchy::configured().expect("开了 project 特性就有层级口径");
        let judge = configured_match_room_fn();
        let rule = room_rule(hierarchy, &[]);
        let stated = rule
            .name_rule
            .as_deref()
            .map(|rule| Regex::new(rule).expect("合法正则"));
        for room_num in ["R972", "A001", "r972", "R97", "R9720", "RM12", ""] {
            let expected = stated
                .as_ref()
                .map_or(true, |stated| stated.is_match(room_num));
            assert_eq!(judge(room_num), expected, "{room_num:?}");
        }
    }

    /// 无 project 特性构建（CI 单测组合 `ws,gen_model,manifold`，两个 project 特性
    /// 查询（宪法禁止填近似值）。谁把无-project 分支改回「静默走原实现」，这条立刻
    /// 红：编译期该分支消失后未 gate 的 `sql` / `configured_match_room_fn` 重新报错，
    /// 或运行期断言失败。开了任一 project 特性时整条测试不编译。
    #[cfg(not(any(feature = "project_hd", feature = "project_hh")))]
    #[tokio::test]
    async fn room_subsystem_loaders_loudly_refuse_without_a_project_feature() {
        let db_option = DbOption::default();
        let error = load_room_panel_map(&db_option)
            .await
            .expect_err("无 project 特性时房间 loader 必须返回 Err");
        let message = error.to_string();
        assert!(
            message.contains("project_hd") && message.contains("特性"),
            "拒绝信息必须点明需要 project 特性，实际: {message}"
        );
    }

    /// 这是 ADR-010 落地进度里那条修复的性质：`build_room_panels_relate_common` 早先
    /// 成员、也不在排除集里——反过来被当成**别的房间的构件**收编。拆成 `rooms` 与
    /// `test_build_room_panels_relate_common` 从夹具到期望值全部对不上现行实现，
    /// 2026-08-25 已退役（理由见该函数原址的注释）。
    #[test]
    fn room_grouping_splits_compliant_rooms_from_the_panel_exclusion_set() {
        let compliant = RefnoEnum::from("4000000001_1");
        let noncompliant = RefnoEnum::from("4000000001_2");
        let compliant_panels = vec![
            RefnoEnum::from("4000000001_11"),
            RefnoEnum::from("4000000001_12"),
        ];
        let noncompliant_panel = RefnoEnum::from("4000000001_21");

        let map = room_panel_map_from_groups(
            vec![
                (compliant, "R301".to_string(), compliant_panels.clone()),
                (noncompliant, "VOLU".to_string(), vec![noncompliant_panel]),
            ],
            match_room_name_hd,
        );
        assert_eq!(
            map.rooms.len(),
            1,
            "只有命名合规的房间参与归属计算: {:?}",
            map.rooms
        );
        assert_eq!(map.rooms[0].room, compliant);
        assert_eq!(map.rooms[0].room_num, "R301");
        assert_eq!(map.rooms[0].panels, compliant_panels);

        assert!(map.all_panels.contains(&noncompliant_panel), "不合规房间的面板也必须进排除集: {:?}", map.all_panels);
        for panel in &compliant_panels {
            assert!(map.all_panels.contains(panel));
        }
        assert_eq!(map.all_panels.len(), 3);

        assert_eq!(map.room_num_of(compliant_panels[0]), Some("R301"));
        assert_eq!(map.room_num_of(noncompliant_panel), None);
    }

    fn panel() -> RefnoEnum {
        RefnoEnum::from("4000000001_10")
    }

    fn member(seq: u64, inside_count: u8, center_dist: f32) -> RoomMember {
        RoomMember {
            refno: RefnoEnum::from(format!("4000000001_{seq}").as_str()),
            inside_count,
            center_dist,
            relation: None,
            overlap_fraction: None,
        }
    }

    fn members(entries: impl IntoIterator<Item = RoomMember>) -> HashMap<RefnoEnum, RoomMember> {
        entries.into_iter().map(|m| (m.refno, m)).collect()
    }

    fn position_of(sql: &str, needle: &str) -> usize {
        sql.find(needle)
            .unwrap_or_else(|| panic!("渲染结果里找不到 {needle}:\n{sql}"))
    }

    /// 归属快照必须按边目标走图，不能退回 `WHERE out IN [..]` 的谓词写法。
    #[test]
    fn the_element_room_snapshot_walks_the_graph_instead_of_scanning_the_edge_table() {
        let sql = render_element_room_history(&[
            RefnoEnum::from("4000000001_20"),
            RefnoEnum::from("4000000001_24"),
        ]);
        assert_eq!(
            sql,
            "SELECT in AS panel, out AS element, room_num \
             FROM pe:4000000001_20<-room_relate, pe:4000000001_24<-room_relate;",
            "{sql}"
        );
        assert!(!sql.contains("WHERE out IN"), "{sql}");
    }

    #[test]
    fn every_room_edge_delete_walks_the_graph_instead_of_scanning_the_edge_table() {
        use aios_increment::statement_check::validate_statement;

        let element = RefnoEnum::from("4000000001_20");
        let unregistered_sql = render_unregistered_panel_statements(panel()).join(";\n");
        assert!(
            unregistered_sql.contains("DELETE pe:4000000001_10->room_relate"),
            "{unregistered_sql}"
        );
        assert!(
            unregistered_sql.contains("DELETE pe:4000000001_10<-room_panel_relate"),
            "{unregistered_sql}"
        );
        let guarded = render_element_relate_statements_guarded(element, &[], Some("$room_protected_panels")).join(";\n");
        assert!(
            guarded.contains("DELETE pe:4000000001_20<-room_relate WHERE in NOT IN $room_protected_panels"),
            "{guarded}"
        );
        validate_statement(&format!("LET $room_protected_panels = [pe:4000000001_10];\n{guarded};"))
            .unwrap_or_else(|error| panic!("边目标带 WHERE 必须可进 journal：{error:#}\n{guarded}"));

        let source = include_str!("model.rs");
        for forbidden in [
            ["DELETE room_relate", " WHERE in"].concat(),
            ["DELETE room_relate", " WHERE out"].concat(),
            ["DELETE room_panel_relate", " WHERE in"].concat(),
            ["DELETE room_panel_relate", " WHERE out"].concat(),
            ["FROM room_relate", " WHERE in ="].concat(),
        ] {
            assert!(!source.contains(&forbidden), "边表全扫回流了: {forbidden}");
        }
    }

    #[test]
    fn edge_ids_and_order_are_deterministic() {
        let edge = ElementRoomEdge {
            panel: panel(),
            room_num: "K'100".into(),
            member: member(20, 8, 12.5),
        };
        let sql = render_element_relate_statements_guarded(
            RefnoEnum::from("4000000001_20"),
            &[edge],
            None,
        )
        .join(";\n");
        assert!(
            sql.contains(
                "{ id: room_relate:4000000001_10_4000000001_20, \
                 in: pe:4000000001_10, out: pe:4000000001_20, room_num: 'K\\'100', inside_count: 8, center_dist: 12.5, \
                 relation: NONE, overlap_fraction: NONE }"
            ),
            "{sql}"
        );
    }

    #[test]
    fn only_registered_panels_resolve_to_a_room_number() {
        let unregistered = RefnoEnum::from("4000000001_11");
        let map = RoomPanelMap {
            rooms: vec![RoomPanels {
                room: RefnoEnum::from("4000000001_1"),
                room_num: "K100".into(),
                panels: vec![panel()],
            }],
            all_panels: HashSet::from([panel(), unregistered]),
        };

        assert_eq!(map.room_num_of(panel()), Some("K100"));
        assert_eq!(map.room_num_of(unregistered), None);
        assert!(map.all_panels.contains(&unregistered));
    }

    #[test]
    fn panel_candidates_are_selected_by_closed_interval_overlap() {
        let box_of = |min: f32, max: f32| {
            Aabb::new(Point::new(min, 0.0, 0.0), Point::new(max, 100.0, 100.0))
        };
        let panels = [
            box_of(0.0, 100.0),
            box_of(200.0, 300.0),
            box_of(90.0, 210.0),
        ];
        assert_eq!(
            intersecting_panel_slots(&panels, &box_of(10.0, 20.0)),
            vec![0]
        );
        assert_eq!(
            intersecting_panel_slots(&panels, &box_of(95.0, 105.0)),
            vec![0, 2]
        );
        assert_eq!(
            intersecting_panel_slots(&panels, &box_of(100.0, 150.0)),
            vec![0, 2]
        );
        assert_eq!(intersecting_panel_slots(&panels, &box_of(101.0, 150.0)), vec![0, 2]);
        assert_eq!(intersecting_panel_slots(&panels, &box_of(101.01, 150.0)), vec![2]);
        assert!(intersecting_panel_slots(&panels, &box_of(400.0, 500.0)).is_empty());
        assert!(intersecting_panel_slots(&[], &box_of(0.0, 1.0)).is_empty());
    }

    #[test]
    fn distant_instances_union_candidates_without_filling_the_gap() {
        let box_of =
            |min: f32, max: f32| Aabb::new(Point::new(min, 0.0, 0.0), Point::new(max, 10.0, 10.0));
        let panels = [box_of(0.0, 10.0), box_of(45.0, 55.0), box_of(90.0, 100.0)];
        let instances = [box_of(2.0, 4.0), box_of(96.0, 98.0)];
        let per_instance: HashSet<usize> = instances
            .iter()
            .flat_map(|aabb| intersecting_panel_slots(&panels, aabb))
            .collect();
        assert_eq!(per_instance, HashSet::from([0, 2]));

        let total = Aabb::new(instances[0].mins, instances[1].maxs);
        assert_eq!(
            intersecting_panel_slots(&panels, &total),
            vec![0, 1, 2],
            "该反例钉住不能改成总 AABB"
        );
    }

    #[test]
    fn repeated_instance_membership_keeps_the_stronger_panel_edge() {
        let weak = member(20, 4, 5.0);
        let stronger_by_count = member(20, 8, 100.0);
        let selected = weak.stronger(stronger_by_count);
        assert_eq!(selected.inside_count, 8);
        assert_eq!(selected.center_dist, 100.0);

        let closer = member(20, 8, 2.0);
        let selected = selected.stronger(closer);
        assert_eq!(selected.inside_count, 8);
        assert_eq!(selected.center_dist, 2.0);
    }

    #[test]
    fn a_missing_history_entry_reads_as_no_rooms_and_no_panels() {
        let history = ElementRoomHistory::default();
        let element = RefnoEnum::from("4000000001_20");

        assert!(history.room_nums_of(element).is_empty());
        assert!(history.panels_of(element).is_empty());
    }

    /// 真实 mem 库（不建 `pe` 行）：一根一句的多目标 DELETE 删掉每个目标的入边，让开保护集，不碰别的构件。
    #[tokio::test(flavor = "multi_thread")]
    async fn one_multi_target_delete_clears_every_element_but_the_protected_and_the_rest() {
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("test").await.expect("ns/db");
        db.query(
            "INSERT RELATION INTO room_relate [\
             { id: room_relate:a1, in: pe:4000000001_10, out: pe:4000000001_20, room_num: 'K100' },\
             { id: room_relate:a2, in: pe:4000000001_12, out: pe:4000000001_20, room_num: 'K300' },\
             { id: room_relate:b1, in: pe:4000000001_10, out: pe:4000000001_21, room_num: 'K100' },\
             { id: room_relate:b_protected, in: pe:4000000001_11, out: pe:4000000001_21, room_num: 'K200' },\
             { id: room_relate:other, in: pe:4000000001_10, out: pe:4000000001_22, room_num: 'K100' }];",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seed");

        let delete = render_room_relate_delete(
            &[RefnoEnum::from("4000000001_20"), RefnoEnum::from("4000000001_21")],
            Some(ROOM_PROTECTED_PANELS_VAR),
        );
        db.query(format!("LET {ROOM_PROTECTED_PANELS_VAR} = [pe:4000000001_11];\n{delete};"))
            .await
            .expect("delete transport")
            .check()
            .expect("delete");

        let mut response = db
            .query("SELECT VALUE record::id(id) FROM room_relate")
            .await
            .expect("inspect transport")
            .check()
            .expect("inspect");
        let mut ids: Vec<String> = response.take(0).expect("edge ids");
        ids.sort();
        assert_eq!(ids, vec!["b_protected".to_string(), "other".to_string()], "{delete}");
    }

    /// 真实 mem 库：边目标的 DELETE 必须真的删掉 `INSERT RELATION` 写进去的边。
    #[tokio::test(flavor = "multi_thread")]
    async fn graph_target_deletes_actually_remove_insert_relation_edges() {
        use surrealdb::engine::any::connect;

        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("test").await.expect("ns/db");

        let seed = "INSERT RELATION INTO room_relate [\
             { id: room_relate:kept, in: pe:4000000001_11, out: pe:4000000001_21, room_num: 'K200' },\
             { id: room_relate:panel_member, in: pe:4000000001_10, out: pe:4000000001_20, room_num: 'K100' },\
             { id: room_relate:sibling_member, in: pe:4000000001_10, out: pe:4000000001_21, room_num: 'K100' }];\
             INSERT RELATION INTO room_panel_relate [\
             { id: room_panel_relate:topology, in: pe:4000000001_1, out: pe:4000000001_10, room_num: 'K100' },\
             { id: room_panel_relate:other_room, in: pe:4000000001_2, out: pe:4000000001_11, room_num: 'K200' }];";
        db.query(seed)
            .await
            .expect("fixture transport")
            .check()
            .expect("fixture statements");

        async fn ids(
            db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
            table: &str,
        ) -> Vec<String> {
            let mut response = db
                .query(format!("SELECT VALUE record::id(id) FROM {table}"))
                .await
                .expect("inspect transport")
                .check()
                .expect("inspect statement");
            let mut ids: Vec<String> = response.take(0).expect("edge ids");
            ids.sort();
            ids
        }

        let elem_del = render_element_relate_statements_guarded(
            RefnoEnum::from("4000000001_20"),
            &[],
            None,
        )
        .join(";\n");
        db.query(elem_del)
            .await
            .expect("element delete transport")
            .check()
            .expect("element delete");
        assert_eq!(
            ids(&db, "room_relate").await,
            vec!["kept".to_string(), "sibling_member".to_string()],
            "元素入边没被删掉，或者连累了同面板的其它成员边"
        );

        let unreg = render_unregistered_panel_statements(panel()).join(";\n");
        db.query(unreg)
            .await
            .expect("panel unreg transport")
            .check()
            .expect("panel unreg");
        assert_eq!(ids(&db, "room_relate").await, vec!["kept".to_string()]);
        assert_eq!(
            ids(&db, "room_panel_relate").await,
            vec!["other_room".to_string()]
        );
    }

    /// 常驻分支的三角网只许经 `MeshCache`，不许自己再按面板读一次 `.mesh`。
    #[test]
    fn the_resident_branch_takes_its_tri_meshes_from_the_shared_cache() {
        let source = production_source();
        let body = source
            .split_once("fn from_resident(model: &ResidentRoomModel, panel: RefnoEnum, mesh_dir: &Path) -> Self {")
            .expect("常驻分支的网格构造必须存在")
            .1
            .split_once("\n    }\n")
            .expect("函数体必须闭合").0;
        assert!(
            body.contains("model.panel_tri_meshes(panel, mesh_dir)"),
            "常驻分支的三角网必须经 MeshCache 取: {body}"
        );
        assert!(
            !body.contains("des_mesh_file") && !body.contains("get_tri_mesh_with_flag"),
            "常驻分支不许再按面板各读一次 .mesh: {body}"
        );
    }

    fn rm(seq: u32) -> RefnoEnum {
        RefnoEnum::from(RefU64::from_two_nums(24384, seq))
    }

    /// 全量重建那条路（`resident = None` → `PanelMeshes::from_rows`）对「有行却包围盒不可用」
    /// 调用方 `cal_room_refnos_from` 见 `failures` 非空即 `bail!`，这块面板整块不写。
    #[test]
    fn from_rows_treats_an_unusable_world_aabb_as_a_failure_not_a_skipped_row() {
        use aios_core::ModelHashInst;
        use glam::Vec3;

        let dir = tempfile::tempdir().expect("tempdir");
        box_mesh_for_test(Vec3::ZERO, Vec3::splat(1000.0))
            .ser_to_file(&dir.path().join("panel7.mesh"))
            .expect("write fixture mesh");
        let row = |span: f32| GeomInstQuery {
            refno: rm(7),
            old_refno: None,
            owner: rm(1),
            world_aabb: Aabb::new(Point::origin(), Point::new(span, 1000.0, 1000.0)),
            world_trans: Default::default(),
            insts: vec![ModelHashInst {
                geo_hash: "panel7".into(),
                ..Default::default()
            }],
            has_neg: false,
            generic: "PANE".into(),
            pts: None,
            date: None,
        };

        let good_only = PanelMeshes::from_rows(&[row(1000.0)], dir.path());
        assert!(good_only.failures.is_empty(), "{:?}", good_only.failures);
        assert_eq!(good_only.tri_meshes.len(), 1);

        let half_bad = PanelMeshes::from_rows(&[row(1000.0), row(f32::NAN)], dir.path());
        assert_eq!(half_bad.tri_meshes.len(), 1, "好的那一行照常三角化，坏的那一行不进网格集");
        assert_eq!(half_bad.failures.len(), 1, "{:?}", half_bad.failures);
        assert!(
            half_bad.failures[0].contains("世界包围盒不可用"),
            "失败要说清是盒坏了，不是网格读不出: {}",
            half_bad.failures[0]
        );

        let all_bad = PanelMeshes::from_rows(&[row(f32::INFINITY)], dir.path());
        assert!(all_bad.tri_meshes.is_empty());
        assert_eq!(all_bad.failures.len(), 1);
    }

    /// 这句话对**一块面板一行**（真库里的常态）与**整块都不可用**都成立，`mem://` 门里
    #[test]
    fn the_resident_missing_criteria_is_the_index_criteria_except_it_is_stricter_on_half_geometry()
    {
        use crate::room::resident::{
            MeshCache, ResidentForm, ResidentManifest, ResidentRoomModel,
        };
        use aios_core::ModelHashInst;
        let map = RoomPanelMap {
            rooms: vec![RoomPanels {
                room: rm(1),
                room_num: "R301".into(),
                panels: vec![rm(7), rm(8), rm(9)],
            }],
            all_panels: [rm(7), rm(8), rm(9)].into_iter().collect(),
        };
        let rows = || {
            [(rm(7), 0.0f32), (rm(7), f32::INFINITY), (rm(9), f32::INFINITY),]
            .into_iter()
            .map(|(panel, span)| GeomInstQuery {
                refno: panel,
                old_refno: None,
                owner: rm(1),
                world_aabb: Aabb::new(Point::origin(), Point::new(span, 1.0, 1.0)),
                world_trans: Default::default(),
                insts: vec![ModelHashInst {
                    geo_hash: "mesh-a".into(),
                    ..Default::default()
                }],
                has_neg: false,
                generic: "PANE".into(),
                pts: None,
                date: None,
            })
            .collect::<Vec<_>>()
        };
        let mut today = PanelIndex::default();
        fill_panel_index_from_rows(&mut today, &map, &[rm(7), rm(8), rm(9)], rows());
        assert_eq!(today.missing_panels(), [rm(7), rm(8), rm(9)]);
        assert_eq!(today.usable_panels(), 1, "今天：半份几何的 7 既进索引又进 missing");
        let model = ResidentRoomModel::assemble(
            ResidentManifest {
                form: ResidentForm::Published,
                key: "k".into(),
            },
            Vec::new(),
            map.clone(),
            rows(),
            Arc::<MeshCache>::default(),
        );
        assert_eq!(
            model.missing_panels, today.missing,
            "判不了的集合与顺序两边一致"
        );
        assert!(model.panel(rm(7)).is_none(), "常驻更严：半份几何的面板整块不参与这一轮");
        let mut resident_index = PanelIndex { resident: Some(Arc::new(model)),..Default::default() };
        let model = resident_index.resident.clone().unwrap();
        fill_panel_index_from_resident(&mut resident_index, &map, &[rm(7), rm(8), rm(9)], &model);
        assert_eq!(resident_index.missing_panels(), today.missing_panels());
        assert_eq!(resident_index.usable_panels(), 0, "这是唯一的口径差");
    }
}
