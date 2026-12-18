//! Shared read-only query service used by MCP stdio and the HTTP API.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use aios_core::{RefU64, RefnoEnum, SUL_DB};
use parry3d::bounding_volume::Aabb;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::model_domain::generation_root::{
    configured_delivery_unit_types, resolve_live_element_generation_root,
};
use crate::model_domain::model_impact::{
    AttributeEffect, attribute_is_metadata_only, classify_attribute_effect,
    generation_reads_attribute, normalize_attribute_name, raw_dchc_code,
};
use crate::e3d_query::{
    E3dDriver, QueryField, parse_members, parse_owner_chain, parse_position, render_fields,
    render_owner_chain, scalar, section, validate_refno,
};

pub const QUERY_TOOL_NAMES: [&str; 11] = [
    "e3d.element.identity",
    "e3d.element.owner_chain",
    "e3d.element.attributes",
    "e3d.element.members",
    "e3d.element.transform",
    "e3d.geometry.parameters",
    "e3d.catalog.references",
    "e3d.room.lookup",
    "model.generation_root",
    "model.change_impact",
    "model.spatial.bounds",
];

static MODEL_DB: OnceCell<()> = OnceCell::const_new();

/// `e3d.room.lookup` 读到的一条归属边。
#[derive(Debug, Clone, Deserialize, PartialEq)]
struct RoomMembershipEdge {
    panel: String,
    room_num: String,
    inside_count: u8,
    center_dist: f32,
}

/// 一个构件挂在哪些面板上：直接读 `room_relate` 边（ADR-073 D1 / D4）。
/// 房间归属由生成路径逐根写成 `panel -> room_relate -> element` 边、与该根的模型行同事务落库，
/// 库上没有别的房间结果形态——结果目录 / 分片工件与旧结果表随房间流程退役，结果版本那一格
/// 随第三枚水位退（D2）。排序为主房间口径：`overlap_fraction` 降序（缺的排最后）→ `inside_count` 降序 →
/// `center_dist` 升序 → `room_num` 升序（ADR-010 §5 前加体积比例一键），多归属时首条即主房间。
/// 边按**边目标**读（`$pe<-room_relate`，计划 `Iterate Edges`；与 `fn::room_relate_of` 同一写法，GitHub #66）：
/// 此前按 `out = $pe` 过滤 `room_relate` 表，`out` 够不着 `unique_room_relate (in, out)` 的前缀，整表扫，夹具 15.7 万条边上
/// 点查一个构件 694 ms，边目标 0.4 ms。边目标不依赖 `pe` 属性行（图键挂在顶点 id 下，`RELATE` / `INSERT RELATION` 写边时就有），
/// 读透形态没有 `pe` 行也读得到；它依赖边是按关系写的——本仓两条写路（`room_model` 整间 / 逐根）都是 `INSERT RELATION`，
async fn read_room_memberships(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    member: &str,
) -> anyhow::Result<Vec<RoomMembershipEdge>> {
    let mut response = db
        .query(
            "LET $pe = type::thing('pe', $member);
            SELECT record::id(in) AS panel, room_num, inside_count ?? 0 AS inside_count, \
             center_dist ?? 0.0 AS center_dist, overlap_fraction ?? -1.0 AS overlap_fraction \
             FROM $pe<-room_relate \
             ORDER BY overlap_fraction DESC, inside_count DESC, center_dist ASC, room_num ASC;",
        )
        .bind(("member", member.to_owned()))
        .await?
        .check()?;
    Ok(response.take(1)?)
}

/// `e3d.room.lookup` 的 `calculation_status`：空 `memberships` 到底是「算过、不属于任何房间」
/// 还是「还没算」。就绪判据有两层，先问进程、再问库：
///    在进程里）——rocksdb 形态下冷重启后一条 ACK 都没有，而库里的边还在。
/// 2. **库上的整库对齐承诺**（ADR-073 D14）：`dbnum_watermark.model_room_generation` ——「这个库的
/// 的 `.mesh` 暂时读不出（→ g2）、期间 `/model/ensure` 按 g2 生成了这根、`.mesh` 恢复（→ g1）：库上 g1 == 常驻 g1，
/// （`model::db_adapter::align_room_acks_along_chain`），所以「ACK ≠ 常驻」在库上与常驻同代时只剩「盖章之后另一代写的」
/// 一种含义——第 2 层替不了它，回 `not_computed`，下一个任务的空段定向（`room::recompute::scope_for_task`）点名重算它。
fn room_calculation_status(
    memberships: usize,
    dbnum: u32,
    generation_root: Option<e3d_io::refno::RefNo>,
    library_room_generation: Option<&str>,
    room_bootstrap_status: Option<&str>,
) -> &'static str {
    use crate::room::resident::ResidentLifecycle;

    if !crate::options::room_membership() {
        return "disabled";
    }
    // `Degraded` 的模型照常算房间（ADR-073 D10）：缺几何的面板在保护集里、缺文件的库不在册，
    let generation = match crate::room::resident::lifecycle() {
        ResidentLifecycle::Ready { generation, .. }
        | ResidentLifecycle::Degraded { generation, .. } => generation,
        ResidentLifecycle::Loading { .. } => return "initializing",
        ResidentLifecycle::Blocked { .. }
        | ResidentLifecycle::Unsupported { .. }
        | ResidentLifecycle::Disabled { .. } => return "failed",
    };
    if crate::options::data_face().is_read_through() {
        match room_bootstrap_status.unwrap_or("idle") {
            "ready" => {}
            "idle" | "initializing" | "" => return "initializing",
            _ => return "failed",
        }
    }
    let Some(root) = generation_root else {
        return "not_computed";
    };
    let ack = crate::model::memory_store::ModelMemoryStore::global().publication_ack(
        crate::model::memory_store::ProjectionScope::Current,
        root,
    );
    let process_ack = match ack {
        None => ProcessAck::Missing,
        Some(ack)
            if ack.dbnum == dbnum
                && ack.room_membership
                && ack.room_generation.as_deref() == Some(generation.as_str()) =>
        {
            ProcessAck::Current
        }
        Some(_) => ProcessAck::Stale,
    };
    // 本进程试过这根、没成（ADR-079 账本里还悬着）：库上那一版边是上一版的，库级承诺也救不了它
    let chasing_here = crate::model_domain::model_root_ledger::entry(
        dbnum,
        crate::model_domain::generation_root::refno_from_e3d(root),
    )
    .is_some_and(|entry| !entry.is_settled());
    if !room_edges_ready(
        process_ack,
        chasing_here,
        library_room_alignment_is_current(library_room_generation),
    ) {
        return "not_computed";
    }
    if memberships == 0 {
        "ready_empty"
    } else {
        "ready_nonempty"
    }
}

