//! 空间查询的「房间」维度（plant3d-web ADR 0067；计划
//! `plant3d-web/docs/plans/2026-09-20-spatial-query-room-and-discipline-filter-plan.md` §4.1 / §4.2）：
//! - `GET /api/v1/spatial/rooms`（[`list_rooms`]）：在册房间清单 + 房间体制此刻的状态，给抽屉画可搜索下拉；
//! - `nearby` / `nearby/refnos` 的 `rooms=`（[`resolve_room_scope`]）：把一批候选折成「谁属于所选房间」的成员集，
//! 归属的取数与 `e3d.room.lookup`（`query_service::room`）同一条判据分两路：
//! - **读透形态**（`data_face().is_read_through()`）：库上不落 `room_relate` 边，用常驻房间模型 + 候选的内存投影记录现算
//! - **摄入 / 落盘形态**：直接读 `SUL_DB` 的 `room_relate` 边（`in ∈ 所选面板`）。
//! 归属不是当前代 / 没算过的候选**照常答**（Q13）：`room_status` 说清来源与缺口，不 409。
//! 本来就不在任何一间房里），只记进 `room_status.unresolved`，不出警告。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use aios_core::{RefU64, RefnoEnum};
use serde::Serialize;
use surrealdb::{Surreal, engine::any::Any};

use crate::room::model::MemoryRoomCalculator;
use crate::room::resident::{self, ResidentLifecycle, ResidentRoomModel};
use crate::spatial::query::{ElementAttributes, SpatialQueryError};

/// `/spatial/rooms` 与 `room_status` 里 `status` 的字面值。
pub const STATUS_READY: &str = "ready";
pub const STATUS_DEGRADED: &str = "degraded";
pub const STATUS_INITIALIZING: &str = "initializing";
pub const STATUS_DISABLED: &str = "disabled";
pub const STATUS_UNSUPPORTED: &str = "unsupported";
pub const STATUS_FAILED: &str = "failed";

/// `room_status.source`：归属从哪来。
pub const SOURCE_MEMORY: &str = "memory";
pub const SOURCE_DURABLE: &str = "durable";

/// 房间体制此刻的状态：`status` 字面值、一句原因、能拿到就给常驻模型。
pub struct RoomsAvailability {
    pub status: &'static str,
    pub reason: Option<String>,
    pub model: Option<Arc<ResidentRoomModel>>,
}

/// 从「本进程算不算得了房间」+ 常驻模型生命周期折出状态（`/health.features.room` 同一套输入；房间归属
pub fn rooms_availability() -> RoomsAvailability {
    if !crate::options::room_membership() {
        return RoomsAvailability {
            status: STATUS_DISABLED,
            reason: Some(format!(
                "{}：服务端算不出房间归属",
                crate::options::room_membership_off_reason()
            )),
            model: None,
        };
    }
    if crate::room::pending::unverified() {
        return RoomsAvailability {
            status: STATUS_INITIALIZING,
            reason: Some("房间参照待核对".into()),
            model: None,
        };
    }
    let (status, reason) = match resident::lifecycle() {
        ResidentLifecycle::Disabled { source } => {
            (STATUS_DISABLED, Some(format!("房间模型未启用：{source}")))
        }
        ResidentLifecycle::Loading { phase, .. } => (
            STATUS_INITIALIZING,
            Some(format!("房间模型正在装载（{phase}），稍后重试")),
        ),
        ResidentLifecycle::Unsupported { reason } => (STATUS_UNSUPPORTED, Some(reason)),
        ResidentLifecycle::Blocked { problems } => (
            STATUS_FAILED,
            Some(
                problems
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "房间模型被阻断".to_string()),
            ),
        ),
        ResidentLifecycle::Ready { .. } => (STATUS_READY, None),
        ResidentLifecycle::Degraded { problems, .. } => {
            (STATUS_DEGRADED, problems.first().cloned())
        }
    };
    if status != STATUS_READY && status != STATUS_DEGRADED {
        return RoomsAvailability {
            status,
            reason,
            model: None,
        };
    }
    match resident::current_for_calculation() {
        Ok(model) => RoomsAvailability {
            status,
            reason,
            model: Some(model),
        },
        Err(error) => RoomsAvailability {
            status: STATUS_FAILED,
            reason: Some(format!("房间模型取不到：{error:#}")),
            model: None,
        },
    }
}

/// `/spatial/rooms` 清单里的一间房。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomListItem {
    /// `a_b`。
    pub refno: String,
    pub room_num: String,
    /// 房间元素的 `NAME`；读不出为 `null`。
    pub name: Option<String>,
    /// 答不出为 `null`。
    pub dbnum: Option<u32>,
    pub panel_count: usize,
    /// 在册边界面板的 `a_b` 列表（供前端房间视图构建 RoomSolid 截断直管与绘制半透明房间体）。
    pub panel_refnos: Vec<String>,
    /// 同一代常驻模型中缺少可用几何的登记面板。只随 member_counts=1 返回。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_panel_refnos: Option<Vec<String>>,
    /// 归属构件数，只在请求带 `member_counts=1` 时出现（外层 `None` = 没要，键不出现）；要了但这次数不出来为
    /// `null`（内层 `None`），不是 0。口径见 [`crate::spatial::room_counts`]。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_count: Option<Option<u64>>,
    /// 按构件所在库分组。未请求统计、无统计结果或成员有无法路由的引用时省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_counts_by_dbnum: Option<BTreeMap<u32, u64>>,
}

/// `member_counts.status` 的字面值。
pub const MEMBER_COUNTS_READY: &str = "ready";
pub const MEMBER_COUNTS_UNKNOWN: &str = "unknown";
pub const MEMBER_COUNTS_FAILED: &str = "failed";

/// `member_counts=1` 时随清单给出的「这次构件数是怎么数的」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemberCounts {
    /// [`MEMBER_COUNTS_READY`]：每间房都有数；[`MEMBER_COUNTS_UNKNOWN`]：这种形态下数不出（读透，关系不落库）；
    /// [`MEMBER_COUNTS_FAILED`]：这次读库出错或超时。后两种下每间房的 `member_count` 都是 `null`。
    pub status: &'static str,
    /// 只在 `status` 不是 `ready` 时出现。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub elapsed_ms: u64,
    /// 没计入构件数的几类成员各有多少（逐房去重后的合计）；只在 `ready` 时出现。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excluded: Option<MemberCountsExcluded>,
    /// 期望集内还欠着整库重算的库（这些库的归属关系不是当前代，构件数可能不全）；评估不出来为 `null`，不是 `[]`。
    pub owed_dbnums: Option<Vec<u32>>,
}

