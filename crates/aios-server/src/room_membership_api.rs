//! `GET /api/v1/element/rooms` —— 构件 → 房间归属的**服务端**答案（契约：`web-service-api.md` §4.13.8，
//! spec 045）。
//! 为什么要有这条接口（2026-11-18）：plant-ui 的 `plant-ui-data::room::element_rooms`
//! 直连 SurrealDB 自己拼图边查询：`pe_owner` 找子层，再 `SELECT VALUE <-room_relate FROM <数组>`。
//! `FROM <数组>` 只遍历库里**存在的** `pe` 记录，缺记录的构件一行都出不来；平表化库里 `pe` /
//! `pe_owner` 空或不全，于是同一个构件（`24383/66477`，R512）后端 `e3d.room.lookup` 答得出、
//! plant-ui 显示「无房间归属」。从记录 id 直接走边（`<单条记录><-room_relate`）不需要 `pe`
//! 记录，所以单条查得到。这不是 fork（`surreal 2.1.4+20250317`）的毛病：补上 `pe` 记录和
//! `pe_owner` 边，同一条 SQL 在这个版本上查得出。
//! plant-ui 只负责把答案画出来。
//! - `status` / `reason`：房间体制此刻的状态，与 `/spatial/rooms` 同一处折出
//!   （[`aios_database::spatial::rooms::rooms_availability`]）；没就绪不是错误，照样 200；
//! 口径为什么是全部后代：房间边挂在有几何的叶子件上，BRAN 自己没有 `inst_relate` 行。只算直接子层时
//! 选 PIPE 一个成员都找不到：AMS 上 4 个 PIPE（含两个复制出来的）全答空、界面写「无房间归属」，而它们
//! 的管件在 2–9 间房里（2026-11-20）。WORL / SITE / ZONE 这类层级容器不在这里答（[`ContainerScope`]）。
//! - **读透形态**（`data_face().is_read_through()`，内存库）：走常驻房间模型的投影现算，子树里的生成根逐个算；
//! - **落盘形态**（RocksDB）：直读 `room_relate` 边 + `room_panel_relate` 登记表。
//! 房间名（算 `room_code` 的前缀）两支都从树服务的 `name_of` 取，与 `/spatial/rooms` 的 `name` 同源。
//! 注意落盘形态的边遍历写法：**不许**写 `SELECT VALUE <-room_relate FROM <数组>`（见上）。
//! `(<数组>)<-room_relate` 是每个目标一行、每列是该目标全部边的数组，只取首项会丢掉同一

use std::cmp::Ordering;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::str::FromStr;
use std::sync::Arc;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::Value;

use aios_database::model_domain::direct_tree::DirectTreeService;
use aios_database::room::model::RoomPanels;
use aios_database::spatial::rooms::{self, RoomsAvailability};

/// 答复里 `caliber` 的唯一取值：构件自身 ∪ 全部后代（spec 045 FR-002）。客户端只认这个值：
/// 之前的 `self_and_direct_members` 会漏掉 PIPE 这一层的房间，客户端按「服务端要升级」处理。
pub const CALIBER_SELF_AND_DESCENDANTS: &str = "self_and_descendants";

/// 层级容器（[`generation_root::is_coarse_hierarchy_noun`]：WORL / SITE / ZONE）不在这条接口里答：
#[derive(Debug)]
pub struct ContainerScope {
    pub noun: String,
}

impl std::fmt::Display for ContainerScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} 是层级容器，范围太大，不答房间归属：请按房间查看，或选它下面的管道 / 设备",
            self.noun
        )
    }
}

impl std::error::Error for ContainerScope {}

fn refuse_container(noun: &str) -> Result<()> {
    if aios_database::model_domain::generation_root::is_coarse_hierarchy_noun(noun) {
        return Err(ContainerScope {
            noun: noun.trim().to_ascii_uppercase(),
        }
        .into());
    }
    Ok(())
}

const ROOM_SYSTEM_NOT_READY: &str = "房间体制没有就绪，归属无从判断";
const NO_GENERATION_ROOT: &str = "构件不在任何生成单元里，房间归属无从计算";

/// `RefU64` 的字符串回解（`a_b` 与 `a/b` 都认）。
fn parse_refno(raw: &str) -> Option<RefU64> {
    RefU64::from_str(raw).ok()
}

/// `GET /api/v1/element/rooms` 的答复。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ElementRoomsReply {
    /// 问的构件（`a_b`）。
    pub refno: String,
    /// 口径，恒为 [`CALIBER_SELF_AND_DESCENDANTS`]。
    pub caliber: &'static str,
    /// 归属从哪来：`durable`（库上的 `room_relate` 边）/ `memory`（常驻房间模型现算）。
    pub source: &'static str,
    /// 房间体制此刻的状态，字面值见 `spatial::rooms::STATUS_*`。
    pub status: &'static str,
    /// 只在 `status` 不是 `ready` 时出现。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// 这份归属算完没有：`true` 算完（空列表 = 不在任何房间）；`false` 还没算完；`null` 判不了。恒出现。
    pub settled: Option<bool>,
    /// 只在 `settled` 不是 `true` 时出现。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled_reason: Option<String>,
    /// 按强度排序（最强在前，首条即「主归属」）。
    #[serde(skip_serializing_if="Option::is_none")]
    pub assignment:Option<Value>,
    pub memberships: Vec<RoomMembership>,
}

/// 一条归属（与 plant-ui `RoomRelation` 同形）。答不出的格一律 `null`，不补看起来像真的值。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RoomMembership {
    /// 房间 FRMW。面板不在册（陈旧边）、或共用墙按房号也挑不出唯一一间时为 `null`。
    pub room: Option<String>,
    /// 房号（`room_relate.room_num`）。
    pub room_num: String,
    /// `{前缀}-{归一化房号}`，与 `fn::room_code` 同构；房间或房间名不明、房号长度算不出时 `null`。
    pub room_code: Option<String>,
    /// 归属经由的面板。
    #[serde(skip_serializing_if="String::is_empty")]
    pub panel: String,
    #[serde(skip_serializing_if="Option::is_none")]
    pub holder: Option<String>,
    #[serde(skip_serializing_if="Option::is_none")]
    pub assignment_status: Option<String>,
    /// 元素 AABB 八顶点落在面板内的个数（0-8），主排序键。老边没有这一格时 `null`。
    pub inside_count: Option<u8>,
    /// 元素中心到面板中心的距离，平局时越小越强。老边没有这一格时 `null`。
    pub center_dist: Option<f32>,
    /// 精确关系：`contained` / `intersecting` / `encloses`。老边没有这一格时 `null`。
    pub relation: Option<String>,
    /// 元素体积落在房间内的比例（0–1），主排序键。老边没有、体积求交做不了时 `null`。
    pub overlap_fraction: Option<f64>,
    /// 这条归属来自某个后代（成员、成员的成员……）而非元素自身。
    pub via_member: bool,
}

/// 一条原始边（`room_relate` 的一行或读透应答的一条）。
#[derive(Debug, Clone, PartialEq)]
struct Edge {
    panel: RefU64,
    /// 面板所在的房间；不在册、或共用墙按房号也挑不出唯一一间时为 `None`。
    room: Option<RefU64>,
    room_num: String,
    inside_count: Option<u8>,
    center_dist: Option<f32>,
    relation: Option<String>,
    overlap_fraction: Option<f64>,
    /// 这条边挂在谁身上：元素自身或某个后代。
    holder: RefU64,
}