/// 进程内这根的 ACK 对此刻常驻代号说什么（[`room_calculation_status`] 的第 1 层）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessAck {
    /// 本进程没有这根的 ACK（rocksdb 冷重启后的常态）：由库上那一层作答。
    Missing,
    /// 本进程完整发布过这根，且 ACK 的房间代号就是此刻常驻这一代：最强的一句话。
    Current,
    /// 本进程有这根的 ACK，房间代号却不是此刻常驻这一代（或发布时没算房间）：它的边是另一代算的，库上那一格替不了它
    /// 对齐到盖的那一代），下一个任务会点名重算它。
    Stale,
}

/// 两层判据合成的那一句（[`room_calculation_status`]）：本进程完整发布过这根（`Current`），或本进程没有它的 ACK
/// （`Missing`）而库上整库对齐这一层此刻成立、且本进程没有替这根欠着账；本进程替它记着另一代的 ACK（`Stale`）
fn room_edges_ready(ack: ProcessAck, chasing_here: bool, aligned_on_store: bool) -> bool {
    match ack {
        ProcessAck::Current => true,
        ProcessAck::Stale => false,
        ProcessAck::Missing => !chasing_here && aligned_on_store,
    }
}

pub use crate::room::resident::{library_room_alignment_is_current, resident_room_generation};
#[cfg(test)]
use crate::room::resident::room_alignment_current;