/// 不计入构件数的四类（Spec 038 D1），一个成员在一间房里只落进一类。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct MemberCountsExcluded {
    /// 管道分支容器（`spatial::tree_view::TUBE_UNIT_NOUNS`）：在房间树上是一层分组，不是命中。
    pub tube_units: u64,
    /// 负实体（`spatial::query::is_negative_noun`）。
    pub negative: u64,
    /// 这间房自己的边界面板。
    pub own_panels: u64,
    /// 关系还在、成员记录已经读不出（没有 noun）的。
    pub missing: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomsResponse {
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 常驻房间模型这一代的代号（`ResidentRoomModel::input_version`）；模型不在为 `null`。
    pub definition_version: Option<String>,
    /// 只在请求带 `member_counts=1` 且有清单可数时出现；不带时响应与没有这个字段之前逐字节相同。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub member_counts: Option<MemberCounts>,
    pub rooms: Vec<RoomListItem>,
}

impl RoomsResponse {
    /// 从生成清单时持有的同一份模型取缺口，避免读取另一个代次或依赖可选的复核账。
    pub fn attach_panel_gaps(&mut self, missing: &[RefnoEnum]) {
        let missing: HashSet<_> = missing.iter().map(ToString::to_string).collect();
        for row in &mut self.rooms {
            row.missing_panel_refnos = Some(
                row.panel_refnos
                    .iter()
                    .filter(|id| missing.contains(*id))
                    .cloned()
                    .collect(),
            );
        }
    }
}

/// 在册房间按 `room_num`、refno 排的清单（纯函数部分，单测直接喂 `RoomPanels`）。
pub fn room_list_items(
    rooms: &[crate::room::model::RoomPanels],
    attrs: &dyn ElementAttributes,
) -> Vec<RoomListItem> {
    let mut items = rooms
        .iter()
        .map(|room| {
            let refno = room.room.refno();
            RoomListItem {
                refno: refno.to_string(),
                room_num: room.room_num.clone(),
                name: attrs.name_of(refno),
                dbnum: attrs.dbnum_of(refno),
                panel_count: room.panels.len(),
                panel_refnos: room
                    .panels
                    .iter()
                    .map(|panel| panel.refno().to_string())
                    .collect(),
                missing_panel_refnos: None,
                member_count: None,
                member_counts_by_dbnum: None,
            }
        })
        .collect::<Vec<_>>();
    items.sort_by(|a, b| {
        a.room_num
            .cmp(&b.room_num)
            .then_with(|| a.refno.cmp(&b.refno))
    });
    items
}

/// `GET /api/v1/spatial/rooms`。
pub fn list_rooms(attrs: &dyn ElementAttributes) -> RoomsResponse {
    list_rooms_with_model(attrs).0
}

/// 清单，连同它所依据的那一代常驻模型（没有清单可给时为 `None`）。
/// `member_counts=1` 要按**这份清单自己的**面板去数构件数：再取一次模型可能已经换代，数出来的就不是清单上这几间房的。
pub fn list_rooms_with_model(
    attrs: &dyn ElementAttributes,
) -> (RoomsResponse, Option<Arc<ResidentRoomModel>>) {
    let availability = rooms_availability();
    let Some(model) = availability.model else {
        return (
            RoomsResponse {
                status: availability.status,
                reason: availability.reason,
                definition_version: None,
                member_counts: None,
                rooms: Vec::new(),
            },
            None,
        );
    };
    let response = RoomsResponse {
        status: availability.status,
        reason: availability.reason,
        definition_version: Some(model.input_version()),
        member_counts: None,
        rooms: room_list_items(&model.map.rooms, attrs),
    };
    (response, Some(model))
}

/// 请求里点到的一间在册房间。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomRef {
    /// `a_b`。
    pub refno: String,
    pub room_num: String,
}

/// 一次查询里「所选房间的成员是谁」的答案，交给 `filter_candidates` 做集合过滤。
#[derive(Debug, Clone, PartialEq)]
pub struct RoomScope {
    pub rooms: Vec<RoomRef>,
    /// 属于任一所选房间的构件（任一归属，Q2）。
    pub members: HashSet<RefU64>,
    /// 成员 → 它属于 `rooms` 里的哪几间（下标，升序去重）。`nearby` 不看它；房间层级树（ADR 0068，
    /// `spatial_tree_view`）按它把构件挂到每一间所属的房间下。两条解算路径都顺手填：读透形态由
    /// `面板 → 构件` 边经「面板 → 房间」映射得到，落盘形态由 `room_relate` 的 `in`（面板）得到。
    pub member_rooms: HashMap<RefU64, Vec<usize>>,
    /// 候选里判不出归属的条数（读透形态没有投影记录 / 单条记录算不出来）；已从结果剔除。
    pub unresolved: usize,
    pub source: &'static str,
    pub definition_version: Option<String>,
    /// 落盘形态：候选所在库的房间边是否都对齐到当前代；读透形态 `None`。
    pub library_alignment_current: Option<bool>,
}

impl RoomScope {
    pub fn contains(&self, refno: RefU64) -> bool {
        self.members.contains(&refno)
    }

    /// 要并进响应 `warnings` 的话（没有就空）。
    /// `unresolved` 不出警告：构件没有房间归属是常态（房间模型只覆盖有面板的房间，
    /// 场地、支架、穿行管道本来就不在任何一间房里），条数仍如实写在 `room_status.unresolved`
    pub fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.library_alignment_current == Some(false) {
            out.push(
                "房间归属不是当前代：所在库的房间边还没对齐到当前房间模型，结果可能过期"
                    .to_string(),
            );
        }
        out
    }

    pub fn status_json(&self) -> RoomStatusJson {
        RoomStatusJson {
            rooms: self.rooms.clone(),
            source: self.source,
            matched: self.members.len(),
            unresolved: self.unresolved,
            definition_version: self.definition_version.clone(),
            library_alignment_current: self.library_alignment_current,
        }
    }
}

/// 响应里的 `room_status`（只在给了 `rooms=` 时出现）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RoomStatusJson {
    pub rooms: Vec<RoomRef>,
    pub source: &'static str,
    /// 所选房间在本次候选里命中的成员数（过滤前口径）。
    pub matched: usize,
    pub unresolved: usize,
    pub definition_version: Option<String>,
    pub library_alignment_current: Option<bool>,
}

/// 面板 → 它围着 `rooms` 里的哪几间（下标）。一块面板通常只属于一间房，共用墙可能两边都算。
pub(crate) type PanelRooms = HashMap<RefnoEnum, Vec<usize>>;

/// 成员集 + 成员 → 房间下标 + 判不出归属的条数：两条解算路径的共同产物。
pub(crate) struct Members {
    pub set: HashSet<RefU64>,
    pub rooms_of: HashMap<RefU64, Vec<usize>>,
    pub unresolved: usize,
}

fn push_room_index(rooms_of: &mut HashMap<RefU64, Vec<usize>>, member: RefU64, room_index: usize) {
    let slots = rooms_of.entry(member).or_default();
    if let Err(position) = slots.binary_search(&room_index) {
        slots.insert(position, room_index);
    }
}