/// 「算完没有」的一份判定：`value` 即答复的 `settled`，不是 `true` 时带原因。
#[derive(Debug, Clone, PartialEq)]
struct Settled {
    value: Option<bool>,
    reason: Option<String>,
}

impl Settled {
    fn yes() -> Self {
        Self {
            value: Some(true),
            reason: None,
        }
    }

    fn no(reason: impl Into<String>) -> Self {
        Self {
            value: Some(false),
            reason: Some(reason.into()),
        }
    }

    fn unknown(reason: impl Into<String>) -> Self {
        Self {
            value: None,
            reason: Some(reason.into()),
        }
    }
}

fn edge_cmp(a: &Edge, b: &Edge) -> Ordering {
    let key = |e: &Edge| aios_database::room::strength::RoomStrength {
        overlap_fraction: e.overlap_fraction,
        inside_count: e.inside_count,
        center_dist: e.center_dist,
    };
    key(a).strongest_first(key(b))
}

/// 与 `fn::room_code` 同构：前缀 = 房间名去掉首 `/` 后按 `-` 分割的首段；
/// 房号 4 位原样，5 位去掉第 2 个字符（`RM301` -> `R301`），其余长度算不出。
pub(crate) fn room_code_of(room_name: &str, room_num: &str) -> Option<String> {
    let prefix = room_name
        .trim_start_matches('/')
        .split('-')
        .next()
        .filter(|s| !s.is_empty())?;
    if !room_num.is_ascii() {
        return None;
    }
    let code = match room_num.len() {
        4 => room_num.to_string(),
        5 => format!("{}{}", &room_num[..1], &room_num[2..]),
        _ => return None,
    };
    Some(format!("{prefix}-{code}"))
}

/// 归并键：房间明确时是房间 refno——同房号的两间房各占一行（AMS 有 6 个房号被两间房共用，按房号归并
/// 会吞掉其中一间）；房间不明时退到「房间不明 + 房号」。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum MergeKey {
    Room(u64),
    Unresolved(String),
}

/// 自身边 ∪ 子层边 -> 每间房保留最强一条（平局保自身边），再按强度排出全序。
fn merge_edges(self_refno: RefU64, edges: Vec<Edge>) -> Vec<Edge> {
    let mut best: HashMap<MergeKey, Edge> = HashMap::new();
    for edge in edges {
        let key = match edge.room {
            Some(room) => MergeKey::Room(room.0),
            None => MergeKey::Unresolved(edge.room_num.clone()),
        };
        match best.entry(key) {
            Entry::Vacant(slot) => {
                slot.insert(edge);
            }
            Entry::Occupied(mut slot) => {
                let current = slot.get_mut();
                // 平局保自身边：强度一样时「自己在房里」比「成员在房里」说得更直接。
                let ord = edge_cmp(&edge, current)
                    .then_with(|| (edge.holder != self_refno).cmp(&(current.holder != self_refno)))
                    .then_with(|| edge.panel.0.cmp(&current.panel.0))
                    .then_with(|| edge.holder.0.cmp(&current.holder.0));
                if ord.is_lt() {
                    *current = edge;
                }
            }
        }
    }
    let mut merged: Vec<Edge> = best.into_values().collect();
    merged.sort_by(|a, b| {
        edge_cmp(a, b)
            .then_with(|| a.room_num.cmp(&b.room_num))
            .then_with(|| a.room.map(|room| room.0).cmp(&b.room.map(|room| room.0)))
            .then_with(|| a.panel.0.cmp(&b.panel.0))
    });
    merged
}

/// 一条边落在哪间房：面板只登记在一间房里就是它；登记在几间房里（共用墙）时按边上的房号挑，
fn resolve_room(
    candidates: &[RefU64],
    room_num: &str,
    room_nums: &HashMap<u64, String>,
) -> Option<RefU64> {
    if let [only] = candidates {
        return Some(*only);
    }
    let mut matching = candidates
        .iter()
        .filter(|room| room_nums.get(&room.0).map(String::as_str) == Some(room_num));
    let first = *matching.next()?;
    matching.next().is_none().then_some(first)
}

/// 常驻房间模型里「房间 → 房号」，给共用墙上的边按房号挑房间用。
fn room_nums_of(rooms: &[RoomPanels]) -> HashMap<u64, String> {
    rooms
        .iter()
        .map(|room| (room.room.refno().0, room.room_num.clone()))
        .collect()
}

/// `room_num` 一格：必须是字符串。
fn parse_room_num(value: Option<&Value>) -> Result<String> {
    match value.filter(|value| !value.is_null()) {
        Some(Value::String(room_num)) => Ok(room_num.clone()),
        Some(other) => bail!("room_num 不是字符串：{other}"),
        None => bail!("没有 room_num"),
    }
}

/// `inside_count` 一格：缺 → `None`；0–8 的整数 → 值；别的一律报错（不补 0、不截断）。
fn parse_inside_count(value: Option<&Value>) -> Result<Option<u8>> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    value
        .as_u64()
        .filter(|count| *count <= 8)
        .map(|count| Some(count as u8))
        .ok_or_else(|| anyhow!("inside_count 不是 0–8 的整数：{value}"))
}

/// `center_dist` 一格：缺 → `None`；数 → 值；别的一律报错。
fn parse_center_dist(value: Option<&Value>) -> Result<Option<f32>> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    value
        .as_f64()
        .filter(|dist| *dist >= 0. && (*dist as f32).is_finite())
        .map(|dist| Some(dist as f32))
        .ok_or_else(|| anyhow!("center_dist 不是数：{value}"))
}

/// `relation` 一格：缺 → `None`；字符串 → 值；别的一律报错。
fn parse_relation(value: Option<&Value>) -> Result<Option<String>> {
    match value.filter(|value| !value.is_null()) {
        None => Ok(None),
        Some(Value::String(relation)) => Ok(Some(relation.clone())),
        Some(other) => bail!("relation 不是字符串：{other}"),
    }
}

/// `overlap_fraction` 一格：缺 → `None`；0–1 的数 → 值；别的一律报错。
fn parse_overlap_fraction(value: Option<&Value>) -> Result<Option<f64>> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    value
        .as_f64()
        .filter(|fraction| (0.0..=1.0).contains(fraction))
        .map(Some)
        .ok_or_else(|| anyhow!("overlap_fraction 不是 0–1 的数：{value}"))
}

/// 边查询：自身边 ∪ 全部后代的边，一边一行。
/// `anc CONTAINS` 的结果里）。`($targets)<-room_relate` 按目标分组（每个目标一个边数组），
/// `array::flatten` 摊平后再投影**显式列**（`SELECT in, room_num, ...`，不是 `SELECT VALUE <-room_relate`），
/// 每行就是一条边、每列是标量。缺 `inside_count` / `center_dist` 的老边这两格是 `NULL`。
/// 后代用 `inst_relate.anc`（「自身 → 顶层」的祖先链）走 `idx_inst_relate_anc`、取行上的 `in`（来源构件）；
/// 不用 `pe_owner`——平表化库里那张表是空的。不许再加 `anc[1] = N`：那只留直接子层，而 BRAN 自己
/// 没有 `inst_relate` 行，选 PIPE 就一件都找不到。
fn edges_sql(pe_key: &str, refno_u64: u64) -> String {
    format!(
        "LET $kids = (SELECT VALUE in FROM inst_relate WHERE anc CONTAINS {refno_u64}); \
         LET $targets = array::distinct(array::append($kids, {pe_key})); \
         SELECT in, room_num, inside_count, center_dist, relation, overlap_fraction, out \
         FROM array::flatten(($targets)<-room_relate) WHERE out.deleted != true;"
    )
}