#[derive(Clone)]
pub struct QueryService {
    repo: PathBuf,
    driver: E3dDriver,
    direct_tree: crate::model_domain::direct_tree::DirectTreeProvider,
    increment: Arc<crate::runtime_exec::increment_host::IncrementHost>,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryResponse {
    pub tool: String,
    pub result: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryError {
    pub code: &'static str,
    pub message: String,
}

impl QueryError {
    fn new(code: &'static str, message: impl ToString) -> Self {
        Self {
            code,
            message: message.to_string(),
        }
    }

    fn invalid(message: impl ToString) -> Self {
        Self::new("INVALID_ARGUMENT", message)
    }
}

impl std::fmt::Display for QueryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for QueryError {}

#[derive(Deserialize)]
struct RefnoArgs {
    refno: String,
}

#[derive(Deserialize)]
struct BoundsArgs {
    refno: String,
    #[serde(default)]
    scope: BoundsScope,
}

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum BoundsScope {
    #[default]
    Exact,
    Subtree,
}

#[derive(Deserialize)]
struct AttributesArgs {
    refno: String,
    #[serde(default)]
    fields: Vec<String>,
}

#[derive(Deserialize)]
struct MembersArgs {
    refno: String,
    #[serde(default)]
    offset: usize,
    #[serde(default = "default_limit")]
    limit: usize,
}

#[derive(Deserialize)]
struct ImpactArgs {
    attribute: String,
}

fn default_limit() -> usize {
    200
}

impl QueryService {
    pub fn from_env(repo: &Path) -> anyhow::Result<Self> {
        let option = aios_core::get_db_option();
        Ok(Self {
            repo: repo.canonicalize()?,
            driver: E3dDriver::from_env(repo)?,
            direct_tree: crate::model_domain::direct_tree::DirectTreeProvider::new(
                option.project_name.clone(),
                option.mdb_name.clone(),
            ),
            increment: Arc::new(crate::runtime_exec::increment_host::IncrementHost::for_tests()),
        })
    }

    pub fn with_increment(
        mut self,
        increment: Arc<crate::runtime_exec::increment_host::IncrementHost>,
    ) -> Self {
        self.increment = increment;
        self
    }

    pub fn for_identity(repo: &Path, project: &str, mdb: &str) -> anyhow::Result<Self> {
        let mut service = Self::from_env(repo)?;
        // `project` is the model-service identity (for example `AvevaMarineSample`),
        // while the E3D TTY needs its short code (`AMS`). Keep the driver's existing
        // L3_E3D_PROJECT/default configuration and use identity only at the HTTP gate.
        service.driver.mdb = aios_core::helper::to_e3d_name(mdb.trim()).into_owned();
        service.direct_tree =
            crate::model_domain::direct_tree::DirectTreeProvider::new(project, mdb);
        Ok(service)
    }

    pub async fn execute(&self, tool: &str, arguments: Value) -> Result<QueryResponse, QueryError> {
        let tool = tool.trim().to_ascii_lowercase();
        let result = match tool.as_str() {
            "e3d.element.identity" => self.identity(decode(arguments)?).await?,
            "e3d.element.owner_chain" => self.owner_chain(decode(arguments)?).await?,
            "e3d.element.attributes" => self.attributes(decode(arguments)?).await?,
            "e3d.element.members" => self.members(decode(arguments)?).await?,
            "e3d.element.transform" => self.transform(decode(arguments)?).await?,
            "e3d.geometry.parameters" => self.geometry(decode(arguments)?).await?,
            "e3d.catalog.references" => self.catalog(decode(arguments)?).await?,
            "e3d.room.lookup" => self.room(decode(arguments)?).await?,
            "model.generation_root" => self.generation_root(decode(arguments)?).await?,
            "model.change_impact" => self.change_impact(decode(arguments)?)?,
            "model.spatial.bounds" => self.spatial_bounds(decode(arguments)?).await?,
            _ => return Err(QueryError::invalid(format!("unknown query tool {tool}"))),
        };
        Ok(QueryResponse { tool, result })
    }

    async fn raw_query(
        &self,
        label: &'static str,
        refno: &str,
        fields: Vec<QueryField>,
    ) -> Result<String, QueryError> {
        let source = render_fields(refno, &fields).map_err(invalid_error)?;
        let repo = self.repo.clone();
        let driver = self.driver.clone();
        let raw = tokio::task::spawn_blocking(move || driver.run_source(&repo, label, &source))
            .await
            .map_err(|error| QueryError::new("INTERNAL", error))?
            .map_err(e3d_error)?;
        if raw.contains("MCP-NOT-FOUND") {
            return Err(QueryError::new("NOT_FOUND", refno));
        }
        Ok(raw)
    }

    async fn owner_query(&self, refno: &str) -> Result<String, QueryError> {
        let source = render_owner_chain(refno).map_err(invalid_error)?;
        let repo = self.repo.clone();
        let driver = self.driver.clone();
        let raw =
            tokio::task::spawn_blocking(move || driver.run_source(&repo, "owner_chain", &source))
                .await
                .map_err(|error| QueryError::new("INTERNAL", error))?
                .map_err(e3d_error)?;
        if raw.contains("MCP-NOT-FOUND") {
            return Err(QueryError::new("NOT_FOUND", refno));
        }
        Ok(raw)
    }

    async fn ensure_model_db() -> Result<(), QueryError> {
        MODEL_DB
            .get_or_try_init(|| async {
                // The HTTP service initializes the shared SUL_DB before it
                // constructs QueryService. Probe that connection first so an
                // MCP/query binaries still fall through to normal init.
                // 独立那一条走 `attach_store_connected` 而不是裸 `init_surreal`：
                // 它按 `store_mode` 连——`rocksdb` 连配置指的那台；`mem` 连的只能是
                if SUL_DB.query("RETURN 1;").await.is_err() {
                    crate::attach_store_connected().await?;
                }
                Ok::<(), anyhow::Error>(())
            })
            .await
            .map_err(|error| QueryError::new("DB_UNAVAILABLE", error))?;
        Ok(())
    }

    /// 随模型水位推进的派生面发布状态三元组
    /// `(published_version, stale, publication_status)`。
    /// 读透形态（`data_face = read-through`，`store_mode = mem` 派生出的那一档）没有数据批次，
    /// 房间任务读实时行（`room::model::consumption_view`）。这时既没有「发布版本」也谈不上
    /// 「stale」——读透不承诺文件级发布语义，所以两格回 `null`、状态回 `unsupported`（审核 F-B）。
    /// ingest 形态（ADR-072 D4，publish 阶段退役）：**`published_version` = 该库的
    /// `model_sesno`**，读水位镜像、不问派生表。**`stale` = 该库有任务在飞**
    async fn published_derivation_status(
        dbnum: Option<u32>,
    ) -> Result<(Value, Value, &'static str), QueryError> {
        if crate::options::data_face().is_read_through() {
            return Ok((Value::Null, Value::Null, "unsupported"));
        }
        crate::spatial::state::ensure_spatial_ready()
            .map_err(|error| QueryError::new("UPDATING", error))?;
        let registry = crate::store_ops::task_registry::TaskRegistry::global();
        let (published_version, stale) = match dbnum {
            Some(dbnum) => {
                let model_sesno = crate::store_ops::dbnum_state::read(dbnum)
                    .await
                    .map_err(db_error)?
                    .map(|state| state.model_sesno);
                (
                    model_sesno.map_or(Value::Null, |sesno| json!(sesno)),
                    registry.has_running_data_batch_for(dbnum),
                )
            }
            None => (Value::Null, registry.has_running_data_batch()),
        };
        Ok((
            published_version,
            json!(stale),
            if stale { "updating" } else { "current" },
        ))
    }

    /// durable 侧「这个库的房间边整库对齐到哪一代」（ADR-073 D14）：水位行上的
    /// `model_room_generation`，由能替整库说话的任务（初始化 / 整库重排的 ModelOnly /
    /// 只在**落盘**形态下作数：进程内嵌 `mem://` 那一档活不过重启，库与水位行一起消失，这一格
    /// `model_room_generation` 自带证据链：整库重建先把它整表清 NONE、单库重算全过才回盖本代，
    /// 读不出来按「没有承诺」处理，不拿异常冒充就绪。
    async fn library_room_generation(dbnum: u32) -> Option<String> {
        if !crate::options::store_mode().is_durable() {
            return None;
        }
        match crate::store_ops::dbnum_state::read(dbnum).await {
            Ok(Some(state)) => state.model_room_generation,
            Ok(_) => None,
            Err(error) => {
                log::debug!(
                    "e3d.room.lookup: dbnum={dbnum} 读不出 durable 侧房间就绪承诺，按未计算处理: {error:#}"
                );
                None
            }
        }
    }

    /// 房间查询在总开关关闭时不能拿 `model_sesno` 冒充房间版本：模型水位此时只承诺
    async fn room_derivation_status(
        dbnum: u32,
    ) -> Result<(Value, Value, &'static str), QueryError> {
        if !crate::options::room_membership() {
            return Ok((Value::Null, Value::Null, "disabled"));
        }
        Self::room_derivation_status_with(dbnum, true).await
    }

    async fn room_derivation_status_with(
        dbnum: u32,
        room_membership: bool,
    ) -> Result<(Value, Value, &'static str), QueryError> {
        if !room_membership {
            return Ok((Value::Null, Value::Null, "disabled"));
        }
        Self::published_derivation_status(Some(dbnum)).await
    }

    async fn identity(&self, args: RefnoArgs) -> Result<Value, QueryError> {
        let refno = validate_refno(&args.refno).map_err(invalid_error)?;
        let raw = self
            .raw_query(
                "identity",
                &refno,
                vec![QueryField::Ce, QueryField::Type, QueryField::Name],
            )
            .await?;
        Ok(json!({
            "refno": refno,
            "ce": scalar(&raw, "CE"),
            "noun": scalar(&raw, "TYPE"),
            "name": scalar(&raw, "NAME"),
            "raw_output": raw,
        }))
    }

    async fn owner_chain(&self, args: RefnoArgs) -> Result<Value, QueryError> {
        let refno = validate_refno(&args.refno).map_err(invalid_error)?;
        let raw = self.owner_query(&refno).await?;
        let nodes = parse_owner_chain(&raw);
        if nodes.is_empty() {
            return Err(QueryError::new("NOT_FOUND", refno));
        }
        let truncated = raw.contains("MCP-OWNER-TRUNCATED");
        let complete = !truncated
            && nodes
                .last()
                .and_then(|node| node.noun.as_deref())
                .is_some_and(|noun| {
                    noun.eq_ignore_ascii_case("WORL") || noun.eq_ignore_ascii_case("WORLD")
                });
        if !complete && !truncated {
            return Err(QueryError::new(
                "CHAIN_INCOMPLETE",
                format!("owner chain stopped for {refno}"),
            ));
        }
        Ok(json!({
            "refno": refno,
            "nodes": nodes,
            "complete": complete,
            "truncated": truncated,
            "raw_output": raw,
        }))
    }

    async fn attributes(&self, mut args: AttributesArgs) -> Result<Value, QueryError> {
        if args.fields.is_empty() {
            args.fields = ["name", "type", "owner", "position"]
                .into_iter()
                .map(str::to_owned)
                .collect();
        }
        let mut fields = Vec::new();
        for field in &args.fields {
            fields.push(match field.to_ascii_lowercase().as_str() {
                "name" => QueryField::Name,
                "type" | "noun" => QueryField::Type,
                "owner" => QueryField::Owner,
                "position" => QueryField::Position,
                _ => {
                    return Err(QueryError::invalid(format!(
                        "unknown attribute field {field}"
                    )));
                }
            });
        }
        let refno = validate_refno(&args.refno).map_err(invalid_error)?;
        let raw = self.raw_query("attributes", &refno, fields).await?;
        let position = section(&raw, "POSITION")
            .map(|_| parse_position(&raw))
            .transpose()
            .map_err(|error| QueryError::new("PARSE_ERROR", error))?;
        let name = scalar(&raw, "NAME");
        let noun = scalar(&raw, "TYPE");
        let owner = scalar(&raw, "OWNER");
        let unsupported_fields = args
            .fields
            .iter()
            .filter(|field| match field.to_ascii_lowercase().as_str() {
                "name" => name.is_none(),
                "type" | "noun" => noun.is_none(),
                "owner" => owner.is_none(),
                "position" => position.is_none(),
                _ => false,
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "refno": refno,
            "name": name,
            "noun": noun,
            "owner": owner,
            "position_mm": position,
            "unsupported_fields": unsupported_fields,
            "raw_output": raw,
        }))
    }

    async fn members(&self, args: MembersArgs) -> Result<Value, QueryError> {
        validate_limit(args.limit)?;
        let refno = validate_refno(&args.refno).map_err(invalid_error)?;
        let raw = self
            .raw_query("members", &refno, vec![QueryField::Members])
            .await?;
        let rows = parse_members(&raw).map_err(|error| QueryError::new("PARSE_ERROR", error))?;
        let total = rows.len();
        let items = rows
            .into_iter()
            .skip(args.offset)
            .take(args.limit)
            .collect::<Vec<_>>();
        Ok(json!({
            "refno": refno,
            "items": items,
            "offset": args.offset,
            "limit": args.limit,
            "total": total,
            "truncated": args.offset.saturating_add(args.limit) < total,
        }))
    }

    async fn transform(&self, args: RefnoArgs) -> Result<Value, QueryError> {
        let refno = validate_refno(&args.refno).map_err(invalid_error)?;
        let raw = self
            .raw_query(
                "transform",
                &refno,
                vec![QueryField::Position, QueryField::Orientation],
            )
            .await?;
        let position =
            parse_position(&raw).map_err(|error| QueryError::new("PARSE_ERROR", error))?;
        let orientation = section(&raw, "ORIENTATION");
        Ok(json!({
            "refno": refno,
            "position_mm": position,
            "orientation": orientation,
            "unsupported_fields": if orientation.is_none() { vec!["orientation"] } else { Vec::<&str>::new() },
            "raw_output": raw,
        }))
    }

    async fn geometry(&self, args: RefnoArgs) -> Result<Value, QueryError> {
        let refno = validate_refno(&args.refno).map_err(invalid_error)?;
        let identity = self
            .raw_query("geometry_type", &refno, vec![QueryField::Type])
            .await?;
        let noun =
            scalar(&identity, "TYPE").ok_or_else(|| QueryError::new("NOT_FOUND", refno.clone()))?;
        let fields = match noun.to_ascii_uppercase().as_str() {
            "DAMP" => vec![QueryField::Desp],
            "NCYL" => vec![QueryField::Diameter, QueryField::Height],
            _ => {
                return Err(QueryError::new(
                    "ATTR_NOT_APPLICABLE",
                    format!("no geometry query matrix for {noun}"),
                ));
            }
        };
        let raw = self
            .raw_query("geometry_values", &refno, fields.clone())
            .await?;
        let mut values = serde_json::Map::new();
        let mut unsupported = Vec::new();
        for (key, field) in [
            ("desp", QueryField::Desp),
            ("diameter", QueryField::Diameter),
            ("height", QueryField::Height),
        ] {
            if !fields.contains(&field) {
                continue;
            }
            match scalar(&raw, field_key(field)) {
                Some(value) => {
                    values.insert(key.into(), Value::String(value));
                }
                None => unsupported.push(key),
            }
        }
        Ok(json!({
            "refno": refno,
            "noun": noun,
            "values": values,
            "unsupported_fields": unsupported,
            "raw_output": raw,
        }))
    }

    async fn catalog(&self, args: RefnoArgs) -> Result<Value, QueryError> {
        let refno = validate_refno(&args.refno).map_err(invalid_error)?;
        let raw = self
            .raw_query(
                "catalog",
                &refno,
                vec![QueryField::Spre, QueryField::Catr, QueryField::PartRef],
            )
            .await?;
        let references = [
            ("spec", scalar(&raw, "SPRE")),
            ("catalog", scalar(&raw, "CATR")),
            ("part", scalar(&raw, "PRTREF")),
        ];
        let values = references
            .iter()
            .filter_map(|(kind, value)| {
                value
                    .as_ref()
                    .map(|value| json!({ "kind": kind, "value": value }))
            })
            .collect::<Vec<_>>();
        let unsupported = references
            .iter()
            .filter_map(|(kind, value)| value.is_none().then_some(*kind))
            .collect::<Vec<_>>();
        Ok(json!({
            "refno": refno,
            "references": values,
            "unsupported_fields": unsupported,
            "raw_output": raw,
        }))
    }

    async fn room(&self, args: RefnoArgs) -> Result<Value, QueryError> {
        let refno = parsed_model_refno(&args.refno)?;
        if crate::options::data_face().is_read_through() && crate::options::room_membership() {
            let tree = self
                .direct_tree
                .get()
                .await
                .map_err(|error| QueryError::new("SOURCE_UNAVAILABLE", error))?;
            return crate::room::read_through::lookup(refno, tree)
                .await
                .map_err(|error| {
                    if error.is::<crate::room::read_through::RoomNotReady>() {
                        QueryError::new("UPDATING", error)
                    } else {
                        room_source_error(error, &refno)
                    }
                });
        }
        Self::ensure_model_db().await?;
        let _published_view_guard = crate::spatial::state::lock_spatial_serial().await;
        #[derive(Deserialize)]
        struct RoomEdge {
            panel: String,
            #[serde(default)]
            room_num: Option<String>,
        }
        // Decode the database through the shared native RefNo route. MDB membership
        // selects the project-local file; no element skeleton is needed.
        let tree = self
            .direct_tree
            .get()
            .await
            .map_err(|error| QueryError::new("SOURCE_UNAVAILABLE", error))?;
        let dbnum = tree.dbnum_of(refno.refno()).ok_or_else(|| {
            QueryError::new(
                "NOT_FOUND",
                format!(
                    "ref0 {} is not declared by MDB {}",
                    refno.refno().get_0(),
                    tree.mdb()
                ),
            )
        })?;
        let generation_root = tree
            .generation_root_of(
                refno.refno(),
                &crate::model_domain::generation_root::configured_delivery_unit_types(),
            )
            .map_err(|error| room_source_error(error, &refno))?
            .map(|root| crate::model_domain::generation_root::refno_to_e3d(root.root));
        let pending_reply = || json!({
            "refno": refno.to_string(), "memberships": [],
            "room_membership": true, "calculation_status": "not_computed",
            "room_pending": true, "settled": false, "settled_reason": "room_reference_pending",
            "published_version": null, "stale": true, "publication_status": "updating",
        });
        let visibility = crate::room::pending::visibility(dbnum);
        if !visibility.current() {
            return Ok(pending_reply());
        }
        let edges = read_room_memberships(&SUL_DB, &refno.to_string())
            .await
            .map_err(|error| QueryError::new("DATABASE_ERROR", error.to_string()))?;
        let resident = crate::room::resident::current_for_calculation().ok();
        let mut memberships = Vec::new();
        for edge in edges {
            let panel = RefnoEnum::from(
                edge.panel
                    .parse::<RefU64>()
                    .map_err(|error| QueryError::new("PARSE_ERROR", error))?,
            );
            let room_refno = resident.as_ref().and_then(|model| {
                model
                    .map
                    .rooms
                    .iter()
                    .find(|room| room.panels.contains(&panel))
                    .map(|room| room.room.to_string())
            });
            memberships.push(json!({
                "room_refno": room_refno,
                "room_num": edge.room_num,
                "panel_refno": panel.to_string(),
            }));
        }
        let (published_version, stale, publication_status) =
            Self::room_derivation_status(dbnum).await?;
        let library_room_generation = Self::library_room_generation(dbnum).await;
        let room_bootstrap_status = self.increment.initialization_snapshot().room_bootstrap.status;
        let calculation_status = room_calculation_status(
            memberships.len(),
            dbnum,
            generation_root,
            library_room_generation.as_deref(),
            Some(room_bootstrap_status),
        );
        if !visibility.current() {
            return Ok(pending_reply());
        }
        Ok(json!({
            "refno": refno.to_string(),
            "memberships": memberships,
            "room_membership": crate::options::room_membership(),
            "calculation_status": calculation_status,
            "published_version": published_version,
            "stale": stale,
            "publication_status": publication_status,
        }))
    }

    async fn generation_root(&self, args: RefnoArgs) -> Result<Value, QueryError> {
        let refno = parsed_model_refno(&args.refno)?;
        if crate::options::data_face().is_read_through() {
            let tree = self
                .direct_tree
                .get()
                .await
                .map_err(|error| QueryError::new("SOURCE_UNAVAILABLE", error))?;
            let mut roots = tree
                .resolved_generation_roots_in_subtree(
                    refno.refno(),
                    &configured_delivery_unit_types(),
                )
                .map_err(|error| QueryError::new("SOURCE_UNAVAILABLE", error))?;
            let root = roots.drain(..).next().ok_or_else(|| {
                QueryError::new("NOT_FOUND", format!("no generation root for {refno}"))
            })?;
            return Ok(json!({
                "refno": refno.to_string(),
                "root": root.root.to_string(),
                "noun": root.noun,
                "name": root.name,
                "kind": root.kind,
            }));
        }
        Self::ensure_model_db().await?;
        let root = resolve_live_element_generation_root(refno, &configured_delivery_unit_types())
            .await
            .map_err(db_error)?
            .ok_or_else(|| {
                QueryError::new("NOT_FOUND", format!("no generation root for {refno}"))
            })?;
        Ok(json!({
            "refno": refno.to_string(),
            "root": root.root.to_string(),
            "noun": root.noun,
            "name": root.name,
            "kind": root.kind,
        }))
    }

    fn change_impact(&self, args: ImpactArgs) -> Result<Value, QueryError> {
        let normalized = normalize_attribute_name(&args.attribute);
        if normalized.is_empty() {
            return Err(QueryError::invalid("attribute is empty"));
        }
        // 预览与执行同一谓词（0908 纪律）：`skip` 由元数据门的两票说（字典 DCHC=0 ∧ 生成器不读，
        let effect = classify_attribute_effect(&normalized);
        let metadata_only = attribute_is_metadata_only(&normalized);
        let action = if metadata_only {
            "skip"
        } else {
            match effect {
                // 效果表 DataOnly 却没拿全两票（`CACHID`）：规划器照旧重算。
                AttributeEffect::DataOnly => "regen",
                AttributeEffect::TransformOnly => "transform",
                _ => "regen",
            }
        };
        Ok(json!({
            "attribute": normalized,
            "effect": snake_debug(effect),
            "dchc": raw_dchc_code(&normalized),
            "generator_reads": generation_reads_attribute(&normalized),
            "affects_model": !metadata_only,
            "action": action,
        }))
    }

    async fn spatial_bounds(&self, args: BoundsArgs) -> Result<Value, QueryError> {
        let refno = parsed_model_refno(&args.refno)?;
        let source_root = crate::model_domain::generation_root::refno_to_e3d(refno);
        let overlay_present = crate::model::memory_store::ModelMemoryStore::global()
            .receipt(
                crate::model::memory_store::ProjectionScope::Current,
                source_root,
            )
            .is_some();
        // Use the same per-database projection as ensure/records. In ingest mode,
        // a database without an applied watermark still publishes on-demand models to memory.
        let memory_projection = if overlay_present || crate::options::data_face().is_read_through()
        {
            true
        } else if args.scope == BoundsScope::Subtree {
            let dbnum = crate::model::service::E3dModelService::dbnum_for_roots(
                std::slice::from_ref(&args.refno),
            )
            .await
            .map_err(e3d_error)?;
            !crate::model_domain::model_read_route::route_for(dbnum)
                .await
                .map_err(db_error)?
                .is_database()
        } else {
            false
        };
        if memory_projection {
            let source = source_root;
            let target = crate::model::memory_store::packed_refno(source);
            let records = crate::model::memory_store::ModelMemoryStore::global()
                .records_of_root(
                    crate::model::memory_store::ProjectionScope::Current,
                    source,
                )
                .into_iter()
                .filter(|record| match args.scope {
                    BoundsScope::Exact => record.source_refno == source,
                    BoundsScope::Subtree => {
                        record.source_refno == source || record.ancestors.contains(&target)
                    }
                })
                .filter(|record| {
                    !record.mesh_id.is_empty()
                        && valid_bounds(record.world_bounds[0], record.world_bounds[1])
                })
                .collect::<Vec<_>>();
            let first = records.first().ok_or_else(|| {
                QueryError::new(
                    if args.scope == BoundsScope::Subtree {
                        "NO_RENDERABLE_GEOMETRY"
                    } else {
                        "NOT_FOUND"
                    },
                    format!("no in-memory AABB for {refno}"),
                )
            })?;
            let mut mins = first.world_bounds[0];
            let mut maxs = first.world_bounds[1];
            for record in records.iter().skip(1) {
                for axis in 0..3 {
                    mins[axis] = mins[axis].min(record.world_bounds[0][axis]);
                    maxs[axis] = maxs[axis].max(record.world_bounds[1][axis]);
                }
            }
            let record_source_sessions = records
                .iter()
                .map(|record| (record.dbnum, record.source_sesno))
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .map(|(dbnum, sesno)| json!({ "dbnum": dbnum, "sesno": sesno }))
                .collect::<Vec<_>>();
            return Ok(json!({
                "refno": refno.to_string(),
                "scope": match args.scope { BoundsScope::Exact => "exact", BoundsScope::Subtree => "subtree" },
                "model_count": records.len(),
                "min_mm": mins,
                "max_mm": maxs,
                "source": "model-memory",
                "record_source_sessions": record_source_sessions,
                "published_version": Value::Null,
                "stale": Value::Null,
                "publication_status": "unsupported",
            }));
        }
        Self::ensure_model_db().await?;
        let _published_view_guard = crate::spatial::state::lock_spatial_serial().await;
        let (published_version, stale, publication_status) =
            Self::published_derivation_status(None).await?;
        if args.scope == BoundsScope::Subtree {
            let records = crate::model::record_reader::records_of_root(&SUL_DB, refno)
                .await
                .map_err(db_error)?;
            let bounds =
                aggregate_bounds(records.iter().filter(|r| !r.insts.is_empty()).map(|r| {
                    (
                        [
                            r.world_aabb.mins.x,
                            r.world_aabb.mins.y,
                            r.world_aabb.mins.z,
                        ],
                        [
                            r.world_aabb.maxs.x,
                            r.world_aabb.maxs.y,
                            r.world_aabb.maxs.z,
                        ],
                    )
                }))
                .ok_or_else(|| {
                    QueryError::new(
                        "NO_RENDERABLE_GEOMETRY",
                        format!("no published geometry for {refno}"),
                    )
                })?;
            return Ok(json!({
                "refno": refno.to_string(), "scope": "subtree",
                "min_mm": bounds.0, "max_mm": bounds.1, "model_count": bounds.2,
                "source": "published-model-records",
                "published_version": published_version, "stale": stale,
                "publication_status": publication_status,
            }));
        }
        #[derive(Deserialize)]
        struct BoundsRow {
            world_aabb: Aabb,
        }
        // 按记录 id 直接寻址：`inst_relate` 的 id 就是 refno（写侧 `pdms_inst` 用同一对
        // `to_inst_relate_key()` / `to_pe_key()` 渲染），所以这与 `WHERE in = pe:{refno}`
        // 选中同一行。谓词形式在这张表上只能 `Iterate Table`——它没有 `(in, out)` 索引，
        // 而 `LIMIT 1` 救不了没有 aabb 的 refno：那种情况要一路扫到表尾才知道没有。
        let mut response = SUL_DB
            .query(format!(
                "SELECT aabb_d AS world_aabb FROM {} WHERE aabb_d != NONE;",
                refno.to_inst_relate_key()
            ))
            .await
            .and_then(|response| response.check())
            .map_err(db_error)?;
        let rows: Vec<BoundsRow> = response
            .take(0)
            .map_err(|error| QueryError::new("PARSE_ERROR", error))?;
        let row = rows.first().ok_or_else(|| {
            QueryError::new("NOT_FOUND", format!("no persisted AABB for {refno}"))
        })?;
        Ok(json!({
            "refno": refno.to_string(),
            "min_mm": [row.world_aabb.mins.x, row.world_aabb.mins.y, row.world_aabb.mins.z],
            "max_mm": [row.world_aabb.maxs.x, row.world_aabb.maxs.y, row.world_aabb.maxs.z],
            "source": "inst_relate.aabb.d",
            "published_version": published_version,
            "stale": stale,
            "publication_status": publication_status,
        }))
    }
}

fn valid_bounds(min: [f32; 3], max: [f32; 3]) -> bool {
    (0..3).all(|i| min[i].is_finite() && max[i].is_finite() && min[i] <= max[i])
}

fn aggregate_bounds(
    rows: impl IntoIterator<Item = ([f32; 3], [f32; 3])>,
) -> Option<([f32; 3], [f32; 3], usize)> {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut count = 0;
    for (lo, hi) in rows {
        if !valid_bounds(lo, hi) {
            continue;
        }
        for i in 0..3 {
            min[i] = min[i].min(lo[i]);
            max[i] = max[i].max(hi[i]);
        }
        count += 1;
    }
    (count > 0).then_some((min, max, count))
}

fn decode<T: DeserializeOwned>(arguments: Value) -> Result<T, QueryError> {
    serde_json::from_value(arguments).map_err(QueryError::invalid)
}

fn validate_limit(limit: usize) -> Result<(), QueryError> {
    if (1..=1000).contains(&limit) {
        Ok(())
    } else {
        Err(QueryError::invalid("limit must be in 1..=1000"))
    }
}

fn parsed_model_refno(raw: &str) -> Result<RefnoEnum, QueryError> {
    Ok(RefnoEnum::from(
        validate_refno(raw).map_err(invalid_error)?.as_str(),
    ))
}

fn field_key(field: QueryField) -> &'static str {
    match field {
        QueryField::Desp => "DESP",
        QueryField::Diameter => "DIAMETER",
        QueryField::Height => "HEIGHT",
        _ => "",
    }
}