/// 自动归房和显式选房都按 Refno 排序，保持面板下标稳定。整表只遍历一次。
fn select_rooms(
    model: &ResidentRoomModel,
    requested: Option<&BTreeSet<RefU64>>,
) -> Result<(Vec<RoomRef>, PanelRooms), SpatialQueryError> {
    let mut selected = BTreeMap::new();
    for room in &model.map.rooms {
        let refno = room.room.refno();
        if requested.is_none_or(|ids| ids.contains(&refno)) {
            selected.entry(refno).or_insert(room);
        }
    }
    if let Some(ids) = requested
        && let Some(missing) = ids.iter().find(|id| !selected.contains_key(*id))
    {
        return Err(SpatialQueryError::BadRequest(format!(
            "rooms 里的 {} 不是在册房间（名字不含房间关键词或房间号不合规），可先 GET /api/v1/spatial/rooms 看清单",
            RefnoEnum::from(*missing).to_pdms_str()
        )));
    }
    let mut rooms = Vec::with_capacity(selected.len());
    let mut panels: PanelRooms = HashMap::new();
    for (refno, room) in selected {
        let room_index = rooms.len();
        rooms.push(RoomRef {
            refno: refno.to_string(),
            room_num: room.room_num.clone(),
        });
        for panel in &room.panels {
            let slots = panels.entry(*panel).or_default();
            if !slots.contains(&room_index) {
                slots.push(room_index);
            }
        }
    }
    Ok((rooms, panels))
}

fn dedup(candidates: &[RefU64]) -> Vec<RefU64> {
    let mut seen = HashSet::new();
    candidates
        .iter()
        .copied()
        .filter(|refno| seen.insert(*refno))
        .collect()
}

/// 读透形态：候选的投影记录 → 常驻模型算归属（记录从全局 `ModelMemoryStore` 取，算法在 [`members_from_records`]）。
fn resolve_members_in_memory(
    model: Arc<ResidentRoomModel>,
    panels: &PanelRooms,
    candidates: &[RefU64],
) -> anyhow::Result<Members> {
    let packed = candidates
        .iter()
        .map(|refno| refno.0 as i64)
        .collect::<BTreeSet<i64>>();
    let records = crate::model::memory_store::ModelMemoryStore::global()
        .room_records_for_members(&packed);
    members_from_records(
        model,
        crate::options::meshes_dir(),
        panels,
        candidates,
        &records,
    )
}

/// 纯算法部分：`records` 是候选的投影记录（可以不全——没有记录的候选计入 `unresolved`），`panels` 是所选房间的面板
pub(crate) fn members_from_records(
    model: Arc<ResidentRoomModel>,
    mesh_dir: std::path::PathBuf,
    panels: &PanelRooms,
    candidates: &[RefU64],
    records: &[crate::model::memory_store::ProjectedGeometry],
) -> anyhow::Result<Members> {
    let present = records
        .iter()
        .map(|record| record.source_refno)
        .map(|source| crate::model_domain::generation_root::refno_from_e3d(source).refno())
        .collect::<HashSet<_>>();
    let mut unresolved = candidates
        .iter()
        .filter(|refno| !present.contains(refno))
        .count();
    if records.is_empty() {
        return Ok(Members {
            set: HashSet::new(),
            rooms_of: HashMap::new(),
            unresolved,
        });
    }
    let calculator = MemoryRoomCalculator::new(model, mesh_dir)?;
    let edges = match calculator.calculate_for_root(records) {
        Ok(edges) => edges,
        Err(_) => {
            let mut edges = Vec::new();
            let mut failed = HashSet::new();
            for record in records {
                match calculator.calculate_for_root(std::slice::from_ref(record)) {
                    Ok(mut some) => edges.append(&mut some),
                    Err(_) => {
                        failed.insert(
                            crate::model_domain::generation_root::refno_from_e3d(
                                record.source_refno,
                            )
                            .refno(),
                        );
                    }
                }
            }
            unresolved += failed.len();
            edges
        }
    };
    let mut set = HashSet::new();
    let mut rooms_of = HashMap::new();
    for edge in edges {
        let Some(room_indices) = panels.get(&edge.panel) else {
            continue;
        };
        let member = edge.member.refno.refno();
        set.insert(member);
        for room_index in room_indices {
            push_room_index(&mut rooms_of, member, *room_index);
        }
    }
    Ok(Members {
        set,
        rooms_of,
        unresolved,
    })
}

pub(crate) fn parse_record_id(id: &str) -> Option<RefU64> {
    id.trim_matches(|c| c == '⟨' || c == '⟩' || c == '`')
        .parse::<RefU64>()
        .ok()
}

/// 全清单统计先读取在册面板的归属边，避免针对每条边读两次构件记录。
pub(crate) fn panel_count_edges_sql(panel_keys: &[String]) -> String {
    let panels = panel_keys.iter().map(|key| {
        format!("(SELECT record::id(in) AS panel, record::id(out) AS member FROM {key}->room_relate)")
    }).collect::<Vec<_>>().join(",");
    format!("SELECT * FROM array::flatten([{panels}]);")
}

/// 必须保留 deleted 标记，区分软删除和没有 noun 的旧记录。
pub(crate) fn count_member_metadata_sql(ids: &[RefU64]) -> String {
    let ids = ids.iter().map(|id| RefnoEnum::from(*id).to_pe_key()).collect::<Vec<_>>().join(",");
    format!("SELECT record::id(id) AS member, noun, deleted FROM [{ids}];")
}