/// 面板 → 房间的登记表查询（`room_panel_relate`：`in` 房间、`out` 面板）。
/// 按面板走图（`([..])<-room_panel_relate`），不写 `WHERE out IN [..]`：谓词拿不到边索引、整表扫；边表上
/// 只有 `(in, out)` 复合索引时，`IN [数组]` 还会静默回 0 行，每条归属的房间都成了空、也不报错。
fn panel_rooms_sql(panel_keys: &[String]) -> String {
    format!(
        "SELECT out, in FROM array::flatten(([{}])<-room_panel_relate);",
        panel_keys.join(", ")
    )
}

/// 从库上读一个构件的全部归属边（落盘形态）。`room` 留给 [`resolve_room`] 填。
async fn read_edges_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    refno: RefnoEnum,
) -> Result<Vec<Edge>> {
    use serde::Deserialize;

    // 标量三格先按 JSON 收、逐格校验：一格不对要能点名是哪条边，按强类型整批反序列化只会得到
    #[derive(Deserialize)]
    struct Row {
        r#in: RefnoEnum,
        #[serde(default)]
        room_num: Option<Value>,
        #[serde(default)]
        inside_count: Option<Value>,
        #[serde(default)]
        center_dist: Option<Value>,
        #[serde(default)]
        relation: Option<Value>,
        #[serde(default)]
        overlap_fraction: Option<Value>,
        out: RefnoEnum,
    }

    let sql = edges_sql(&refno.to_pe_key(), refno.refno().0);
    let mut response = db.query(&sql).await?.check()?;
    let rows: Vec<Row> = response
        .take(2)
        .with_context(|| format!("{} 的 room_relate 边读不出", refno.to_pe_key()))?;
    rows.into_iter()
        .map(|row| {
            let label = || {
                format!(
                    "room_relate {} -> {}",
                    row.r#in.to_pe_key(),
                    row.out.to_pe_key()
                )
            };
            Ok(Edge {
                panel: row.r#in.refno(),
                room: None,
                room_num: parse_room_num(row.room_num.as_ref()).with_context(label)?,
                inside_count: parse_inside_count(row.inside_count.as_ref()).with_context(label)?,
                center_dist: parse_center_dist(row.center_dist.as_ref()).with_context(label)?,
                relation: parse_relation(row.relation.as_ref()).with_context(label)?,
                overlap_fraction: parse_overlap_fraction(row.overlap_fraction.as_ref())
                    .with_context(label)?,
                holder: row.out.refno(),
            })
        })
        .collect()
}

/// 面板 → 它登记在的房间（落盘形态）。一块面板通常只属一间房，共用墙可能两边都登记，所以全留。
async fn read_panel_rooms_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    panels: &[RefU64],
) -> Result<HashMap<u64, Vec<RefU64>>> {
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Row {
        out: RefnoEnum,
        r#in: RefnoEnum,
    }

    let mut out: HashMap<u64, Vec<RefU64>> = HashMap::new();
    if panels.is_empty() {
        return Ok(out);
    }
    let keys: Vec<String> = panels.iter().map(|panel| panel.to_pe_key()).collect();
    let mut response = db.query(panel_rooms_sql(&keys)).await?.check()?;
    let rows: Vec<Row> = response.take(0).context("room_panel_relate 行解析不了")?;
    for row in rows {
        let room = row.r#in.refno();
        let rooms = out.entry(row.out.refno().0).or_default();
        if !rooms.contains(&room) {
            rooms.push(room);
        }
    }
    Ok(out)
}

/// 落盘形态的边：读边 → 按面板查房间 → 按房间归并。
async fn durable_edges(refno: RefnoEnum, room_nums: &HashMap<u64, String>, skip:&std::collections::BTreeSet<String>) -> Result<Vec<Edge>> {
    let db: &surrealdb::Surreal<surrealdb::engine::any::Any> = &aios_core::SUL_DB;
    let mut edges = read_edges_on(db, refno).await?;
    edges.retain(|e| !skip.contains(&e.holder.to_string()));
    if edges.is_empty() {
        return Ok(edges);
    }
    let mut panels: Vec<RefU64> = Vec::new();
    for edge in &edges {
        if !panels.contains(&edge.panel) {
            panels.push(edge.panel);
        }
    }
    let rooms_of_panel = read_panel_rooms_on(db, &panels).await?;
    for edge in &mut edges {
        let candidates = rooms_of_panel
            .get(&edge.panel.0)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        edge.room = resolve_room(candidates, &edge.room_num, room_nums);
    }
    Ok(merge_edges(refno.refno(), edges))
}

/// 落盘形态「算完没有」的判定（纯函数，spec 045 FR-006）：生成根凭证没覆盖当前生成源版本、或所在库
fn settled_for_root(
    dbnum: Option<u32>,
    credential: Result<bool, String>,
    owed: Option<Vec<u32>>,
) -> Settled {
    if credential == Ok(false) {
        return Settled::no("所在生成单元还没按最新数据生成，或生成失败待重试");
    }
    if let (Some(owed), Some(dbnum)) = (&owed, dbnum)
        && owed.contains(&dbnum)
    {
        return Settled::no(format!("所在库 {dbnum} 欠整库房间重算"));
    }
    if let Err(error) = credential {
        return Settled::unknown(format!("所在生成单元的生成凭证读不到：{error}"));
    }
    match (owed, dbnum) {
        (None, _) => Settled::unknown("房间欠账评估不出来（读水位超时或出错）"),
        (Some(_), None) => Settled::unknown("所在库号答不出，判不了是否欠房间重算"),
        (Some(_), Some(_)) => Settled::yes(),
    }
}

/// 几个生成根的 `settled` 合成一份：有一根确定没算完就是 `false`；否则有一根判不了就是 `null`；
fn settled_over_roots(
    roots: Vec<(String, Option<u32>, Result<bool, String>)>,
    owed: Option<Vec<u32>>,
) -> Settled {
    if roots.is_empty() {
        return Settled::unknown(NO_GENERATION_ROOT);
    }
    let named = roots.len() > 1;
    let mut unknown: Option<Settled> = None;
    for (root, dbnum, credential) in roots {
        let mut one = settled_for_root(dbnum, credential, owed.clone());
        if named {
            one.reason = one
                .reason
                .map(|reason| format!("生成单元 {root}：{reason}"));
        }
        match one.value {
            Some(false) => return one,
            None => {
                unknown.get_or_insert(one);
            }
            Some(true) => {}
        }
    }
    unknown.unwrap_or_else(Settled::yes)
}