fn snake_debug(value: impl std::fmt::Debug) -> String {
    let text = format!("{value:?}");
    let mut out = String::new();
    for (index, ch) in text.chars().enumerate() {
        if ch.is_ascii_uppercase() && index > 0 {
            out.push('_');
        }
        out.push(ch.to_ascii_lowercase());
    }
    out
}

fn invalid_error(error: anyhow::Error) -> QueryError {
    QueryError::invalid(error)
}

fn db_error(error: impl ToString) -> QueryError {
    QueryError::new("DB_UNAVAILABLE", error)
}

/// `e3d.room.lookup` 取源那一步的错怎么分型（读透 / 摄入两条形态共用）：这个 refno 在库里**确定
/// 不存在**——索引里没有它（`NoSuchElement`，只认问的那一个，祖先缺了是另一回事）、解出的库不在
/// 500「internal」——2026-09-19 f20 部署实测 `24381/42528` 就是这么回的。
fn room_source_error(error: anyhow::Error, refno: &RefnoEnum) -> QueryError {
    use crate::e3d_direct::direct_store::DirectStoreError;
    let missing = error
        .chain()
        .any(|cause| match cause.downcast_ref::<DirectStoreError>() {
            Some(DirectStoreError::NoSuchElement { refno: missing, .. }) => {
                missing == &refno.to_string() || missing == &refno.to_pdms_str()
            }
            Some(DirectStoreError::DbNotInMdb { .. } | DirectStoreError::InvalidRefNo { .. }) => {
                true
            }
            _ => false,
        });
    QueryError::new(
        if missing {
            "NOT_FOUND"
        } else {
            "SOURCE_UNAVAILABLE"
        },
        format!("{error:#}"),
    )
}