/// 「这批面板名下还作数的归属边」的取数语句：每行一条边（`panel` / `member`，`with_noun` 时再带成员的 `noun`）。
/// 按房间过滤（[`resolve_members_durable`]）在同一条语句中判断软删除，
/// 「哪些边作数」只在这里写一遍；`with_noun = false` 时的文本与抽出来之前逐字相同（单测钉住）。
/// **必须滤掉 `out.deleted = true`**：构件被删后 `pe` 行还在（`deleted` 置位）、`room_relate`
/// （`pe:24381_35186` 2466 → 2368，`pe:24381_855` 1558 → 1460），全库 196 条这样的脏边。
/// 写成 `out.deleted != true` 而不是 `!out.deleted`：老边的 `deleted` 字段是 NONE，
/// `!NONE` 在 mem 引擎上不是 true，会误杀正常边。
pub(crate) fn panel_member_rows_sql(panel_keys: &[String], with_noun: bool) -> String {
    let noun = if with_noun { ", out.noun AS noun" } else { "" };
    // 每个面板走一次图遍历，再 `array::flatten` 拼成一批，**不要**写成
    // `FROM room_relate WHERE in IN [...]`：后者是全表扫，真库两块面板实测
    // 数组字面量里也不能用 `UNION ALL`（SurrealDB 报 parse error）。
    let per_panel = panel_keys
        .iter()
        .map(|key| {
            format!(
                "array::flatten([(SELECT record::id(in) AS panel, record::id(out) AS member{noun} \
                 FROM {key}->room_relate WHERE out.deleted != true)])"
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("RETURN array::flatten([{per_panel}]);")
}

#[derive(serde::Deserialize)]
struct MembershipRow {
    panel: String,
    member: String,
}

/// 两种图遍历共用同一份在册面板映射。历史面板、重复边和共用墙都不能改变房间下标。
fn index_memberships(
    rooms_of: &mut HashMap<RefU64, Vec<usize>>,
    panels: &PanelRooms,
    rows: Vec<MembershipRow>,
) {
    for row in rows {
        let Some(member) = parse_record_id(&row.member) else {
            continue;
        };
        let Some(indices) =
            parse_record_id(&row.panel).and_then(|panel| panels.get(&RefnoEnum::from(panel)))
        else {
            continue;
        };
        for index in indices {
            push_room_index(rooms_of, member, *index);
        }
    }
}

/// 摄入 / 落盘形态：`room_relate` 边里 `in ∈ 所选面板` 的 `out`，连同 `in` 一起取，好知道每个成员挂在哪几间房下。
/// 取数语句（含「滤掉已删构件」「走图遍历」两条口径）在 [`panel_member_rows_sql`]。
async fn resolve_members_durable(db: &Surreal<Any>, panels: &PanelRooms) -> anyhow::Result<Members> {
    if panels.is_empty() {
        return Ok(Members {
            set: HashSet::new(),
            rooms_of: HashMap::new(),
            unresolved: 0,
        });
    }
    let mut keys = panels
        .keys()
        .map(|panel| panel.to_pe_key())
        .collect::<Vec<_>>();
    keys.sort();
    let sql = panel_member_rows_sql(&keys, false);
    let mut response = db.query(sql).await?.check()?;
    let mut rooms_of = HashMap::new();
    index_memberships(&mut rooms_of, panels, response.take(0)?);
    Ok(Members {
        set: rooms_of.keys().copied().collect(),
        rooms_of,
        unresolved: 0,
    })
}

/// 自动归房的小范围查询只沿候选构件的入边找面板。限制单次语句大小和往返次数，
/// 大范围仍按面板读一遍，避免对多达 20 万个候选逐批反查。
const MEMBER_BATCH: usize = 1024;
const MEMBER_LOOKUP_LIMIT: usize = 16 * MEMBER_BATCH;

async fn candidate_rooms(
    db: &Surreal<Any>,
    panels: &PanelRooms,
    candidates: &[RefU64],
) -> anyhow::Result<HashMap<RefU64, Vec<usize>>> {
    let mut rooms_of = HashMap::new();
    if panels.is_empty() {
        return Ok(rooms_of);
    }
    for batch in candidates.chunks(MEMBER_BATCH) {
        let keys = batch
            .iter()
            .map(|refno| RefnoEnum::from(*refno).to_pe_key())
            .collect::<Vec<_>>()
            .join(",");
        let sql = format!(
            "SELECT record::id(in) AS panel, record::id(out) AS member \
             FROM array::flatten(([{keys}])<-room_relate) WHERE out.deleted != true;"
        );
        let mut response = db.query(sql).await?.check()?;
        index_memberships(&mut rooms_of, panels, response.take(0)?);
    }
    Ok(rooms_of)
}

/// 候选所在库的房间边是否都对齐到当前代（`e3d.room.lookup` 的第 2 层判据）；只在落盘形态下作数。
async fn library_alignment_current(dbnums: &BTreeSet<u32>) -> Option<bool> {
    if !crate::options::store_mode().is_durable() {
        return None;
    }
    let mut all_current = true;
    for dbnum in dbnums {
        let generation = match crate::store_ops::dbnum_state::read(*dbnum).await {
            // `model_room_generation` 只在整库重算全过后才回盖本代，自带证据——不叠加
            // `model_sesno > 0`（issue #56：不跑模型管线的节点该格恒 0，但房间边是真的算齐了）。
            Ok(Some(state)) => state.model_room_generation,
            _ => None,
        };
        if !crate::room::resident::library_room_alignment_is_current(generation.as_deref()) {
            all_current = false;
        }
    }
    Some(all_current)
}

/// 只核「房间体制可用 + 请求的房间都在册」，不解成员：树路由在扫树**之前**先过这一道，好让「不在册 → 400」
/// 排在「中心构件没有盒 → 404」前面（`rooms/{refno}/tree` 的房间既是范围又是过滤，不在册的房间自然也没有盒，
pub fn ensure_rooms_registered(requested: &BTreeSet<RefU64>) -> Result<(), SpatialQueryError> {
    let visibility = crate::room::pending::global_visibility();
    require_visible(&visibility)?;
    let availability = rooms_availability();
    let Some(model) = availability.model else {
        return Err(SpatialQueryError::RoomsUnavailable {
            status: availability.status,
            reason: availability.reason,
        });
    };
    select_rooms(&model, Some(requested)).map(|_| ())
}

/// 自动归房按候选反查时，直管两端可能在范围外。沿用同一次查询的面板下标补齐它们。
pub(crate) struct TreeRoomScope {
    pub scope: RoomScope,
    pub(super) model: Option<Arc<ResidentRoomModel>>,
    endpoint_panels: Option<PanelRooms>,
}

impl TreeRoomScope {
    pub async fn include_tube_ends(
        &mut self,
        db: &Surreal<Any>,
        ends: impl Iterator<Item = RefU64>,
    ) -> anyhow::Result<()> {
        let Some(panels) = &self.endpoint_panels else {
            return Ok(());
        };
        let missing = ends
            .filter(|end| !self.scope.member_rooms.contains_key(end))
            .collect::<BTreeSet<_>>();
        // 端点只用于挂直管。无边的范围外端点留空，沿用单元归属，不能增加命中数。
        if missing.len() > MEMBER_LOOKUP_LIMIT {
            let all = resolve_members_durable(db, panels).await?;
            self.scope.member_rooms.extend(
                all.rooms_of.into_iter().filter(|(end, _)| missing.contains(end)),
            );
        } else {
            let keys = missing.into_iter().collect::<Vec<_>>();
            self.scope.member_rooms.extend(candidate_rooms(db, panels, &keys).await?);
        }
        Ok(())
    }
}

/// 只需要构件归属的调用者保持原接口，直管补查使用保留面板下标的版本。
pub async fn resolve_tree_room_scope(
    requested: Option<&BTreeSet<RefU64>>,
    candidates: &[RefU64],
    attrs: &dyn ElementAttributes,
) -> Result<RoomScope, SpatialQueryError> {
    Ok(resolve_tree_scope_with_panels(requested, candidates, attrs).await?.scope)
}

fn require_visible(visibility: &crate::room::pending::Visibility) -> Result<(), SpatialQueryError> {
    if visibility.current() {
        return Ok(());
    }
    Err(SpatialQueryError::RoomsUnavailable {
        status: STATUS_INITIALIZING,
        reason: Some("房间归属待核对，暂时无法按房间分组".into()),
    })
}

pub(crate) async fn resolve_tree_scope_with_panels(
    requested: Option<&BTreeSet<RefU64>>,
    candidates: &[RefU64],
    attrs: &dyn ElementAttributes,
) -> Result<TreeRoomScope, SpatialQueryError> {
    if let Some(rooms) = requested {
        return registered_tree_scope(rooms, candidates, attrs).await;
    }
    let visibility = crate::room::pending::global_visibility();
    require_visible(&visibility)?;
    let candidates = dedup(candidates);
    let mut result = if let Some(model) = rooms_availability().model {
        resolve_registered_scope(model, None, candidates.clone(), attrs).await?
    } else {
        TreeRoomScope {
            model: None,
            scope: RoomScope {
                rooms: Vec::new(),
                members: HashSet::new(),
                member_rooms: HashMap::new(),
                unresolved: candidates.len(),
                source: "unavailable",
                definition_version: None,
                library_alignment_current: None,
            },
            endpoint_panels: None,
        }
    };
    require_visible(&visibility)?;
    let scope = &mut result.scope;
    let unassigned = scope.rooms.len();
    for refno in candidates {
        let rooms = scope.member_rooms.entry(refno).or_default();
        if rooms.is_empty() {
            rooms.push(unassigned);
        }
        scope.members.insert(refno);
    }
    scope.rooms.push(RoomRef {
        refno: "unassigned".to_string(),
        room_num: "未归属房间".to_string(),
    });
    Ok(result)
}

/// `rooms=` 的解算入口，显式选房保留完整的面板成员集。
pub async fn resolve_room_scope(
    requested: &BTreeSet<RefU64>,
    candidates: &[RefU64],
    attrs: &dyn ElementAttributes,
) -> Result<RoomScope, SpatialQueryError> {
    Ok(registered_tree_scope(requested, candidates, attrs).await?.scope)
}

async fn registered_tree_scope(
    requested: &BTreeSet<RefU64>,
    candidates: &[RefU64],
    attrs: &dyn ElementAttributes,
) -> Result<TreeRoomScope, SpatialQueryError> {
    let visibility = crate::room::pending::global_visibility();
    require_visible(&visibility)?;
    let availability = rooms_availability();
    let Some(model) = availability.model else {
        return Err(SpatialQueryError::RoomsUnavailable {
            status: availability.status,
            reason: availability.reason,
        });
    };
    let result = resolve_registered_scope(model, Some(requested), dedup(candidates), attrs).await?;
    require_visible(&visibility)?;
    Ok(result)
}

async fn resolve_registered_scope(
    model: Arc<ResidentRoomModel>,
    requested: Option<&BTreeSet<RefU64>>,
    candidates: Vec<RefU64>,
    attrs: &dyn ElementAttributes,
) -> Result<TreeRoomScope, SpatialQueryError> {
    let (rooms, panels) = select_rooms(&model, requested)?;
    let definition_version = Some(model.input_version());
    let read_through = crate::options::data_face().is_read_through();
    let mut endpoint_panels = None;
    let mut alignment = None;
    let members = if candidates.is_empty() {
        Members { set: HashSet::new(), rooms_of: HashMap::new(), unresolved: 0 }
    } else if read_through {
        let model = Arc::clone(&model);
        tokio::task::spawn_blocking(move || {
            resolve_members_in_memory(model, &panels, &candidates)
        })
        .await
        .map_err(|join| {
            SpatialQueryError::Internal(anyhow::anyhow!("room scope task aborted: {join}"))
        })?
        .map_err(SpatialQueryError::Internal)?
    } else {
        let members = if requested.is_none() && candidates.len() <= MEMBER_LOOKUP_LIMIT {
            let rooms_of = candidate_rooms(&aios_core::SUL_DB, &panels, &candidates)
                .await
                .map_err(SpatialQueryError::Internal)?;
            endpoint_panels = Some(panels);
            // 自动归房统一在调用处把所有候选（包括未归属）放进成员集。
            Members { set: HashSet::new(), rooms_of, unresolved: 0 }
        } else {
            resolve_members_durable(&aios_core::SUL_DB, &panels)
                .await
                .map_err(SpatialQueryError::Internal)?
        };
        let dbnums = candidates.iter().filter_map(|refno| attrs.dbnum_of(*refno)).collect();
        alignment = library_alignment_current(&dbnums).await;
        members
    };
    Ok(TreeRoomScope {
        model: Some(model),
        scope: RoomScope {
            rooms,
            members: members.set,
            member_rooms: members.rooms_of,
            unresolved: members.unresolved,
            source: if read_through { SOURCE_MEMORY } else { SOURCE_DURABLE },
            definition_version,
            library_alignment_current: alignment,
        },
        endpoint_panels,
    })
}

/// 单测 / 纯函数用：不经房间体制，直接由「所选房间 + 已知成员边」拼一个 scope。每个成员都记成属于第一间房
/// （`rooms` 为空则不记）；要指定成员挂在哪几间房用 [`room_scope_with_member_rooms`]。
pub fn room_scope_from_members(
    rooms: Vec<RoomRef>,
    members: impl IntoIterator<Item = RefU64>,
    unresolved: usize,
) -> RoomScope {
    let first_room = (!rooms.is_empty()).then_some(0usize);
    let members = members.into_iter().collect::<HashSet<_>>();
    let member_rooms = first_room
        .map(|index| {
            members
                .iter()
                .map(|member| (*member, vec![index]))
                .collect()
        })
        .unwrap_or_default();
    RoomScope {
        rooms,
        members,
        member_rooms,
        unresolved,
        source: SOURCE_MEMORY,
        definition_version: None,
        library_alignment_current: None,
    }
}

/// 单测 / 纯函数用：成员带上「属于 `rooms` 里的哪几间（下标）」。
pub fn room_scope_with_member_rooms(
    rooms: Vec<RoomRef>,
    member_rooms: impl IntoIterator<Item = (RefU64, Vec<usize>)>,
    unresolved: usize,
) -> RoomScope {
    let mut members = HashSet::new();
    let mut rooms_of: HashMap<RefU64, Vec<usize>> = HashMap::new();
    for (member, indices) in member_rooms {
        members.insert(member);
        for index in indices {
            push_room_index(&mut rooms_of, member, index);
        }
    }
    RoomScope {
        rooms,
        members,
        member_rooms: rooms_of,
        unresolved,
        source: SOURCE_MEMORY,
        definition_version: None,
        library_alignment_current: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::model::{RoomPanelMap, RoomPanels};

    fn refno(seq: u32) -> RefU64 {
        RefU64::from_two_nums(4_000_000_013, seq)
    }

    #[derive(Default)]
    struct TableAttrs {
        dbnums: HashMap<RefU64, u32>,
        names: HashMap<RefU64, String>,
    }

    impl ElementAttributes for TableAttrs {
        fn dbnum_of(&self, refno: RefU64) -> Option<u32> {
            self.dbnums.get(&refno).copied()
        }
        fn name_of(&self, refno: RefU64) -> Option<String> {
            self.names.get(&refno).cloned()
        }
    }

    fn rooms() -> Vec<RoomPanels> {
        vec![
            RoomPanels {
                room: RefnoEnum::from(refno(2)),
                room_num: "B202".into(),
                panels: vec![RefnoEnum::from(refno(20)), RefnoEnum::from(refno(21))],
            },
            RoomPanels {
                room: RefnoEnum::from(refno(1)),
                room_num: "A101".into(),
                panels: vec![RefnoEnum::from(refno(10))],
            },
            RoomPanels {
                room: RefnoEnum::from(refno(3)),
                room_num: "A101".into(),
                panels: vec![],
            },
        ]
    }

    #[test]
    fn room_list_is_sorted_by_room_num_then_refno_and_carries_name_dbnum_panel_count() {
        let attrs = TableAttrs {
            dbnums: HashMap::from([(refno(1), 4_000_000_013)]),
            names: HashMap::from([(refno(1), "/A101-RM".to_string())]),
        };
        let items = room_list_items(&rooms(), &attrs);
        assert_eq!(
            items
                .iter()
                .map(|item| item.room_num.as_str())
                .collect::<Vec<_>>(),
            ["A101", "A101", "B202"]
        );
        assert_eq!(items[0].refno, refno(1).to_string());
        assert_eq!(items[0].name.as_deref(), Some("/A101-RM"));
        assert_eq!(items[0].dbnum, Some(4_000_000_013));
        assert_eq!(items[0].panel_count, 1);
        assert_eq!(items[0].panel_refnos, vec![refno(10).to_string()]);
        assert_eq!(items[1].refno, refno(3).to_string(), "同房间号按 refno 兜底");
        assert_eq!(
            (items[1].name.as_deref(), items[1].dbnum),
            (None, None),
            "答不出就是 null"
        );
        assert_eq!(items[2].panel_count, 2);
    }

    #[test]
    fn panel_gaps_are_matched_by_panel_id_even_with_repeated_room_numbers() {
        let mut response = RoomsResponse {
            status: STATUS_READY,
            reason: None,
            definition_version: Some("v1".into()),
            member_counts: None,
            rooms: room_list_items(&rooms(), &TableAttrs::default()),
        };
        assert!(response.rooms.iter().all(|r| r.missing_panel_refnos.is_none()));
        response.attach_panel_gaps(&[refno(21).into(), refno(10).into(), refno(90).into()]);
        let rows = serde_json::to_value(response.rooms).unwrap();
        assert_eq!(rows[0]["missing_panel_refnos"], serde_json::json!([refno(10).to_string()]));
        assert_eq!(rows[1]["missing_panel_refnos"], serde_json::json!([]));
        assert_eq!(rows[2]["missing_panel_refnos"], serde_json::json!([refno(21).to_string()]));
    }

    #[test]
    fn selecting_rooms_unions_their_panels_and_rejects_unknown_refnos() {
        let model = ResidentRoomModel::from_projection(
            crate::room::resident::ResidentManifest {
                form: crate::room::resident::ResidentForm::Latest,
                key: "test".into(),
            },
            vec![],
            RoomPanelMap {
                rooms: rooms(),
                all_panels: HashSet::new(),
            },
            &[],
            Arc::<crate::room::resident::MeshCache>::default(),
        );
        let (picked, panels) = select_rooms(&model, Some(&BTreeSet::from([refno(1), refno(2)])))
            .expect("both rooms are registered");
        assert_eq!(
            picked
                .iter()
                .map(|room| room.room_num.as_str())
                .collect::<Vec<_>>(),
            ["A101", "B202"],
            "按请求里的 refno 序（BTreeSet）"
        );
        assert_eq!(panels.len(), 3);
        assert_eq!(panels[&RefnoEnum::from(refno(10))], vec![0], "A101 的面板指回第 0 间");
        assert_eq!(panels[&RefnoEnum::from(refno(21))], vec![1], "B202 的面板指回第 1 间");
        let (all, all_panels) = select_rooms(&model, None).unwrap();
        assert_eq!(&all[..2], &picked);
        assert_eq!(all[2].refno, refno(3).to_string(), "同号不同 Refno 的房间都要保留");
        assert_eq!(all_panels, panels);
        let error = select_rooms(&model, Some(&BTreeSet::from([refno(99)])))
            .expect_err("unregistered room");
        assert!(
            matches!(error, SpatialQueryError::BadRequest(message) if message.contains("不是在册房间"))
        );
    }

    /// 「判不出归属」是常态，不出警告；只有代次过期才提示。条数照旧进 `room_status`。
    #[test]
    fn scope_warnings_only_report_stale_alignment_not_unresolved() {
        let mut scope = room_scope_from_members(
            vec![RoomRef {
                refno: refno(1).to_string(),
                room_num: "A101".into(),
            }],
            [refno(100), refno(101)],
            3,
        );
        assert!(scope.contains(refno(100)));
        assert!(!scope.contains(refno(102)));
        assert!(
            scope.warnings().is_empty(),
            "无房间归属是正常现象，不该出现在 warnings 里"
        );
        scope.library_alignment_current = Some(false);
        assert_eq!(scope.warnings().len(), 1, "代次过期仍要提示");
        let status = scope.status_json();
        assert_eq!((status.matched, status.unresolved), (2, 3), "条数仍如实上报");
        assert_eq!(status.rooms[0].room_num, "A101");
        scope.library_alignment_current = Some(true);
        assert!(scope.warnings().is_empty());
    }

    /// 读透路径的合成用例：一块 1000³ 的在册面板（房间 R1），三条候选——一条整个在里面、一条整个在外面、一条没有投影记录。
    #[test]
    fn memory_path_marks_members_inside_the_room_and_counts_candidates_without_records() {
        use crate::model::memory_store::{ProjectedGeometry, ProjectedShape};
        use crate::room::model::box_mesh_for_test;
        use crate::room::resident::{MeshCache, ResidentForm, ResidentManifest};
        use glam::Vec3;
        let dir = tempfile::tempdir().unwrap();
        box_mesh_for_test(Vec3::ZERO, Vec3::splat(1000.))
            .ser_to_file(&dir.path().join("panel.mesh"))
            .unwrap();
        box_mesh_for_test(Vec3::ZERO, Vec3::splat(1.))
            .ser_to_file(&dir.path().join("unit.mesh"))
            .unwrap();
        let record = |id: u32, mesh: &str, min: f32, max: f32, scale: f32| ProjectedGeometry {
            record_id: format!("r{id}"),
            geometry_id: e3d_model::elmodl::GeometryId::Element {
                refno: e3d_io::refno::RefNo::new(4_000_000_013, id).to_string(),
            },
            source_refno: e3d_io::refno::RefNo::new(4_000_000_013, id),
            dbnum: 4_000_000_013,
            source_sesno: 1,
            noun: "EQUI".into(),
            mesh_id: mesh.into(),
            world_transform: glam::DMat4::from_scale_rotation_translation(
                glam::DVec3::splat(scale as f64),
                glam::DQuat::IDENTITY,
                glam::DVec3::splat(min as f64),
            ),
            world_bounds: [[min; 3], [max; 3]],
            ancestors: vec![],
            shape: ProjectedShape::Baked,
            tube: None,
        };
        let panel = RefnoEnum::from(refno(10));
        let map = RoomPanelMap {
            rooms: vec![
                RoomPanels {
                    room: RefnoEnum::from(refno(1)),
                    room_num: "R1".into(),
                    panels: vec![panel],
                },
                RoomPanels {
                    room: RefnoEnum::from(refno(2)),
                    room_num: "R2".into(),
                    panels: vec![RefnoEnum::from(refno(11))],
                },
            ],
            all_panels: HashSet::from([panel, RefnoEnum::from(refno(11))]),
        };
        let panel_record = record(10, "panel", 0., 1000., 1.);
        let model = Arc::new(ResidentRoomModel::from_projection(
            ResidentManifest {
                form: ResidentForm::Latest,
                key: "test".into(),
            },
            vec![],
            map,
            &[panel_record],
            Arc::<MeshCache>::default(),
        ));

        // 30：200..400 整个在面板里；31：5000..5200 整个在外面；32：没有记录。
        let inside = record(30, "unit", 200., 400., 200.);
        let outside = record(31, "unit", 5000., 5200., 200.);
        let candidates = [refno(30), refno(31), refno(32), refno(30)];
        let members = members_from_records(
            model.clone(),
            dir.path().to_path_buf(),
            &HashMap::from([(panel, vec![0usize])]),
            &candidates,
            &[inside.clone(), outside.clone()],
        )
        .expect("room calculation");
        assert_eq!(members.set, HashSet::from([refno(30)]));
        assert_eq!(
            members.rooms_of,
            HashMap::from([(refno(30), vec![0])]),
            "成员经面板指回它所属的房间下标"
        );
        assert_eq!(
            members.unresolved, 1,
            "只有 32 没有记录；重复给的 30 有记录、不算（调用方本就先去重）"
        );

        let other = members_from_records(
            model,
            dir.path().to_path_buf(),
            &HashMap::from([(RefnoEnum::from(refno(11)), vec![1usize])]),
            &[refno(30), refno(31)],
            &[inside, outside],
        )
        .expect("room calculation");
        assert!(other.set.is_empty());
        assert!(other.rooms_of.is_empty());
        assert_eq!(other.unresolved, 0);
    }

    #[test]
    fn scope_helpers_record_which_rooms_each_member_belongs_to() {
        let rooms = vec![
            RoomRef {
                refno: refno(1).to_string(),
                room_num: "A101".into(),
            },
            RoomRef {
                refno: refno(2).to_string(),
                room_num: "B202".into(),
            },
        ];
        let scope = room_scope_from_members(rooms.clone(), [refno(100)], 0);
        assert_eq!(scope.member_rooms[&refno(100)], vec![0], "缺省记成第一间");

        let scope = room_scope_with_member_rooms(
            rooms,
            [(refno(100), vec![1, 0, 1]), (refno(101), vec![1])],
            0,
        );
        assert_eq!(scope.members, HashSet::from([refno(100), refno(101)]));
        assert_eq!(scope.member_rooms[&refno(100)], vec![0, 1], "下标升序去重");
        assert_eq!(scope.member_rooms[&refno(101)], vec![1]);
        assert_eq!(scope.status_json().matched, 2);
    }

    #[test]
    fn durable_ids_parse_with_or_without_surreal_brackets() {
        for text in ["4000000013_5", "⟨4000000013_5⟩", "`4000000013_5`"] {
            let parsed = text
                .trim_matches(|c| c == '⟨' || c == '⟩' || c == '`')
                .parse::<RefU64>().expect("refno parses");
            assert_eq!(parsed, refno(5));
        }
    }

    /// 构件被删后 `pe` 行还在（`deleted` 置位）、`room_relate` 边也还在。不滤就会把
    /// 已删构件算成房间成员：真库两块跨房面板各多算 98 个（`pe:24381_35186`
    /// 2466 → 2368、`pe:24381_855` 1558 → 1460），全库 196 条这样的脏边。
    #[tokio::test]
    async fn reverse_membership_matches_panel_walk_across_batches_and_supplements_only_known_ends() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("candidate_rooms").await.unwrap();
        let pe = |n| RefnoEnum::from(refno(n)).to_pe_key();
        let panels = PanelRooms::from([
            (RefnoEnum::from(refno(10)), vec![1, 2]),
            (RefnoEnum::from(refno(20)), vec![0, 1]),
        ]);
        db.query(format!(
            "CREATE {shared}; CREATE {deleted} SET deleted = true; \
             CREATE {extra} SET deleted = false; \
             RELATE {a}->room_relate->{shared}; RELATE {b}->room_relate->{shared}; \
             RELATE {a}->room_relate->{deleted}; RELATE {a}->room_relate->{extra}; \
             RELATE {b}->room_relate->{end}; RELATE {old}->room_relate->{outside};",
            a = pe(10), b = pe(20), old = pe(30), shared = pe(101), deleted = pe(102),
            extra = pe(103), end = pe(104), outside = pe(105)
        ))
        .await.unwrap().check().unwrap();

        let mut candidates = (1000..1000 + MEMBER_BATCH as u32 - 1).map(refno).collect::<Vec<_>>();
        candidates.extend([refno(101), refno(102), refno(103), refno(105), refno(101)]);
        let got = candidate_rooms(&db, &panels, &candidates).await.unwrap();
        assert_eq!(got, HashMap::from([(refno(101), vec![0, 1, 2]), (refno(103), vec![1, 2])]));
        let all = resolve_members_durable(&db, &panels).await.unwrap().rooms_of;
        assert_eq!(all.len(), 3);
        let mut result = TreeRoomScope {
            model: None,
            scope: room_scope_with_member_rooms(Vec::new(), got, 0),
            endpoint_panels: Some(panels),
        };
        let members = result.scope.members.clone();
        result.include_tube_ends(
            &db,
            [refno(101), refno(104), refno(104), refno(105), refno(106)].into_iter(),
        ).await.unwrap();
        assert_eq!(result.scope.member_rooms, all);
        assert_eq!(result.scope.members, members);
        assert!(!result.scope.contains(refno(104)));
        assert!(candidate_rooms(&db, &PanelRooms::new(), &candidates).await.unwrap().is_empty());
    }

    /// 2026-11-19（Spec 038）：取数语句抽成 `panel_member_rows_sql`，给「按房间数构件数」共用。三条断言原样
    /// 跟着语句走（切的是语句所在的函数），另钉 `resolve_members_durable` 只经它取数、不自己再拼一份。
    #[test]
    fn durable_members_filter_soft_deleted_parts() {
        let (code, body) = top_level_fn("fn panel_member_rows_sql(");
        assert!(
            code.contains("out.deleted != true"),
            "落盘形态必须滤掉已删构件（写成 != true 而不是 !out.deleted：\
             老边的 deleted 是 NONE，!NONE 在 mem 引擎上不是 true，会误杀正常边）:\n{body}"
        );
        assert!(
            !code.contains("FROM room_relate WHERE in IN"),
            "不许退回全表扫描形态：真库两块面板实测 1102ms，图遍历只要 213ms（5.2 倍）:\n{body}"
        );
        assert!(
            code.contains("->room_relate"),
            "必须走图遍历（{{panel}}->room_relate），它才吃索引:\n{body}"
        );

        let (caller, caller_body) = top_level_fn("async fn resolve_members_durable(");
        assert!(
            caller.contains("panel_member_rows_sql(&keys, false)"),
            "resolve_members_durable 必须经 panel_member_rows_sql 取数（上面三条钉的是它）:\n{caller_body}"
        );
        assert!(
            !caller.contains("room_relate") && !caller.contains("SELECT"),
            "resolve_members_durable 不许自己再拼一份取数语句:\n{caller_body}"
        );
    }

    /// （`\nasync fn ` / `\nfn ` / `\npub` / `\n/// `）之前，避免被函数体内第一个 `}` 截断。
    fn top_level_fn(marker: &str) -> (String, &'static str) {
        let source = include_str!("rooms.rs");
        let body = source
            .split_once(marker)
            .unwrap_or_else(|| panic!("{marker} 必须存在"))
            .1;
        let end = ["\nasync fn ", "\nfn ", "\npub", "\n/// "]
            .iter()
            .filter_map(|next| body.find(next))
            .min().expect("函数之后必须还有别的内容");
        let body = &body[..end];
        let code = body
            .lines()
            .map(|line| line.trim_start())
            .filter(|line| !line.starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        (code, body)
    }

    /// 抽出来之前 `resolve_members_durable` 发给库的语句逐字抄在这里：不带 noun 时必须与它一字不差，
    #[test]
    fn panel_member_rows_sql_without_noun_is_the_statement_the_room_filter_always_sent() {
        let keys = vec!["pe:24381_855".to_string(), "pe:24381_35186".to_string()];
        assert_eq!(
            panel_member_rows_sql(&keys, false),
            "RETURN array::flatten([\
             array::flatten([(SELECT record::id(in) AS panel, record::id(out) AS member \
             FROM pe:24381_855->room_relate WHERE out.deleted != true)]), \
             array::flatten([(SELECT record::id(in) AS panel, record::id(out) AS member \
             FROM pe:24381_35186->room_relate WHERE out.deleted != true)])]);"
        );
        assert_eq!(
            panel_member_rows_sql(&keys[..1], true),
            "RETURN array::flatten([\
             array::flatten([(SELECT record::id(in) AS panel, record::id(out) AS member, out.noun AS noun \
             FROM pe:24381_855->room_relate WHERE out.deleted != true)])]);"
        );
    }

    /// 不带 `member_counts` 的响应必须与加字段之前逐字节相同：两个新键都不出现，其余键的次序与写法不动。
    #[test]
    fn list_without_member_counts_serializes_exactly_as_before_the_fields_existed() {
        let attrs = TableAttrs {
            dbnums: HashMap::from([(refno(1), 4_000_000_013)]),
            names: HashMap::from([(refno(1), "/A101-RM".to_string())]),
        };
        let response = RoomsResponse {
            status: STATUS_READY,
            reason: None,
            definition_version: Some("gen-1".into()),
            member_counts: None,
            rooms: room_list_items(&rooms()[1..2], &attrs),
        };
        let json = serde_json::to_string(&response).expect("serializes");
        assert_eq!(
            json,
            format!(
                r#"{{"status":"ready","definition_version":"gen-1","rooms":[{{"refno":"{room}","room_num":"A101","name":"/A101-RM","dbnum":4000000013,"panel_count":1,"panel_refnos":["{panel}"]}}]}}"#,
                room = refno(1),
                panel = refno(10),
            )
        );
        assert!(
            !json.contains("member_count"),
            "没要构件数时 member_count / member_counts 两个键都不许出现: {json}"
        );
    }

    #[test]
    fn member_count_serializes_as_a_number_or_null_once_asked_for() {
        let mut items = room_list_items(&rooms(), &TableAttrs::default());
        items[0].member_count = Some(Some(7));
        items[1].member_count = Some(None);
        let json = serde_json::to_value(&items).expect("serializes");
        assert_eq!(json[0]["member_count"], serde_json::json!(7));
        let unknown = json[1].as_object().expect("object");
        assert!(
            unknown.contains_key("member_count") && unknown["member_count"].is_null(),
            "要了但数不出是 null: {json}"
        );
        assert!(
            !json[2]
                .as_object()
                .expect("object")
                .contains_key("member_count"),
            "没要就没有这个键: {json}"
        );
    }

    #[test]
    fn member_counts_block_serializes_reason_and_excluded_only_when_they_apply() {
        let ready = MemberCounts {
            status: MEMBER_COUNTS_READY,
            reason: None,
            elapsed_ms: 12,
            excluded: Some(MemberCountsExcluded {
                tube_units: 3,
                negative: 0,
                own_panels: 1,
                missing: 2,
            }),
            owed_dbnums: Some(Vec::new()),
        };
        assert_eq!(
            serde_json::to_string(&ready).expect("serializes"),
            r#"{"status":"ready","elapsed_ms":12,"excluded":{"tube_units":3,"negative":0,"own_panels":1,"missing":2},"owed_dbnums":[]}"#
        );
        let failed = MemberCounts {
            status: MEMBER_COUNTS_FAILED,
            reason: Some("读归属关系超时".into()),
            elapsed_ms: 15_000,
            excluded: None,
            owed_dbnums: None,
        };
        assert_eq!(
            serde_json::to_string(&failed).expect("serializes"),
            r#"{"status":"failed","reason":"读归属关系超时","elapsed_ms":15000,"owed_dbnums":null}"#,
            "欠账的库评估不出是 null，不是 []；没数成就没有 excluded（不拿 0 充数）"
        );
    }
}