/// 落盘形态的 `settled`：解子树里的全部生成根（读树源的 OWNER 链与成员，不读 `pe`；构件在某个生成根
async fn durable_settled(refno: RefnoEnum, tree: Arc<DirectTreeService>) -> Result<Settled> {
    let unit_types = aios_database::model_domain::generation_root::configured_delivery_unit_types();
    let found = tokio::task::spawn_blocking(move || -> Result<Vec<(String, Option<u32>)>> {
        Ok(tree
            .generation_roots_in_subtree(refno.refno(), &unit_types)?
            .into_iter()
            .map(|found| (found.root.to_pdms_str(), tree.dbnum_of(found.root.refno())))
            .collect())
    })
    .await
    .context("生成根判定任务中断")?;
    let roots = match found {
        Ok(roots) => roots,
        Err(error) if super::is_missing_element(&error) => return Err(error),
        Err(error) => {
            return Ok(Settled::unknown(format!("所在生成单元判不了：{error:#}")));
        }
    };
    let keys: Vec<String> = roots.iter().map(|(key, _)| key.clone()).collect();
    let (current, owed) = tokio::join!(
        aios_database::model::coverage::generation_roots_cache_current(&keys),
        aios_database::room::recompute::owed_dbnums_in_scope(),
    );
    let current = current.map_err(|error| format!("{error:#}"));
    let roots = roots
        .into_iter()
        .map(|(key, dbnum)| {
            let credential = current
                .as_ref()
                .map(|covered| covered.contains(&key))
                .map_err(Clone::clone);
            (key, dbnum, credential)
        })
        .collect();
    Ok(settled_over_roots(roots, owed))
}

/// 读透应答的 `memberships` → 边。一条解不出就整次失败并点名那条；没带 `holder` 的老应答当作自身边。
fn edges_from_read_through_reply(self_refno: RefU64, reply: &Value) -> Result<Vec<Edge>> {
    let items = reply
        .get("memberships")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("读透房间归属应答没有 memberships 数组"))?;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let label = || format!("读透房间归属 memberships[{index}] = {item}");
            let field = |name: &str| item.get(name).filter(|value| !value.is_null());
            let refno_field = |name: &str| -> Result<Option<RefU64>> {
                match field(name) {
                    None => Ok(None),
                    Some(value) => value
                        .as_str()
                        .and_then(parse_refno)
                        .map(Some)
                        .ok_or_else(|| anyhow!("{name} 解析不了：{value}")),
                }
            };
            let panel = refno_field("panel_refno")
                .and_then(|panel| panel.ok_or_else(|| anyhow!("没有 panel_refno")))
                .with_context(label)?;
            Ok(Edge {
                panel,
                room: refno_field("room_refno").with_context(label)?,
                room_num: parse_room_num(field("room_num")).with_context(label)?,
                inside_count: parse_inside_count(field("inside_count")).with_context(label)?,
                center_dist: parse_center_dist(field("center_dist")).with_context(label)?,
                relation: parse_relation(field("relation")).with_context(label)?,
                overlap_fraction: parse_overlap_fraction(field("overlap_fraction")).with_context(label)?,
                holder: refno_field("holder")
                    .with_context(label)?
                    .unwrap_or(self_refno),
            })
        })
        .collect()
}

/// 读透应答 → 归并后的边 + `settled`：`computed` 算完（当场现算且经 `require_stable` 核过）；
fn read_through_reply_answer(self_refno: RefU64, reply: &Value) -> Result<(Vec<Edge>, Settled)> {
    match reply.get("calculation_status").and_then(Value::as_str) {
        Some("computed") => Ok((
            merge_edges(
                self_refno,
                edges_from_read_through_reply(self_refno, reply)?,
            ),
            Settled::yes(),
        )),
        Some("not_computed") => Ok((Vec::new(), Settled::unknown(NO_GENERATION_ROOT))),
        other => bail!("读透房间归属应答的 calculation_status 认不出：{other:?}"),
    }
}

/// 读透形态（内存库）：库里不落 `room_relate` 边，归属由常驻房间模型现算。
/// 走 `room::read_through::lookup_with_members`（`e3d.room.lookup` 的同一条流水线，口径放宽到全部后代，
/// 子树里的生成根逐个算）。房间模型正在按新数据更新（`RoomNotReady`）不是错误，是 `settled: false`。
async fn read_through_answer(
    refno: RefnoEnum,
    tree: Arc<DirectTreeService>,
) -> Result<(Vec<Edge>, Settled)> {
    use aios_database::room::read_through::{RoomNotReady, lookup_with_members};
    match lookup_with_members(refno, tree).await {
        Ok(reply) => read_through_reply_answer(refno.refno(), &reply),
        Err(error) if error.is::<RoomNotReady>() => Ok((
            Vec::new(),
            Settled::no(format!("房间归属正在按新数据更新：{error:#}")),
        )),
        Err(error) => Err(error),
    }
}

/// 房间 → 名字，与 `/spatial/rooms` 的 `name` 同源（树服务的 `name_of`，两种形态都有）。读不出名字的房间
/// 不在表里，它的 `room_code` 就是 `null`。
async fn room_names(tree: Arc<DirectTreeService>, edges: &[Edge]) -> Result<HashMap<u64, String>> {
    let mut rooms: Vec<RefU64> = Vec::new();
    for room in edges.iter().filter_map(|edge| edge.room) {
        if !rooms.contains(&room) {
            rooms.push(room);
        }
    }
    if rooms.is_empty() {
        return Ok(HashMap::new());
    }
    tokio::task::spawn_blocking(move || {
        rooms
            .into_iter()
            .filter_map(|room| tree.name_of(room).map(|name| (room.0, name)))
            .collect::<HashMap<u64, String>>()
    })
    .await
    .context("房间名读取任务中断")
}

fn membership_of(self_refno: RefU64, edge: Edge, names: &HashMap<u64, String>) -> RoomMembership {
    let room_code = edge
        .room
        .and_then(|room| names.get(&room.0))
        .and_then(|name| room_code_of(name, &edge.room_num));
    RoomMembership {
        room: edge.room.map(|room| room.to_string()),
        room_code,
        panel: edge.panel.to_string(),
        holder: Some(edge.holder.to_string()),assignment_status:None,
        inside_count: edge.inside_count,
        center_dist: edge.center_dist,
        relation: edge.relation,
        overlap_fraction: edge.overlap_fraction,
        via_member: edge.holder != self_refno,
        room_num: edge.room_num,
    }
}