fn e3d_error(error: anyhow::Error) -> QueryError {
    let message = format!("{error:#}");
    let lower = message.to_ascii_lowercase();
    let code = if message.starts_with("NOT_FOUND:") {
        "NOT_FOUND"
    } else if lower.contains("timeout") || lower.contains("timed-out") {
        "TIMEOUT"
    } else if lower.contains("project") || lower.contains("mdb") {
        "DB_UNAVAILABLE"
    } else {
        "E3D_SESSION_FAILED"
    };
    QueryError::new(code, message)
}

#[cfg(test)]
mod tests {
    #[test]
    fn room_lookup_of_a_missing_refno_is_not_found_not_internal() {
        use crate::e3d_direct::direct_store::DirectStoreError;
        let refno = aios_core::RefnoEnum::from("24381/42528");
        let missing = |target: &str| {
            anyhow::Error::new(DirectStoreError::NoSuchElement {
                refno: target.into(),
                dbnum: 7997,
                sesno: Some(333),
            })
            .context("room root task failed")
        };
        assert_eq!(
            super::room_source_error(missing("24381/42528"), &refno).code,
            "NOT_FOUND"
        );
        assert_eq!(
            super::room_source_error(missing("24381_42528"), &refno).code,
            "NOT_FOUND"
        );
        assert_eq!(
            super::room_source_error(missing("24381/1"), &refno).code,
            "SOURCE_UNAVAILABLE",
            "祖先缺了不是「问的那个不存在」"
        );
        assert_eq!(
            super::room_source_error(
                anyhow::Error::new(DirectStoreError::DbNotInMdb {
                    dbnum: 7997,
                    refno: "24381/42528".into()
                }),
                &refno
            )
            .code,
            "NOT_FOUND"
        );
        assert_eq!(
            super::room_source_error(
                anyhow::anyhow!("dabacon 冻结源捕获期间文件持续变化"),
                &refno
            )
            .code,
            "SOURCE_UNAVAILABLE"
        );
    }