/// 一个构件的完整答复。
/// 房间体制不是 `ready` / `degraded` 时不读边：`memberships` 为空、`settled` 为 `null`。错误只有层级容器
/// （[`ContainerScope`]，处理器映成 422 `container`）、构件不存在（由 [`super::ApiError::from_domain`] 分成 404）
pub async fn element_rooms(
    refno: RefnoEnum,
    tree: Arc<DirectTreeService>,
    read_through: bool,
    skip:&std::collections::BTreeSet<String>,
) -> Result<ElementRoomsReply> {
    let noun_tree = tree.clone();
    let noun = tokio::task::spawn_blocking(move || noun_tree.noun_of(refno.refno()))
        .await
        .context("构件类型读取任务中断")??;
    refuse_container(&noun)?;
    let RoomsAvailability {
        status,
        reason,
        model,
    } = rooms::rooms_availability();
    let mut reply = ElementRoomsReply {
        assignment:None,
        refno: refno.to_string(),
        caliber: CALIBER_SELF_AND_DESCENDANTS,
        source: if read_through {
            rooms::SOURCE_MEMORY
        } else {
            rooms::SOURCE_DURABLE
        },
        status,
        reason,
        settled: None,
        settled_reason: Some(ROOM_SYSTEM_NOT_READY.to_string()),
        memberships: Vec::new(),
    };
    let visibility = tree.dbnum_of(refno.refno())
        .map(aios_database::room::pending::visibility)
        .unwrap_or_else(aios_database::room::pending::global_visibility);
    let unsettled = |mut reply: ElementRoomsReply| {
        reply.memberships.clear();
        reply.settled = Some(false);
        reply.settled_reason = Some("room_reference_pending".to_string());
        reply
    };
    if !visibility.current() {
        return Ok(unsettled(reply));
    }
    let Some(model) = model else {
        return Ok(reply);
    };
    let (edges, settled) = if read_through {
        read_through_answer(refno, tree.clone()).await?
    } else {
        // 先判后读（FR-013）：凭证与整库房间对齐都在对应写入提交之后才记，先看到「算完」，之后读到的边就
        let settled = durable_settled(refno, tree.clone()).await?;
        let edges = durable_edges(refno, &room_nums_of(&model.map.rooms),skip).await?;
        (edges, settled)
    };
    let names = room_names(tree, &edges).await?;
    if !visibility.current() {
        return Ok(unsettled(reply));
    }
    reply.memberships = edges
        .into_iter()
        .map(|edge| membership_of(refno.refno(), edge, &names))
        .collect();
    reply.settled = settled.value;
    reply.settled_reason = settled.reason;
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn strength_cmp(a: (Option<u8>, Option<f32>), b: (Option<u8>, Option<f32>)) -> Ordering {
        let key = |(inside_count, center_dist)| aios_database::room::strength::RoomStrength {
            inside_count, center_dist, overlap_fraction: None,
        };
        key(a).strongest_first(key(b))
    }
    #[test]
    fn snapshot_rank_replay() {
        let Ok(path) = std::env::var("AIOS_ROOM_RANK_FIXTURE") else { return; };
        let cases: Vec<Value> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(!cases.is_empty());
        for case in &cases {
            let mut edges = case["edges"].as_array().unwrap().clone();
            for (i, e) in edges.iter_mut().enumerate() {
                e["holder"] = case["element"].clone();
                e["room_refno"] = serde_json::json!(format!("7000_{}", i + 1));
                e["panel_refno"] = serde_json::json!(format!("7100_{}", i + 1));
            }
            for _ in 0..2 {
                let reply = serde_json::json!({"calculation_status":"computed","memberships":edges});
                let (merged, _) = read_through_reply_answer(refno(1), &reply).unwrap();
                assert_eq!(merged[0].room_num, case["db_primary"], "{}",case["element"]);
                edges.reverse();
            }
        }
        println!("room rank replay {} cases, two orders", cases.len());
    }


    fn refno(n: u64) -> RefU64 {
        RefU64(n)
    }

    fn edge(
        panel: u64,
        room: Option<u64>,
        room_num: &str,
        strength: (Option<u8>, Option<f32>),
        holder: u64,
    ) -> Edge {
        Edge {
            panel: refno(panel),
            room: room.map(refno),
            room_num: room_num.to_string(),
            inside_count: strength.0,
            center_dist: strength.1,
            relation: None,
            overlap_fraction: None,
            holder: refno(holder),
        }
    }

    /// 体积比例是第一键：比例大的胜过 `inside_count` 更大的；没有比例的排在有比例的后面。
    #[test]
    fn read_through_parser_retains_volume_and_order_while_merging() {
        let mut edges = vec![
            serde_json::json!({"room_refno":"7000_5","panel_refno":"7000_1","holder":"8000_1","room_num":"R101","inside_count":8,"center_dist":1,"overlap_fraction":0.2}),
            serde_json::json!({"room_refno":"7000_6","panel_refno":"7000_2","holder":"8000_2","room_num":"R102","inside_count":3,"center_dist":2,"overlap_fraction":0.7,"relation":"intersecting"}),
        ];
        for _ in 0..2 {
            let reply=serde_json::json!({"calculation_status":"computed","memberships":edges});
            let (ordered,_)=read_through_reply_answer(refno(1),&reply).unwrap();
            assert_eq!(ordered[0].room_num,"R102");
            assert_eq!(ordered[0].relation.as_deref(),Some("intersecting"));
            assert_eq!(ordered[0].overlap_fraction,Some(0.7));
            edges.reverse();
        }
    }

    #[test]
    fn overlap_fraction_orders_before_inside_count() {
        let with = |panel: u64, room: u64, num: &str, inside: u8, fraction: Option<f64>| Edge {
            overlap_fraction: fraction,
            ..edge(panel, Some(room), num, (Some(inside), Some(1.0)), 9)
        };
        let merged = merge_edges(
            refno(9),
            vec![
                with(1, 101, "R1", 8, Some(0.2)),
                with(2, 102, "R2", 3, Some(0.7)),
                with(3, 103, "R3", 8, None),
            ],
        );
        let order = merged.iter().map(|e| e.room_num.as_str()).collect::<Vec<_>>();
        assert_eq!(order, ["R2", "R1", "R3"]);
        assert!(parse_overlap_fraction(Some(&serde_json::json!(1.5))).is_err());
        assert_eq!(parse_overlap_fraction(Some(&serde_json::json!(0.5))).unwrap(), Some(0.5));
        assert_eq!(parse_relation(Some(&serde_json::json!("intersecting"))).unwrap().as_deref(), Some("intersecting"));
    }

    #[test]
    fn room_code_follows_fn_room_code_shape() {
        assert_eq!(
            room_code_of("/1RX-RM03-R301", "R301"),
            Some("1RX-R301".to_string())
        );
        // 5 位房号去掉第 2 个字符。
        assert_eq!(
            room_code_of("/1RX-RM03-RM301", "RM301"),
            Some("1RX-R301".to_string())
        );
        assert_eq!(room_code_of("/1RX-RM03-R30", "R30"), None);
        assert_eq!(room_code_of("/", "R301"), None);
        assert_eq!(room_code_of("/-RM03", "R301"), None);
    }

    #[test]
    fn strength_ordering_matches_adr010() {
        assert!(strength_cmp((Some(8), Some(9.0)), (Some(7), Some(0.1))).is_lt());
        assert!(strength_cmp((Some(6), Some(1.0)), (Some(6), Some(2.0))).is_lt());
        assert_eq!(strength_cmp((Some(6), Some(1.0)), (Some(6), Some(1.0))), Ordering::Equal);
    }

    #[test]
    fn missing_strength_stays_null_and_sorts_weakest() {
        assert!(strength_cmp((None, None), (Some(0), Some(99.0))).is_gt());
        assert!(strength_cmp((Some(3), None), (Some(3), Some(5.0))).is_gt());
        let this = refno(1);
        let merged = merge_edges(
            this,
            vec![
                edge(12, Some(5), "R301", (Some(3), None), 1),
                edge(13, Some(6), "R302", (Some(3), Some(5.0)), 1),
            ],
        );
        let shape: Vec<(&str, Option<u8>, Option<f32>)> = merged
            .iter()
            .map(|e| (e.room_num.as_str(), e.inside_count, e.center_dist))
            .collect();
        assert_eq!(
            shape,
            vec![("R302", Some(3), Some(5.0)), ("R301", Some(3), None)]
        );
        let row = membership_of(this, merged[1].clone(), &HashMap::new());
        assert_eq!((row.inside_count, row.center_dist), (Some(3), None));
    }

    #[test]
    fn unparsable_scalars_are_rejected_not_defaulted() {
        use serde_json::json;
        assert_eq!(parse_inside_count(None).unwrap(), None);
        assert_eq!(parse_inside_count(Some(&Value::Null)).unwrap(), None);
        assert_eq!(parse_inside_count(Some(&json!(8))).unwrap(), Some(8));
        assert!(parse_inside_count(Some(&json!(9))).is_err());
        assert!(parse_inside_count(Some(&json!(-1))).is_err());
        assert!(parse_inside_count(Some(&json!("eight"))).is_err());
        assert_eq!(parse_center_dist(Some(&json!(2.5))).unwrap(), Some(2.5));
        assert!(parse_center_dist(Some(&json!("far"))).is_err());
        assert_eq!(parse_room_num(Some(&json!("R301"))).unwrap(), "R301");
        assert!(parse_room_num(None).is_err());
        assert!(parse_room_num(Some(&json!(301))).is_err());
    }

    /// 边 SQL 的形状钉：**不许**退回 `SELECT VALUE <-room_relate FROM <数组>`（缺 `pe` 记录就一行不出），也不许
    #[test]
    fn edge_sql_uses_explicit_columns_not_whole_edge_projection() {
        let sql = edges_sql("pe:1_2", 4294967298);
        assert!(
            sql.contains(
                "SELECT in, room_num, inside_count, center_dist, relation, overlap_fraction, out \
                 FROM array::flatten(($targets)<-room_relate) WHERE out.deleted != true;"
            ),
            "{sql}"
        );
        assert!(!sql.contains("SELECT VALUE <-room_relate"), "{sql}");
        assert!(!sql.contains("SELECT VALUE ->room_relate"), "{sql}");
        // 后代走 inst_relate.anc（用得上 idx_inst_relate_anc），不走空的 pe_owner；不许再收窄到
        // anc[1]（只剩直接子层，选 PIPE 一件都找不到）。
        assert!(
            sql.contains(
                "LET $kids = (SELECT VALUE in FROM inst_relate WHERE anc CONTAINS 4294967298);"
            ),
            "{sql}"
        );
        assert!(!sql.contains("anc[1]"), "{sql}");
        assert!(
            sql.contains("array::distinct(array::append($kids, pe:1_2))"),
            "{sql}"
        );
        assert!(!sql.contains("pe_owner"), "{sql}");
    }

    /// 面板 → 房间的形状钉：按面板走图，不许退回 `WHERE out IN [..]`（见 [`panel_rooms_sql`]）。
    #[test]
    fn panel_rooms_sql_walks_the_graph_instead_of_filtering_the_registry() {
        let sql = panel_rooms_sql(&["pe:1_10".to_string(), "pe:1_11".to_string()]);
        assert_eq!(
            sql,
            "SELECT out, in FROM array::flatten(([pe:1_10, pe:1_11])<-room_panel_relate);"
        );
        assert!(!sql.contains("WHERE"), "{sql}");
    }

    #[test]
    fn same_room_keeps_the_strongest_edge() {
        let this = refno(1);
        let rows = vec![
            edge(12, Some(5), "R301", (Some(8), Some(2.0)), 11),
            edge(13, Some(5), "R301", (Some(8), Some(1.0)), 1),
        ];
        let merged = merge_edges(this, rows);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].panel, refno(13));
        assert!(!membership_of(this, merged[0].clone(), &HashMap::new()).via_member);
    }

    #[test]
    fn equal_strength_keeps_the_elements_own_edge() {
        let this = refno(1);
        let rows = vec![
            edge(12, Some(5), "R301", (Some(8), Some(1.0)), 11),
            edge(13, Some(5), "R301", (Some(8), Some(1.0)), 1),
        ];
        let merged = merge_edges(this, rows);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].holder, this);
    }

    #[test]
    fn only_child_edges_mark_via_member() {
        let this = refno(1);
        let merged = merge_edges(this, vec![edge(13, Some(5), "R302", (Some(3), Some(4.0)), 2)]);
        assert!(membership_of(this, merged[0].clone(), &HashMap::new()).via_member);
    }

    #[test]
    fn memberships_are_sorted_by_strength_then_room_num() {
        let this = refno(1);
        let rows = vec![
            edge(12, Some(6), "R302", (Some(3), Some(4.0)), 1),
            edge(13, Some(5), "R301", (Some(8), Some(9.0)), 1),
        ];
        let merged = merge_edges(this, rows);
        assert_eq!(merged[0].room_num, "R301");
        assert_eq!(merged[1].room_num, "R302");
    }

    /// 同房号的两间房各给一行：按房号归并的旧写法只留下一间（AMS 有 6 个房号被两间房共用）。
    #[test]
    fn merge_keeps_two_rooms_sharing_a_room_num() {
        let this = refno(1);
        let rows = vec![
            edge(12, Some(5), "R301", (Some(8), Some(1.0)), 1),
            edge(22, Some(6), "R301", (Some(2), Some(3.0)), 1),
            edge(32, None, "R301", (Some(1), Some(5.0)), 1),
        ];
        let merged = merge_edges(this, rows);
        let rooms: Vec<Option<RefU64>> = merged.iter().map(|e| e.room).collect();
        assert_eq!(rooms, vec![Some(refno(5)), Some(refno(6)), None]);
    }

    #[test]
    fn shared_wall_panel_picks_room_by_room_num() {
        let room_nums: HashMap<u64, String> =
            HashMap::from([(5, "R301".to_string()), (6, "R302".to_string())]);
        assert_eq!(
            resolve_room(&[refno(5)], "R999", &room_nums),
            Some(refno(5))
        );
        assert_eq!(
            resolve_room(&[refno(5), refno(6)], "R302", &room_nums),
            Some(refno(6))
        );
        assert_eq!(
            resolve_room(&[refno(5), refno(6)], "R303", &room_nums),
            None
        );
        assert_eq!(
            resolve_room(&[refno(5), refno(7)], "R301", &HashMap::new()),
            None
        );
        assert_eq!(resolve_room(&[], "R301", &room_nums), None);
    }

    #[test]
    fn settled_follows_credential_and_room_debt() {
        assert_eq!(settled_for_root(Some(7), Ok(true), Some(vec![])), Settled::yes());
        assert_eq!(settled_for_root(Some(7), Ok(true), Some(vec![8])), Settled::yes());
        assert_eq!(settled_for_root(Some(7), Ok(false), Some(vec![])).value, Some(false));
        let owed = settled_for_root(Some(7), Ok(true), Some(vec![7]));
        assert_eq!(owed.value, Some(false));
        assert!(owed.reason.unwrap().contains('7'));
        assert_eq!(
            settled_for_root(Some(7), Err("io".into()), Some(vec![7])).value,
            Some(false)
        );
        assert_eq!(
            settled_for_root(Some(7), Ok(false), None).value,
            Some(false)
        );
        for unknown in [
            settled_for_root(Some(7), Err("io".into()), Some(vec![])),
            settled_for_root(Some(7), Ok(true), None),
            settled_for_root(None, Ok(true), Some(vec![7])),
        ] {
            assert_eq!(unknown.value, None, "{unknown:?}");
            assert!(unknown.reason.is_some(), "{unknown:?}");
        }
    }

    #[test]
    fn settled_over_roots_needs_every_root() {
        let root = |key: &str, credential: Result<bool, String>| (key.to_string(), Some(7), credential);
        assert_eq!(
            settled_over_roots(
                vec![root("24383/70000", Ok(true)), root("24383/70010", Ok(true))],
                Some(vec![]),
            ),
            Settled::yes()
        );
        let pending = settled_over_roots(
            vec![
                root("24383/70000", Ok(true)),
                root("24383/70010", Ok(false)),
            ],
            Some(vec![]),
        );
        assert_eq!(pending.value, Some(false));
        assert!(
            pending.reason.as_deref().unwrap().contains("24383/70010"),
            "{pending:?}"
        );
        assert_eq!(
            settled_over_roots(
                vec![
                    root("24383/70000", Err("io".into())),
                    root("24383/70010", Ok(false)),
                ],
                Some(vec![]),
            )
            .value,
            Some(false)
        );
        let unknown = settled_over_roots(
            vec![
                root("24383/70000", Ok(true)),
                root("24383/70010", Err("io".into())),
            ],
            Some(vec![]),
        );
        assert_eq!(unknown.value, None);
        assert!(
            unknown.reason.as_deref().unwrap().contains("24383/70010"),
            "{unknown:?}"
        );
        assert_eq!(
            settled_over_roots(vec![root("24383/70000", Ok(false))], Some(vec![])),
            settled_for_root(Some(7), Ok(false), Some(vec![]))
        );
        assert_eq!(
            settled_over_roots(Vec::new(), Some(vec![])),
            Settled::unknown(NO_GENERATION_ROOT)
        );
    }

    #[test]
    fn hierarchy_containers_are_refused_with_the_container_code() {
        for noun in ["SITE", "zone", " WORL "] {
            let error = refuse_container(noun).expect_err(noun);
            let scope = error
                .downcast_ref::<ContainerScope>()
                .expect("ContainerScope");
            assert_eq!(scope.noun, noun.trim().to_ascii_uppercase());
            assert!(format!("{error:#}").contains("按房间查看"), "{error:#}");
        }
        for noun in ["PIPE", "BRAN", "EQUI", "HVAC"] {
            assert!(refuse_container(noun).is_ok(), "{noun}");
        }
        let handlers = crate::handlers::handlers_source();
        let start = handlers
            .find("pub async fn element_rooms(")
            .expect("element_rooms 处理器");
        let rest = &handlers[start..];
        let body = &rest[..rest.find("\n}\n").expect("处理器结尾")];
        assert!(body.contains("ContainerScope"), "{body}");
        assert!(body.contains("ApiError::container("), "{body}");
    }

    #[test]
    fn reply_serializes_settled_null_and_omits_empty_reasons() {
        let reply = ElementRoomsReply {
            assignment:None,
            refno: "24383_70000".into(),
            caliber: CALIBER_SELF_AND_DESCENDANTS,
            source: rooms::SOURCE_DURABLE,
            status: rooms::STATUS_READY,
            reason: None,
            settled: None,
            settled_reason: Some(NO_GENERATION_ROOT.to_string()),
            memberships: vec![RoomMembership {
                holder:None,assignment_status:None,
                room: None,
                room_num: "R3".into(),
                room_code: None,
                panel: "24383_12".into(),
                inside_count: None,
                center_dist: None,
                relation: None,
                overlap_fraction: None,
                via_member: true,
            }],
        };
        let json = serde_json::to_value(&reply).unwrap();
        assert_eq!(json["caliber"], "self_and_descendants");
        assert!(json.get("settled").is_some_and(Value::is_null), "{json}");
        assert!(json.get("reason").is_none(), "{json}");
        assert_eq!(json["settled_reason"], NO_GENERATION_ROOT);
        let row = &json["memberships"][0];
        for key in ["room", "room_code", "inside_count", "center_dist", "relation", "overlap_fraction"] {
            assert!(row.get(key).is_some_and(Value::is_null), "{key}: {row}");
        }
        let settled = ElementRoomsReply {
            settled: Some(true),
            settled_reason: None,
            ..reply
        };
        let json = serde_json::to_value(&settled).unwrap();
        assert_eq!(json["settled"], true);
        assert!(json.get("settled_reason").is_none(), "{json}");
    }

    /// 房间体制没就绪是 200 + `status`（与 `/spatial/rooms` 同一处折出），不是 409。
    #[test]
    fn handler_answers_room_status_in_200_not_409() {
        let handlers = crate::handlers::handlers_source();
        let start = handlers
            .find("pub async fn element_rooms(")
            .expect("element_rooms 处理器");
        let rest = &handlers[start..];
        let body = &rest[..rest.find("\n}\n").expect("处理器结尾")];
        assert!(!body.contains("StatusCode::CONFLICT"), "{body}");
        assert!(!body.contains("room_membership()"), "{body}");
        assert!(
            body.contains("room_membership_api::element_rooms("),
            "{body}"
        );
        assert!(!handlers.contains("fn room_membership_error("));

        let this = include_str!("room_membership_api.rs");
        let production = this.split("#[cfg(test)]").next().unwrap();
        assert!(production.contains("rooms::rooms_availability()"));
    }

    #[test]
    fn durable_settled_is_judged_before_edges_are_read() {
        let this = include_str!("room_membership_api.rs");
        let production = this.split("#[cfg(test)]").next().unwrap();
        let start = production
            .find("pub async fn element_rooms(")
            .expect("element_rooms");
        let rest = &production[start..];
        let body = &rest[..rest.find("\n}\n").expect("element_rooms 结尾")];
        assert!(!body.contains("join!"), "{body}");
        let settled = body.find("durable_settled(").expect("durable_settled");
        let edges = body.find("durable_edges(").expect("durable_edges");
        assert!(settled < edges, "{body}");
    }

    async fn mem_db() -> surrealdb::Surreal<surrealdb::engine::any::Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem:// 需要 kv-mem feature");
        db.use_ns("rooms").use_db("element").await.unwrap();
        db
    }

    /// 一行 `inst_relate`：`anc` 是「自身 → 顶层」，`owners` 从父往上写，最后补上 PIPE `24383/69999`。
    fn inst_row(element: &str, owners: &[&str]) -> String {
        let packed = |raw: &str| RefU64::from_str(raw).unwrap().0;
        let key = element.replace('/', "_");
        let anc: Vec<String> = std::iter::once(element)
            .chain(owners.iter().copied())
            .chain(["24383/69999"])
            .map(|raw| packed(raw).to_string())
            .collect();
        format!(
            "{{ id: type::thing('inst_relate', '{key}'), in: type::thing('pe', '{key}'), \
             out: type::thing('inst_info', '{key}'), anc: [{}] }}",
            anc.join(", "),
        )
    }

    /// 落盘形态的边查询在 fork 上真跑一遍，行按生成器写库的形状造（`inst_relate` 的 `in` / `anc`、
    /// `room_relate:{panel}_{element}`）。复制粘贴出来的短支管：BRAN 自己没有直段边，只有一个阀门
    /// 问 BRAN：四间房都要从后代拿到，隔壁分支的边不混进来。问 PIPE：BRAN 自己没有 `inst_relate` 行，
    #[tokio::test]
    async fn durable_edges_reach_every_room_of_descendants() {
        let db = mem_db().await;
        let sql = format!(
            "INSERT RELATION INTO inst_relate [{}, {}, {}, {}] RETURN NONE; \
             INSERT RELATION INTO room_relate [ \
             {{ id: room_relate:24383_10_24383_70001, in: pe:24383_10, out: pe:24383_70001, \
                room_num: 'R1', inside_count: 8, center_dist: 0.5 }}, \
             {{ id: room_relate:24383_11_24383_70001, in: pe:24383_11, out: pe:24383_70001, \
                room_num: 'R2', inside_count: 2, center_dist: 3.0 }}, \
             {{ id: room_relate:24383_14_24383_70003, in: pe:24383_14, out: pe:24383_70003, \
                room_num: 'R4', inside_count: 4, center_dist: 1.5 }}, \
             {{ id: room_relate:24383_10_24383_70002, in: pe:24383_10, out: pe:24383_70002, \
                room_num: 'R1', inside_count: 8, center_dist: 0.7 }}, \
             {{ id: room_relate:24383_12_24383_70002, in: pe:24383_12, out: pe:24383_70002, \
                room_num: 'R3' }}, \
             {{ id: room_relate:24383_13_24383_70011, in: pe:24383_13, out: pe:24383_70011, \
                room_num: 'R9', inside_count: 8, center_dist: 0.1 }} \
             ] RETURN NONE;",
            inst_row("24383/70001", &["24383/70000"]),
            inst_row("24383/70003", &["24383/70001", "24383/70000"]),
            inst_row("24383/70002", &["24383/70000"]),
            inst_row("24383/70011", &["24383/70010"]),
        );
        db.query(sql).await.unwrap().check().unwrap();

        let bran = RefU64::from_str("24383/70000").unwrap();
        let edges = read_edges_on(&db, RefnoEnum::from(bran)).await.unwrap();
        assert_eq!(edges.len(), 5, "{edges:?}");
        assert!(edges.iter().all(|edge| edge.holder != bran), "{edges:?}");
        let legacy = edges.iter().find(|edge| edge.room_num == "R3").expect("老边");
        assert_eq!((legacy.inside_count, legacy.center_dist), (None, None));

        let merged = merge_edges(bran, edges);
        let shape: Vec<(&str, Option<u8>, Option<f32>, bool)> = merged
            .iter()
            .map(|e| {
                (
                    e.room_num.as_str(),
                    e.inside_count,
                    e.center_dist,
                    e.holder != bran,
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                ("R1", Some(8), Some(0.5), true),
                ("R4", Some(4), Some(1.5), true),
                ("R2", Some(2), Some(3.0), true),
                ("R3", None, None, true),
            ]
        );

        let pipe = RefU64::from_str("24383/69999").unwrap();
        let edges = read_edges_on(&db, RefnoEnum::from(pipe)).await.unwrap();
        assert_eq!(edges.len(), 6, "{edges:?}");
        let rooms: Vec<String> = merge_edges(pipe, edges)
            .into_iter()
            .map(|e| e.room_num)
            .collect();
        assert_eq!(rooms, vec!["R9", "R1", "R4", "R2", "R3"]);
    }

    #[tokio::test]
    async fn unparsable_edge_row_fails_whole_request() {
        let db = mem_db().await;
        let sql = format!(
            "INSERT RELATION INTO inst_relate [{}] RETURN NONE; \
             INSERT RELATION INTO room_relate [ \
             {{ id: room_relate:24383_10_24383_70001, in: pe:24383_10, out: pe:24383_70001, \
                room_num: 'R1', inside_count: 8, center_dist: 0.5 }}, \
             {{ id: room_relate:24383_11_24383_70001, in: pe:24383_11, out: pe:24383_70001, \
                room_num: 'R2', inside_count: 'eight', center_dist: 3.0 }} \
             ] RETURN NONE;",
            inst_row("24383/70001", &["24383/70000"]),
        );
        db.query(sql).await.unwrap().check().unwrap();

        let bran = RefnoEnum::from(RefU64::from_str("24383/70000").unwrap());
        let error = read_edges_on(&db, bran)
            .await
            .expect_err("坏行要让整次失败");
        let message = format!("{error:#}");
        assert!(message.contains("inside_count"), "{message}");
        assert!(message.contains("24383_11"), "{message}");
    }

    #[tokio::test]
    async fn panel_registry_keeps_every_room_of_a_shared_panel() {
        let db = mem_db().await;
        db.query(
            "INSERT RELATION INTO room_panel_relate [ \
             { id: room_panel_relate:24383_5_24383_10, in: pe:24383_5, out: pe:24383_10 }, \
             { id: room_panel_relate:24383_6_24383_10, in: pe:24383_6, out: pe:24383_10 }, \
             { id: room_panel_relate:24383_6_24383_11, in: pe:24383_6, out: pe:24383_11 } \
             ] RETURN NONE;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        let at = |raw: &str| RefU64::from_str(raw).unwrap();
        let panels = [at("24383/10"), at("24383/11"), at("24383/12")];
        let registry = read_panel_rooms_on(&db, &panels).await.unwrap();
        let mut shared: Vec<u64> = registry[&panels[0].0].iter().map(|room| room.0).collect();
        shared.sort_unstable();
        assert_eq!(shared, vec![at("24383/5").0, at("24383/6").0]);
        assert_eq!(registry[&panels[1].0], vec![at("24383/6")]);
        assert!(!registry.contains_key(&panels[2].0));
    }

    /// 读透形态的应答带 `holder`：后代的边记 `via_member`，同一间房只留最强一条，房间跟着面板走——
    #[test]
    fn read_through_reply_merges_descendants_like_durable() {
        let bran = RefU64::from_str("24383/70000").unwrap();
        let reply = serde_json::json!({ "calculation_status": "computed", "memberships": [
            { "room_refno": "24383_5", "panel_refno": "24383_10", "room_num": "R1",
              "inside_count": 8, "center_dist": 0.7, "holder": "24383_70002" },
            { "room_refno": "24383_5", "panel_refno": "24383_10", "room_num": "R1",
              "inside_count": 8, "center_dist": 0.5, "holder": "24383_70001" },
            { "room_refno": "24383_6", "panel_refno": "24383_11", "room_num": "R2",
              "inside_count": 2, "center_dist": 3.0, "holder": "24383_70000" },
        ]});
        let room = |raw: &str| Some(RefU64::from_str(raw).unwrap().to_string());
        let shape = |reply: &Value| {
            let (edges, settled) = read_through_reply_answer(bran, reply).unwrap();
            assert_eq!(settled, Settled::yes());
            edges
                .into_iter()
                .map(|e| membership_of(bran, e, &HashMap::new()))
                .map(|m| (m.room_num, m.center_dist, m.via_member, m.room))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            shape(&reply),
            vec![
                ("R1".to_string(), Some(0.5), true, room("24383_5")),
                ("R2".to_string(), Some(3.0), false, room("24383_6")),
            ]
        );
        let mut legacy = reply.clone();
        for item in legacy["memberships"].as_array_mut().unwrap() {
            item.as_object_mut().unwrap().remove("holder");
        }
        assert!(
            shape(&legacy)
                .iter()
                .all(|(_, _, via_member, _)| !via_member)
        );
    }

    #[test]
    fn read_through_without_root_is_unknown_and_odd_replies_fail() {
        let bran = RefU64::from_str("24383/70000").unwrap();
        let (edges, settled) = read_through_reply_answer(
            bran,
            &serde_json::json!({ "calculation_status": "not_computed", "memberships": [] }),
        )
        .unwrap();
        assert!(edges.is_empty());
        assert_eq!(settled, Settled::unknown(NO_GENERATION_ROOT));

        assert!(
            read_through_reply_answer(
                bran,
                &serde_json::json!({ "calculation_status": "stale", "memberships": [] }),
            )
            .is_err()
        );
        let error = read_through_reply_answer(
            bran,
            &serde_json::json!({ "calculation_status": "computed", "memberships": [
                { "room_refno": "24383_5", "panel_refno": "24383_10", "room_num": "R1",
                  "inside_count": 8, "center_dist": 0.5 },
                { "room_refno": "24383_6", "panel_refno": "24383_11",
                  "inside_count": 2, "center_dist": 3.0 },
            ]}),
        )
        .expect_err("缺房号要让整次失败");
        let message = format!("{error:#}");
        assert!(message.contains("memberships[1]"), "{message}");
    }
}