    #[test]
    fn subtree_bounds_union_rejects_invalid_and_empty_geometry() {
        assert!(super::aggregate_bounds([]).is_none());
        let result = super::aggregate_bounds([
            ([0., 1., 2.], [3., 4., 5.]),
            ([-10., 2., 3.], [2., 20., 4.]),
            ([f32::NAN, 0., 0.], [1.; 3]),
            ([5.; 3], [1.; 3]),
        ])
        .unwrap();
        assert_eq!(result, ([-10., 1., 2.], [3., 20., 5.], 2));
    }

    use super::*;

    fn service() -> QueryService {
        QueryService::from_env(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    #[tokio::test]
    async fn dispatches_the_local_impact_query() {
        let response = service()
            .execute("model.change_impact", json!({ "attribute": "POS" }))
            .await
            .unwrap();
        assert_eq!(response.tool, "model.change_impact");
        assert_eq!(response.result["action"], "transform");
        assert_eq!(response.result["dchc"], 3);
        assert_eq!(response.result["generator_reads"], true);
    }

    #[tokio::test]
    async fn the_impact_preview_skips_exactly_what_the_metadata_gate_admits() {
        async fn action(attribute: &str) -> (String, String, bool) {
            let response = service()
                .execute("model.change_impact", json!({ "attribute": attribute }))
                .await
                .unwrap();
            (
                response.result["action"].as_str().unwrap().to_string(),
                response.result["effect"].as_str().unwrap().to_string(),
                response.result["affects_model"].as_bool().unwrap(),
            )
        }
        assert_eq!(
            action("NAME").await,
            ("skip".into(), "data_only".into(), false)
        );
        assert_eq!(
            action("HREF").await,
            ("regen".into(), "dependency_cascade".into(), true)
        );
        assert_eq!(
            action("CACHID").await,
            ("skip".into(), "data_only".into(), false)
        );
        assert_eq!(
            action("DIR").await,
            ("regen".into(), "unknown".into(), true)
        );
        assert_eq!(
            action("DIAM").await,
            ("regen".into(), "direct_geometry".into(), true)
        );
    }

    #[tokio::test]
    async fn rejects_unknown_tools_and_bad_limits() {
        let unknown = service().execute("e3d.raw", json!({})).await.unwrap_err();
        assert_eq!(unknown.code, "INVALID_ARGUMENT");
        let limit = service()
            .execute(
                "e3d.element.members",
                json!({ "refno": "24381/1", "limit": 1001 }),
            )
            .await
            .unwrap_err();
        assert_eq!(limit.code, "INVALID_ARGUMENT");
    }

    #[test]
    /// `model.pending_units` 随 pending 表退了（ADR-072 D5），契约剩十一个工具。
    fn contract_has_exactly_eleven_unique_tools() {
        let unique = QUERY_TOOL_NAMES.into_iter().collect::<std::collections::HashSet<_>>();
        assert_eq!(unique.len(), 11);
        assert!(!unique.contains(&"model.pending_units"));
    }

    /// 房间开关开启时，`e3d.room.lookup` 继续用该库的 `model_sesno` 与在飞任务表达版本；
    #[test]
    fn room_lookup_marks_membership_disabled_instead_of_reusing_the_model_watermark() {
        let source = include_str!("query_service.rs");
        let status = source
            .split_once("async fn published_derivation_status(")
            .expect("published_derivation_status exists")
            .1
            .split_once("async fn identity(&self")
            .expect("status boundary").0;
        assert!(status.contains("state.model_sesno"), "{status}");
        assert!(
            status.contains("has_running_data_batch_for(dbnum)"),
            "{status}"
        );
        assert!(status.contains("has_running_data_batch()"), "{status}");
        assert!(
            status.contains("!crate::options::room_membership()"),
            "{status}"
        );
        assert!(
            status.contains("Value::Null, Value::Null, \"disabled\""),
            "{status}"
        );
        for retired in [
            "published_spatial_version",
            concat!("model_update_", "pending"),
            concat!("side_effect_", "pending"),
            "SUL_DB",
            "room_recalc",
            concat!("room_", "sesno"),
        ] {
            assert!(!status.contains(retired), "`{retired}` 已随 publish 阶段 / 房间流程退役: {status}");
        }
        let production = source.split_once("#[cfg(test)]").expect("test boundary").0;
        for retired in [
            concat!("room_", "result"),
            concat!("room_", "directory"),
            concat!("room_", "fragment"),
        ] {
            assert!(!production.contains(retired), "`{retired}` 已随房间流程退役");
        }
        assert!(
            production.contains("FROM $pe<-room_relate")
                && !production.contains("FROM room_relate WHERE out"),
            "读口按边目标读边（Iterate Edges），不按 out 扫表；不依赖 kv-mem 里存在 pe 属性行（#66）"
        );
        let room = source
            .split_once("async fn room(&self")
            .expect("room query exists")
            .1
            .split_once("async fn generation_root")
            .expect("room query boundary").0;
        assert!(
            room.contains("room_derivation_status(dbnum)"),
            "房间查询先经过开关感知的状态包装: {room}"
        );
        assert!(room.contains("\"room_membership\""), "{room}");
        assert!(room.contains("\"calculation_status\""), "{room}");
        let production = source.split_once("#[cfg(test)]").expect("test boundary").0;
        assert!(!production.contains(concat!("fn render_room_", "pending_probe")));
        assert!(!production.contains(concat!("model_update_", "pending::TABLE")));
    }

    #[tokio::test]
    async fn disabled_room_status_has_no_fake_published_version() {
        let (version, stale, status) = QueryService::room_derivation_status_with(7997, false)
            .await
            .expect("disabled status");
        assert_eq!(version, Value::Null);
        assert_eq!(stale, Value::Null);
        assert_eq!(status, "disabled");
    }

    /// ADR-073 D14：进程内没有这根的 ACK 时（rocksdb 冷重启后这是常态）由库上那一格接住；
    #[test]
    fn the_durable_alignment_answers_for_roots_this_process_never_published() {
        for aligned in [false, true] {
            assert!(room_edges_ready(ProcessAck::Current, false, aligned));
        }
        assert!(room_edges_ready(ProcessAck::Missing, false, true));
        assert!(!room_edges_ready(ProcessAck::Missing, false, false));
        assert!(!room_edges_ready(ProcessAck::Missing, true, true));
        for (chasing, aligned) in [(false, true), (false, false), (true, true), (true, false)] {
            assert!(
                !room_edges_ready(ProcessAck::Stale, chasing, aligned),
                "chasing={chasing} aligned={aligned}"
            );
        }
    }

    /// 真变过（D12），那一版边是上一代的结论；`mem://` 那一档整层不作数（库与水位行一起消失）。
    #[test]
    fn the_durable_layer_needs_a_persistent_store_and_the_same_generation() {
        let generation = Some("efd4ebe1");
        assert!(room_alignment_current(true, generation, generation));
        assert!(!room_alignment_current(true, Some("older"), generation));
        assert!(!room_alignment_current(true, None, generation));
        assert!(
            !room_alignment_current(true, None, None),
            "两边都说不出代号不是「对齐」"
        );
        assert!(
            !room_alignment_current(false, generation, generation),
            "mem:// 重启后库本身就没了，那一格不能替没落地的边说话"
        );
    }

    /// `room()` 现读水位行喂进来。任一层被摘掉，rocksdb 冷重启后的 `ready_nonempty` 会静默退回
    #[test]
    fn the_room_status_reads_both_the_process_ack_and_the_durable_alignment() {
        let source = include_str!("query_service.rs");
        let status = source
            .split_once("fn room_calculation_status(")
            .expect("status helper exists")
            .1
            .split_once("\n}\n")
            .expect("status helper end").0;
        assert!(status.contains("publication_ack("), "{status}");
        assert!(status.contains("room_edges_ready("), "{status}");
        assert!(status.contains("model_root_ledger::entry("), "{status}");
        for state in [
            "ProcessAck::Missing",
            "ProcessAck::Current",
            "ProcessAck::Stale",
        ] {
            assert!(status.contains(state), "{state}: {status}");
        }
        let room = source
            .split_once("async fn room(&self")
            .expect("room query exists")
            .1
            .split_once("async fn generation_root")
            .expect("room query boundary").0;
        assert!(
            room.contains("Self::library_room_generation(dbnum).await"),
            "库上那一层要按本次查询的库现读，不许用启动时的快照: {room}"
        );
    }

    #[test]
    fn room_and_spatial_queries_publish_freshness_metadata() {
        let source = include_str!("query_service.rs");
        let room = source
            .split_once("async fn room(&self")
            .expect("room query exists")
            .1
            .split_once("async fn generation_root")
            .expect("room query boundary").0;
        let spatial = source
            .split_once("async fn spatial_bounds(&self")
            .expect("spatial query exists")
            .1
            .split_once("fn validate_limit")
            .expect("spatial query boundary").0;
        for body in [room, spatial] {
            assert!(body.contains("lock_spatial_serial().await"), "{body}");
            assert!(body.contains("\"published_version\""), "{body}");
            assert!(body.contains("\"stale\""), "{body}");
            assert!(body.contains("\"publication_status\""), "{body}");
        }
        assert!(room.contains("read_room_memberships(&SUL_DB"), "{room}");
        assert!(room.contains("tree.dbnum_of(refno.refno())"), "{room}");
        assert!(room.contains(".generation_root_of("), "{room}");
        assert!(!room.contains(".generation_roots_in_subtree("), "{room}");
        assert!(
            !room.contains("let dbnum = refno.refno().get_0()"),
            "ref0 is not a dbnum: {room}"
        );
        assert!(!room.contains("<-room_relate"), "{room}");
        assert!(!room.contains("<-room_panel_relate"), "{room}");
        assert!(spatial.contains("\"unsupported\""));
    }

    #[tokio::test]
    async fn room_membership_edges_are_readable_without_pe_attribute_rows() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem surreal");
        db.use_ns("room_lookup")
            .use_db("room_lookup")
            .await
            .expect("namespace");
        // 边按关系写（生产写路是 `INSERT RELATION`）：`RELATE` 只挂图键，不建 `pe` 行——下面的「夹具没有属性行」断言正是要证
        db.query(
            "RELATE pe:24383_500->room_relate:edge->pe:24383_10 SET \
             room_num='R1', inside_count=8, center_dist=12.5; \
             RELATE pe:24383_501->room_relate:edge2->pe:24383_10 SET \
             room_num='R2', inside_count=0, center_dist=99.0, relation='intersecting', overlap_fraction=0.6; \
             RELATE pe:24383_502->room_relate:edge3->pe:24383_10 SET \
             room_num='R3', inside_count=8, center_dist=1.0, relation='contained', overlap_fraction=0.4;",
        )
        .await
        .expect("seed relation")
        .check()
        .expect("seed relation statement");

        assert_eq!(
            db.query("RETURN array::len((SELECT VALUE id FROM pe));")
                .await
                .unwrap()
                .check()
                .unwrap()
                .take::<Option<i64>>(0)
                .unwrap()
                .unwrap_or_default(),
            0,
            "fixture must stay attribute-free"
        );
        let memberships = read_room_memberships(&db, "24383_10")
            .await
            .expect("read relation directly");
        // 体积比例是第一键：0.6 的相交边排在 0.4 的包含边前面；没有比例的老边排最后。
        assert_eq!(
            memberships,
            vec![
                RoomMembershipEdge {
                    panel: "24383_501".into(),
                    room_num: "R2".into(),
                    inside_count: 0,
                    center_dist: 99.0,
                },
                RoomMembershipEdge {
                    panel: "24383_502".into(),
                    room_num: "R3".into(),
                    inside_count: 8,
                    center_dist: 1.0,
                },
                RoomMembershipEdge {
                    panel: "24383_500".into(),
                    room_num: "R1".into(),
                    inside_count: 8,
                    center_dist: 12.5,
                },
            ]
        );
    }

    #[test]
    fn service_identity_does_not_replace_the_e3d_project_code() {
        let repo = std::env::current_dir().unwrap();
        let configured = E3dDriver::from_env(&repo).unwrap().project;
        let service = QueryService::for_identity(&repo, "AvevaMarineSample", "/ALL").unwrap();
        assert_eq!(service.driver.project, configured);
        assert_eq!(service.driver.mdb, "/ALL");
    }
}
