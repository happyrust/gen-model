//! `/api/v1/project/meta*`：部署面板「项目管理」页的后端（ADR-108）。
//! - `GET /project/meta`：Meta 阶段的库（SYST / COMM / MISC / GLB / GLOB / DICT）逐行的文件、水位、写状态、
//!   队列行与按 noun 计数。不走 `dbnum_statuses` 全量（那要扫整个工程的库文件）：名单取登记表里 Meta 类型的行，
//!   文件最新会话只读这些库自己的文件头。
//! - `GET /project/meta/{dbnum}/elements`：一个 Meta 库在库里的元素，一页，带属性；口令一类的属性键不出。
//! - `POST /project/meta/reinitialize`：一次排好若干 Meta 库的人工重新解析（缺省全部），清库仍在 worker 冻结点做；
//!   队列暂停时照样出队（[`aios_increment::batch_queue::is_manual_meta_reinit`]）。
//! 读查询都带显式 `db` 参数（生产传 `SUL_DB`），供 `mem://` 隔离测试。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path as FsPath;
use std::time::Duration;

use aios_core::{RefnoEnum, SUL_DB};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use super::handlers::{ProjectReq, resolve_identity};
use super::{ApiError, AppState};
use aios_database::runtime_exec::increment_host::{DataPhase, ManualEnqueueOptions};
use aios_database::store_ops::dbnum_state::{self, DbnumState};
use aios_database::store_ops::write_state;
use aios_increment::write_state::WriteState;

/// 一个读库分项的上限：库一断，SDK 会把查询挂在自动重连上永不返回（同 `/health` 的分项预算）。
const READ_BUDGET: Duration = Duration::from_secs(15);
const DEFAULT_PAGE: usize = 50;
const MAX_PAGE: usize = 500;
/// 属性键名含这些片段（不分大小写）的一律不出：样例工程 SYST / COMM 的 USER 口令在 `PASS`、`PASEXT`，USWL 有 `LCKPSW`。
const REDACTED_KEY_PARTS: [&str; 6] = ["PASS", "PASEXT", "PSW", "PWD", "SECRET", "TOKEN"];
/// 一次从库里取多少个元素的属性行：COMM 的元素一个就带几十 KB（`UCURD` 是几千项的引用数组），
/// 几百个放进一条语句，回来的那一条消息会把连接撑断。
const ATTRIBUTE_CHUNK: usize = 25;
/// 一个属性值最多给多少项（数组）/ 多少字（字符串）：再长的只给开头，键名进 `truncated`。
const MAX_VALUE_ITEMS: usize = 64;
const MAX_VALUE_CHARS: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct NounCount { pub noun: String, pub rows: u64, }

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct MetaWriteState {
    pub status: String,
    pub intent: &'static str,
    pub start_sesno: i32,
    pub end_sesno: i32,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

impl From<WriteState> for MetaWriteState {
    fn from(state: WriteState) -> Self {
        Self {
            status: state.status,
            intent: state.intent.as_str(),
            start_sesno: state.start_sesno,
            end_sesno: state.end_sesno,
            started_at: state.started_at,
            finished_at: state.finished_at,
        }
    }
}

/// 队列里这个库的一行（排队的、在跑的各至多一行）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct MetaQueueRow {
    pub task_id: String,
    pub state: &'static str,
    pub intent: &'static str,
    pub reinit_trigger: Option<&'static str>,
    pub start_sesno: i32,
    pub end_sesno: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct MetaLibrary {
    pub dbnum: u32,
    pub db_type: String,
    /// 库文件所属的项目（文件所在目录定）；DICT 可以来自 MDB 引用的别的项目。
    pub project: String,
    pub file_name: String,
    pub file_path: String,
    /// 文件头上此刻的最新会话；读不到文件头时是登记表里上次扫描的观察值（`warnings` 里有一句）。
    pub file_latest_sesno: i32,
    pub applied_sesno: i32,
    pub applied_sesno_time: Option<String>,
    pub initialized: bool,
    pub write_state: Option<MetaWriteState>,
    pub queue: Vec<MetaQueueRow>,
    pub excluded: bool,
    pub excluded_reason: Option<&'static str>,
    pub excluded_detail: Option<String>,
    /// 库里未删除的元素行数；数不出来是 `null`，不是 0。
    pub elements: Option<u64>,
    /// 按 noun 的行数，多的在前。
    pub nouns: Vec<NounCount>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct MetaElement {
    pub refno: String,
    pub name: String,
    pub noun: String,
    pub sesno: Option<i64>,
    /// 父元素的 refno（`->pe_owner`）；库顶的元素没有。
    pub owner: Option<String>,
    pub attributes: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub(crate) struct MetaElementPage {
    pub total: u64,
    pub items: Vec<MetaElement>,
    /// 这一页里被隐去的属性键名（去重、升序）。
    pub redacted: Vec<String>,
    /// 这一页里值太长、只给了开头的属性键名（去重、升序）。
    pub truncated: Vec<String>,
}

pub(crate) fn is_meta_type(db_type: &str) -> bool {
    DataPhase::of_db_type(db_type) == DataPhase::Meta
}

/// SYS 五类在前、DICT 在后。
fn meta_rank(db_type: &str) -> u8 {
    match db_type.trim().to_ascii_uppercase().as_str() {
        "SYST" => 0,
        "COMM" => 1,
        "MISC" => 2,
        "GLB" => 3,
        "GLOB" => 4,
        "DICT" => 5,
        _ => 6,
    }
}

/// 登记表里属于 Meta 阶段的行，按 [`meta_rank`]、同类按库号排。
fn meta_states(registered: Vec<DbnumState>) -> Vec<DbnumState> {
    let mut meta: Vec<DbnumState> = registered
        .into_iter()
        .filter(|state| is_meta_type(&state.db_type))
        .collect();
    meta.sort_by_key(|state| (meta_rank(&state.db_type), state.dbnum));
    meta
}

/// 判「这个库进不进本期范围」用它所属的项目；登记行没写项目时只能按本服务的项目判。
fn owner_or<'a>(owner_project: &'a str, fallback: &'a str) -> &'a str {
    if owner_project.trim().is_empty() {
        fallback
    } else {
        owner_project
    }
}

async fn budgeted<T>(what: &str, read: impl std::future::Future<Output = anyhow::Result<T>>) -> anyhow::Result<T> {
    tokio::time::timeout(READ_BUDGET, read).await.map_err(|_| {
        anyhow::anyhow!("{what}超过 {} 秒没有回音（库连接可能断了）", READ_BUDGET.as_secs())
    })?
}

#[derive(Debug, Deserialize)]
struct NounCountRow {
    noun: Option<String>,
    rows: u64,
}

/// 每个库按 noun 数未删除的 `pe` 行，键是库号。逐库一句，走 `pe_dbnum_noun` 索引。
pub(crate) async fn noun_counts_on(
    db: &Surreal<Any>,
    dbnums: &[u32],
) -> anyhow::Result<BTreeMap<u32, Vec<NounCount>>> {
    if dbnums.is_empty() {
        return Ok(BTreeMap::new());
    }
    let sql = dbnums
        .iter()
        .map(|dbnum| {
            format!(
                "SELECT noun, count() AS rows FROM pe WHERE dbnum = {dbnum} AND deleted != true GROUP BY noun;"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut response = db.query(sql).await?.check()?;
    let mut counts = BTreeMap::new();
    for (index, dbnum) in dbnums.iter().enumerate() {
        let rows: Vec<NounCountRow> = response.take(index)?;
        let mut nouns: Vec<NounCount> = rows
            .into_iter()
            .map(|row| NounCount {
                noun: row.noun.unwrap_or_default(),
                rows: row.rows,
            })
            .collect();
        nouns.sort_by(|a, b| b.rows.cmp(&a.rows).then_with(|| a.noun.cmp(&b.noun)));
        counts.insert(*dbnum, nouns);
    }
    Ok(counts)
}

#[derive(Debug, Deserialize)]
struct ElementRow {
    refno: String,
    name: Option<String>,
    noun: Option<String>,
    sesno: Option<i64>,
    owner: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TotalRow {
    total: u64,
}

/// `a_b` 形状的 refno 才拼进语句（它们来自 `record::id`，拼之前再核一遍）。
fn is_refno_key(refno: &str) -> bool {
    refno.split_once('_').is_some_and(|(head, tail)| {
        !head.is_empty()
            && !tail.is_empty()
            && head.bytes().all(|b| b.is_ascii_digit())
            && tail.bytes().all(|b| b.is_ascii_digit())
    })
}

pub(crate) fn is_redacted_key(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    REDACTED_KEY_PARTS.iter().any(|part| upper.contains(part))
}

fn format_thing_ref(thing: surrealdb::sql::Thing) -> String {
    if matches!(thing.id, surrealdb::sql::Id::Array(_)) {
        return RefnoEnum::from(thing).to_string().replace('/', "_");
    }
    match thing.id {
        surrealdb::sql::Id::String(s) => s.replace('/', "_"),
        surrealdb::sql::Id::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

/// 属性值给人看的形状：引用一律是 `a_b` 形的 refno 字符串，其余直接按 SurrealDB 值展开。
fn surl_value_to_display_json(value: surrealdb::sql::Value) -> Value {
    use surrealdb::sql::{Number as SurlNumber, Value as SurlValue};

    match value {
        SurlValue::None | SurlValue::Null => Value::Null,
        SurlValue::Bool(b) => Value::Bool(b),
        SurlValue::Number(n) => match n {
            SurlNumber::Int(i) => json!(i),
            SurlNumber::Float(f) => json!(f),
            SurlNumber::Decimal(d) => {
                serde_json::to_value(d).unwrap_or_else(|_| Value::String(d.to_string()))
            }
            _ => Value::String(n.to_string()),
        },
        SurlValue::Strand(s) => Value::String(s.0),
        SurlValue::Thing(t) => Value::String(format_thing_ref(t)),
        SurlValue::Array(arr) => {
            Value::Array(arr.0.into_iter().map(surl_value_to_display_json).collect())
        }
        SurlValue::Object(obj) => Value::Object(
            obj.0
                .into_iter()
                .map(|(k, v)| (k, surl_value_to_display_json(v)))
                .collect(),
        ),
        SurlValue::Datetime(dt) => Value::String(dt.to_string()),
        other => Value::String(other.to_string()),
    }
}

fn decode_attribute_row(row: surrealdb::sql::Value) -> (Option<String>, BTreeMap<String, Value>) {
    use surrealdb::sql::Value as SurlValue;

    let SurlValue::Object(obj) = row else {
        return (None, BTreeMap::new());
    };
    let mut refno_from_attr = None;
    let mut refno_from_id = None;
    let mut attrs = BTreeMap::new();
    for (key, val) in obj.0 {
        if key == "id" {
            if let SurlValue::Thing(thing) = val {
                refno_from_id = Some(format_thing_ref(thing));
            }
            continue;
        }
        if key == "REFNO" {
            refno_from_attr = match &val {
                SurlValue::Thing(thing) => Some(format_thing_ref(thing.clone())),
                SurlValue::Strand(s) => Some(s.0.replace('/', "_")),
                _ => None,
            };
        }
        if matches!(val, SurlValue::None) {
            continue;
        }
        attrs.insert(key, surl_value_to_display_json(val));
    }
    (refno_from_attr.or(refno_from_id), attrs)
}

/// 太长的值只留开头：数组留前 `MAX_VALUE_ITEMS` 项，字符串留前 `MAX_VALUE_CHARS` 个字；第二个值是「截过」。
fn bounded(value: Value) -> (Value, bool) {
    match value {
        Value::Array(mut items) if items.len() > MAX_VALUE_ITEMS => {
            items.truncate(MAX_VALUE_ITEMS);
            (Value::Array(items), true)
        }
        Value::String(text) if text.chars().count() > MAX_VALUE_CHARS => {
            (Value::String(text.chars().take(MAX_VALUE_CHARS).collect()), true)
        }
        other => (other, false),
    }
}

fn render_attributes(
    attributes: BTreeMap<String, Value>,
    redacted: &mut BTreeSet<String>,
    truncated: &mut BTreeSet<String>,
) -> BTreeMap<String, Value> {
    let mut rendered = BTreeMap::new();
    for (key, value) in attributes {
        if is_redacted_key(&key) {
            redacted.insert(key);
            continue;
        }
        let (value, cut) = bounded(value);
        if cut {
            truncated.insert(key.clone());
        }
        rendered.insert(key, value);
    }
    rendered
}

/// 这些 `pe` 行链着的属性行（`refno.*`），与 `refnos` 一一对应；每 `ATTRIBUTE_CHUNK` 个一条语句。
async fn attributes_on(
    db: &Surreal<Any>,
    refnos: &[&str],
) -> anyhow::Result<Vec<BTreeMap<String, Value>>> {
    if let Some(bad) = refnos.iter().find(|refno| !is_refno_key(refno)) {
        anyhow::bail!("不是 a_b 形状的 refno: {bad}");
    }
    let mut attributes = Vec::with_capacity(refnos.len());
    for chunk in refnos.chunks(ATTRIBUTE_CHUNK) {
        attributes.extend(attribute_chunk_on(db, chunk).await?);
    }
    Ok(attributes)
}

/// 一批元素的属性行：元素没有属性行时那一格是空表；回来的行数与元素数对不上时按属性里的 REFNO 归位，
async fn attribute_chunk_on(
    db: &Surreal<Any>,
    refnos: &[&str],
) -> anyhow::Result<Vec<BTreeMap<String, Value>>> {
    let ids = refnos
        .iter()
        .map(|refno| format!("pe:⟨{refno}⟩"))
        .collect::<Vec<_>>().join(", ");
    let mut response = db
        .query(format!("SELECT VALUE refno.* FROM [{ids}];")).await?.check()?;
    let value: surrealdb::Value = response.take(0)?;
    let rows: Vec<surrealdb::sql::Value> = value
        .into_inner()
        .try_into()
        .map_err(|error| anyhow::anyhow!("解不开属性行: {error}"))?;
    let decoded: Vec<_> = rows.into_iter().map(decode_attribute_row).collect();
    if decoded.len() == refnos.len() {
        return Ok(decoded.into_iter().map(|(_, attrs)| attrs).collect());
    }
    let mut by_refno: HashMap<String, BTreeMap<String, Value>> = decoded
        .into_iter()
        .filter_map(|(refno, attrs)| Some((refno?, attrs)))
        .collect();
    Ok(refnos
        .iter()
        .map(|refno| by_refno.remove(*refno).unwrap_or_default())
        .collect())
}

/// 一个库在库里的元素一页：名称升序、同名按记录号；`noun` 精确、`q` 是名称子串（不分大小写，调用方先转小写）。
pub(crate) async fn elements_on(
    db: &Surreal<Any>,
    dbnum: u32,
    noun: Option<&str>,
    q: Option<&str>,
    start: usize,
    limit: usize,
) -> anyhow::Result<MetaElementPage> {
    let mut filter = format!("dbnum = {dbnum} AND deleted != true");
    if noun.is_some() {
        filter.push_str(" AND noun = $noun");
    }
    if q.is_some() {
        filter.push_str(" AND string::contains(string::lowercase(name ?? ''), $q)");
    }
    // 这一页先在子查询里过滤、外层按「名称、id」排序截取，再只为这一页的元素取字段：SurrealDB 2.1.4 在
    // `pe_dbnum_noun` 上做 `ORDER BY … LIMIT … START` 会先按索引顺序截再排序，没有名字的元素并列时要靠 id 定先后。
    // 总数对子查询计数：同一版本的 `count() … GROUP ALL` 命中这个索引时只算索引键上的条件，
    // 「未删除」和名称两个条件会被丢掉。两个坑都记在 `common.surql` 里那句索引的注释里。
    let sql = format!(
        "SELECT \
           <string> record::id(id) AS refno, \
           name, \
           noun, \
           sesno, \
           (IF array::len(->pe_owner) > 0 THEN <string> record::id((->pe_owner.out)[0]) ELSE NONE END) AS owner \
         FROM (SELECT id, name FROM (SELECT id, name FROM pe WHERE {filter}) ORDER BY name ASC, id ASC LIMIT {limit} START {start}).id; \
         SELECT count() AS total FROM (SELECT id FROM pe WHERE {filter}) GROUP ALL;"
    );
    let mut query = db.query(sql);
    if let Some(noun) = noun {
        query = query.bind(("noun", noun.to_owned()));
    }
    if let Some(q) = q {
        query = query.bind(("q", q.to_owned()));
    }
    let mut response = query.await?.check()?;
    let rows: Vec<ElementRow> = response.take(0)?;
    let totals: Vec<TotalRow> = response.take(1)?;
    let total = totals.first().map_or(0, |row| row.total);
    let refnos: Vec<&str> = rows.iter().map(|row| row.refno.as_str()).collect();
    let attributes = attributes_on(db, &refnos).await?;
    let mut redacted = BTreeSet::new();
    let mut truncated = BTreeSet::new();
    let items = rows
        .into_iter()
        .zip(attributes)
        .map(|(row, attributes)| MetaElement {
            refno: row.refno,
            name: row.name.unwrap_or_default(),
            noun: row.noun.unwrap_or_default(),
            sesno: row.sesno,
            owner: row.owner,
            attributes: render_attributes(attributes, &mut redacted, &mut truncated),
        })
        .collect();
    Ok(MetaElementPage {
        total,
        items,
        redacted: redacted.into_iter().collect(),
        truncated: truncated.into_iter().collect(),
    })
}

/// 这些库文件头上此刻的最新会话（`/dbnums` 全量形态那一格同一个函数，按文件长度 + 修改时刻记忆）。
/// 读不到的库不在表里，调用方退回登记表里上次扫描的观察值。
async fn live_file_latest(libraries: &[DbnumState], warnings: &mut Vec<String>) -> HashMap<u32, i32> {
    let files: Vec<(u32, String, String)> = libraries
        .iter()
        .filter(|state| !state.file_path.trim().is_empty())
        .map(|state| (state.dbnum, state.db_type.clone(), state.file_path.clone()))
        .collect();
    let read = tokio::task::spawn_blocking(move || {
        files
            .into_iter()
            .map(|(dbnum, db_type, path)| {
                let latest = aios_database::fast_model::model_source::latest_source_version_of_file(
                    dbnum,
                    &db_type,
                    FsPath::new(&path),
                )
                .map(|version| version.sesno as i32)
                .map_err(|error| format!("{error:#}"));
                (dbnum, latest)
            })
            .collect::<Vec<_>>()
    })
    .await;
    let mut latest = HashMap::new();
    match read {
        Ok(rows) => {
            for (dbnum, result) in rows {
                match result {
                    Ok(sesno) => {
                        latest.insert(dbnum, sesno);
                    }
                    Err(error) => warnings.push(format!(
                        "dbnum={dbnum}: 读不到文件头，file_latest_sesno 报的是登记表里上次扫描的观察值: {error}"
                    )),
                }
            }
        }
        Err(error) => warnings.push(format!(
            "读文件头的任务异常，file_latest_sesno 报的是登记表里上次扫描的观察值: {error}"
        )),
    }
    latest
}

/// GET /api/v1/project/meta — Meta 库的状态表（ADR-108）。
pub async fn project_meta(
    State(state): State<AppState>,
    Query(req): Query<ProjectReq>,
) -> Result<Json<Value>, ApiError> {
    let identity = resolve_identity(&state, &req)?;
    let queue_paused = state.increment.is_paused();
    if aios_database::options::data_face().is_read_through() {
        return Ok(Json(json!({
            "project": identity.project,
            "mdb": identity.mdb,
            "namespace": identity.namespace,
            "data_face": "read-through",
            "queue_paused": queue_paused,
            "libraries": [],
            "warnings": ["读透形态（store_mode = mem）不摄入数据：库里没有必备数据可看，也没有可重新初始化的"],
        })));
    }
    let registered = budgeted("读登记表", dbnum_state::list_registered()).await.map_err(ApiError::from_domain)?;
    let meta = meta_states(registered);
    let mut warnings = Vec::new();
    let manual = aios_database::runtime_exec::manual_update::ManualUpdateService::new(&state.mgr);
    let scope = match manual.update_scope(Some(&identity.mdb)).await {
        Ok(scope) => Some(scope),
        Err(error) => {
            warnings.push(format!(
                "解不出本期执行范围，本次不报 excluded——这是取数失败，不是「没被排除」: {error:#}"
            ));
            None
        }
    };
    let mut write_states: HashMap<u32, WriteState> =
        match budgeted("读写状态", write_state::load_all()).await {
            Ok(rows) => rows.into_iter().map(|row| (row.dbnum, row)).collect(),
            Err(error) => {
                warnings.push(format!("读不到写状态，本次不报 write_state: {error:#}"));
                HashMap::new()
            }
        };
    let mut queue: HashMap<u32, Vec<MetaQueueRow>> = HashMap::new();
    for row in state.increment.snapshot() {
        queue.entry(row.dbnum).or_default().push(MetaQueueRow {
            task_id: row.task_id,
            state: row.state,
            intent: row.intent,
            reinit_trigger: row.reinit_trigger,
            start_sesno: row.start_sesno,
            end_sesno: row.end_sesno,
        });
    }
    let dbnums: Vec<u32> = meta.iter().map(|library| library.dbnum).collect();
    let mut counts = match budgeted("数元素", noun_counts_on(&SUL_DB, &dbnums)).await {
        Ok(counts) => Some(counts),
        Err(error) => {
            warnings.push(format!("数不出元素行，本次 elements 为 null: {error:#}"));
            None
        }
    };
    let live = live_file_latest(&meta, &mut warnings).await;
    let libraries: Vec<MetaLibrary> = meta
        .into_iter()
        .map(|library| {
            let exclusion = scope.as_ref().and_then(|scope| {
                manual.exclusion(
                    scope,
                    owner_or(&library.owner_project, &identity.project),
                    &library.db_type,
                    library.dbnum,
                )
            });
            let nouns = counts
                .as_mut()
                .and_then(|counts| counts.remove(&library.dbnum));
            MetaLibrary {
                dbnum: library.dbnum,
                file_latest_sesno: live.get(&library.dbnum).copied().unwrap_or(library.file_latest_sesno),
                applied_sesno: library.applied_sesno,
                applied_sesno_time: library.applied_sesno_time,
                initialized: library.initialized,
                write_state: write_states.remove(&library.dbnum).map(MetaWriteState::from),
                queue: queue.remove(&library.dbnum).unwrap_or_default(),
                excluded: exclusion.is_some(),
                excluded_reason: exclusion.as_ref().map(|exclusion| exclusion.reason),
                excluded_detail: exclusion.map(|exclusion| exclusion.detail),
                elements: nouns
                    .as_ref()
                    .map(|nouns| nouns.iter().map(|noun| noun.rows).sum()),
                nouns: nouns.unwrap_or_default(),
                project: owner_or(&library.owner_project, &identity.project).to_owned(),
                db_type: library.db_type,
                file_name: library.file_name,
                file_path: library.file_path,
            }
        })
        .collect();
    Ok(Json(json!({
        "project": identity.project,
        "mdb": identity.mdb,
        "namespace": identity.namespace,
        "data_face": "ingest",
        "queue_paused": queue_paused,
        "libraries": libraries,
        "warnings": warnings,
    })))
}

/// `GET /project/meta/{dbnum}/elements` 的查询串。身份三件套不用 `flatten`：urlencoded 摊平以后数字格解不出来。
#[derive(Debug, Default, Deserialize)]
pub struct MetaElementsQuery {
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub mdb: Option<String>,
    #[serde(default)]
    pub namespace: Option<String>,
    #[serde(default)]
    pub noun: Option<String>,
    #[serde(default)]
    pub q: Option<String>,
    /// 一页几条：缺省 50、上限 500（超过夹到上限，不报错）。
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub start: Option<usize>,
}

/// GET /api/v1/project/meta/{dbnum}/elements — 一个 Meta 库在库里的元素一页（ADR-108）。
pub async fn project_meta_elements(
    State(state): State<AppState>,
    Path(dbnum): Path<u32>,
    Query(req): Query<MetaElementsQuery>,
) -> Result<Json<Value>, ApiError> {
    resolve_identity(
        &state,
        &ProjectReq { project: req.project.clone(), mdb: req.mdb.clone(), namespace: req.namespace.clone(), },
    )?;
    if aios_database::options::data_face().is_read_through() {
        return Err(ApiError::conflict("读透形态（store_mode = mem）不摄入数据，库里没有元素可读"));
    }
    let library = budgeted("读登记表", dbnum_state::read(dbnum))
        .await
        .map_err(ApiError::from_domain)?
        .ok_or_else(|| ApiError::not_found(format!("登记表里没有库 {dbnum}")))?;
    if !is_meta_type(&library.db_type) {
        return Err(ApiError::bad_request(format!(
            "库 {dbnum}（{}）不是必备数据库；这里只读 SYST / COMM / MISC / GLB / GLOB / DICT",
            library.db_type
        )));
    }
    let noun = req
        .noun
        .as_deref()
        .map(str::trim)
        .filter(|noun| !noun.is_empty())
        .map(str::to_ascii_uppercase);
    let q = req
        .q
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    let limit = req.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let start = req.start.unwrap_or(0);
    let page = budgeted("读元素", elements_on(&SUL_DB, dbnum, noun.as_deref(), q.as_deref(), start, limit))
    .await.map_err(ApiError::from_domain)?;
    Ok(Json(json!({
        "dbnum": dbnum,
        "db_type": library.db_type,
        "noun": noun,
        "q": q,
        "start": start,
        "limit": limit,
        "total": page.total,
        "items": page.items,
        "redacted": page.redacted,
        "truncated": page.truncated,
    })))
}

#[derive(Debug, Default, Deserialize)]
pub struct MetaReinitializeReq {
    #[serde(flatten)]
    pub identity: ProjectReq,
    /// 缺省 = 本项目全部没被排除的 Meta 库。
    #[serde(default)]
    pub dbnums: Option<Vec<u32>>,
}

/// 要重新解析的库：缺省全部 `eligible`；点名的必须都在 `eligible` 里，否则一个都不排、说清哪几个不是。
pub(crate) fn pick_reinitialize_targets(
    eligible: &BTreeSet<u32>,
    requested: Option<&[u32]>,
) -> Result<Vec<u32>, String> {
    let targets: Vec<u32> = match requested {
        None => eligible.iter().copied().collect(),
        Some(requested) => {
            let unknown: BTreeSet<u32> = requested
                .iter()
                .copied()
                .filter(|dbnum| !eligible.contains(dbnum))
                .collect();
            if !unknown.is_empty() {
                return Err(format!(
                    "这些库不是本项目的必备数据库（SYST / COMM / MISC / GLB / GLOB / DICT），或不在本期范围里: {unknown:?}；可选的是 {eligible:?}"
                ));
            }
            requested
                .iter()
                .copied()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect()
        }
    };
    if targets.is_empty() {
        return Err("没有可重新初始化的必备数据库：登记表里还没有 Meta 库（后端启动重扫做完之后再试）".into());
    }
    Ok(targets)
}

/// POST /api/v1/project/meta/reinitialize — 批量人工重新解析 Meta 库（ADR-108）。
/// 一次扫描、一次入队，走 `/dbnums/{dbnum}/data/reinitialize` 同一条路（`reinitialize = true`）；回执与
/// `/update/execute` 同形。名单里有非 Meta 库或被排除的库 → 400；读透形态 → 409。
pub async fn project_meta_reinitialize(
    State(state): State<AppState>,
    Json(req): Json<MetaReinitializeReq>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let identity = resolve_identity(&state, &req.identity)?;
    if aios_database::options::data_face().is_read_through() {
        return Err(ApiError::conflict("read-through data face has no ingested data to reinitialize"));
    }
    let registered = budgeted("读登记表", dbnum_state::list_registered()).await.map_err(ApiError::from_domain)?;
    let manual = aios_database::runtime_exec::manual_update::ManualUpdateService::new(&state.mgr);
    let scope = manual.update_scope(Some(&identity.mdb)).await.map_err(ApiError::from_domain)?;
    let eligible: BTreeSet<u32> = meta_states(registered)
        .into_iter()
        .filter(|library| {
            manual
                .exclusion(
                    &scope,
                    owner_or(&library.owner_project, &identity.project),
                    &library.db_type,
                    library.dbnum,
                )
                .is_none()
        })
        .map(|library| library.dbnum)
        .collect();
    let dbnums = pick_reinitialize_targets(&eligible, req.dbnums.as_deref()).map_err(ApiError::bad_request)?;
    let mut receipt = manual
        .enqueue_manual_update_with(
            &identity.project,
            Some(&identity.mdb),
            Some(dbnums.as_slice()),
            ManualEnqueueOptions { reinitialize: true },
        )
        .await;
    // 与 `/update/execute` 同一条纪律：显式触发要放行本进程的持久积压。
    state.increment.arm_auto_work();
    receipt.project.clone_from(&identity.project);
    receipt.mdb.clone_from(&identity.mdb);
    receipt.namespace.clone_from(&identity.namespace);
    serde_json::to_value(&receipt)
        .map(|value| (StatusCode::ACCEPTED, Json(value)))
        .map_err(|e| ApiError::from_domain(e.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn mem_db() -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("project_meta").await.unwrap();
        db
    }

    #[test]
    fn meta_types_are_the_meta_phase_and_sys_comes_before_dict() {
        for db_type in ["SYST", "DICT", "COMM", "MISC", "GLB", "GLOB", "syst"] {
            assert!(is_meta_type(db_type), "{db_type}");
        }
        for db_type in ["DESI", "ISOD", "CATA", "PADD", ""] {
            assert!(!is_meta_type(db_type), "{db_type}");
        }
        let mut types = vec!["DICT", "GLOB", "SYST", "MISC", "GLB", "COMM"];
        types.sort_by_key(|db_type| meta_rank(db_type));
        assert_eq!(types, ["SYST", "COMM", "MISC", "GLB", "GLOB", "DICT"]);
    }

    #[test]
    fn reinitialize_targets_default_to_all_and_reject_anything_else() {
        let eligible: BTreeSet<u32> = [8001, 8189, 8190, 8191].into_iter().collect();
        assert_eq!(pick_reinitialize_targets(&eligible, None).unwrap(), [8001, 8189, 8190, 8191]);
        assert_eq!(pick_reinitialize_targets(&eligible, Some(&[8191, 8191, 8001])).unwrap(), [8001, 8191], "去重、升序");
        let error = pick_reinitialize_targets(&eligible, Some(&[8191, 7997])).unwrap_err();
        assert!(error.contains("7997"), "{error}");
        assert!(pick_reinitialize_targets(&BTreeSet::new(), None).is_err());
    }

    #[test]
    fn password_like_attributes_never_leave_the_server() {
        for key in ["PASS", "PASEXT", "LCKPSW", "PASSWORD", "passw", "USRPWD", "PSWD", "SECRET", "Token"] {
            assert!(is_redacted_key(key), "{key}");
        }
        for key in ["NAME", "DESC", "TYPE", "OWNER", "TEAM", "SECU", "LSWKEY", "PRJLCK", "LAUTHU", "UCURD"] {
            assert!(!is_redacted_key(key), "{key}");
        }
        let attributes = BTreeMap::from([
            ("NAME".to_owned(), json!("ACCOM")),
            ("PASS".to_owned(), json!(",C")),
            ("PASEXT".to_owned(), json!("")),
            ("SECU".to_owned(), json!(1)),
        ]);
        let (mut redacted, mut truncated) = (BTreeSet::new(), BTreeSet::new());
        let rendered = render_attributes(attributes, &mut redacted, &mut truncated);
        assert_eq!(rendered.get("NAME"), Some(&json!("ACCOM")));
        assert_eq!(rendered.get("SECU"), Some(&json!(1)));
        assert!(!rendered.contains_key("PASS") && !rendered.contains_key("PASEXT"));
        assert_eq!(redacted.into_iter().collect::<Vec<_>>(), ["PASEXT", "PASS"]);
        assert!(truncated.is_empty());
    }

    #[test]
    fn long_values_keep_only_their_head_and_are_named() {
        let attributes = BTreeMap::from([
            ("UCURD".to_owned(), json!(vec![0; MAX_VALUE_ITEMS + 1])),
            ("DESC".to_owned(), json!("管".repeat(MAX_VALUE_CHARS + 1))),
            ("TMLI".to_owned(), json!(vec![7; MAX_VALUE_ITEMS])),
            ("NAME".to_owned(), json!("管".repeat(MAX_VALUE_CHARS))),
        ]);
        let (mut redacted, mut truncated) = (BTreeSet::new(), BTreeSet::new());
        let rendered = render_attributes(attributes, &mut redacted, &mut truncated);
        assert_eq!(rendered["UCURD"].as_array().map(Vec::len), Some(MAX_VALUE_ITEMS));
        assert_eq!(rendered["DESC"].as_str().map(|text| text.chars().count()), Some(MAX_VALUE_CHARS));
        assert_eq!(rendered["TMLI"].as_array().map(Vec::len), Some(MAX_VALUE_ITEMS), "刚好到上限的不算截过");
        assert_eq!(rendered["NAME"].as_str().map(|text| text.chars().count()), Some(MAX_VALUE_CHARS));
        assert_eq!(truncated.into_iter().collect::<Vec<_>>(), ["DESC", "UCURD"]);
        assert!(redacted.is_empty());
    }

    async fn seed(db: &Surreal<Any>) {
        db.query(
            "CREATE pe:⟨8191_1⟩ CONTENT { name: '/*', noun: 'WORL', dbnum: 8191, sesno: 1, deleted: false }; \
             CREATE type::thing('USER', '8191_2') CONTENT { TYPE: 'USER', NAME: '/BOB', PASS: 'x' }; \
             CREATE pe:⟨8191_2⟩ CONTENT { name: '/BOB', noun: 'USER', dbnum: 8191, sesno: 5, deleted: false, refno: type::thing('USER', '8191_2') }; \
             CREATE type::thing('USER', '8191_3') CONTENT { TYPE: 'USER', NAME: '/ALICE', PASS: 'y' }; \
             CREATE pe:⟨8191_3⟩ CONTENT { name: '/ALICE', noun: 'USER', dbnum: 8191, sesno: 6, deleted: false, refno: type::thing('USER', '8191_3') }; \
             CREATE pe:⟨8191_4⟩ CONTENT { name: '/GONE', noun: 'USER', dbnum: 8191, sesno: 7, deleted: true }; \
             CREATE pe:⟨8191_5⟩ CONTENT { name: '/ADMIN', noun: 'TEAM', dbnum: 8191, sesno: 8, deleted: false }; \
             CREATE pe:⟨8000_1⟩ CONTENT { name: '/SITE', noun: 'SITE', dbnum: 8000, sesno: 3, deleted: false }; \
             RELATE pe:⟨8191_2⟩->pe_owner:[pe:⟨8191_1⟩, 0]->pe:⟨8191_1⟩; \
             RELATE pe:⟨8191_3⟩->pe_owner:[pe:⟨8191_1⟩, 1]->pe:⟨8191_1⟩;",
        )
        .await.unwrap().check().unwrap();
    }

    #[tokio::test]
    async fn noun_counts_skip_tombstones_and_other_libraries() {
        let db = mem_db().await;
        seed(&db).await;
        let counts = noun_counts_on(&db, &[8191, 8190]).await.unwrap();
        assert_eq!(
            counts[&8191],
            [
                NounCount { noun: "USER".into(), rows: 2 },
                NounCount { noun: "TEAM".into(), rows: 1 },
                NounCount { noun: "WORL".into(), rows: 1 },
            ]
        );
        assert!(counts[&8190].is_empty(), "没入过库的库是空表，不是缺席");
        assert!(!counts.contains_key(&8000));
    }

    #[tokio::test]
    async fn an_element_page_filters_sorts_pages_and_carries_owner_and_attributes() {
        let db = mem_db().await;
        seed(&db).await;
        let page = elements_on(&db, 8191, Some("USER"), None, 0, 50).await.unwrap();
        assert_eq!(page.total, 2, "墓碑不算");
        let names: Vec<&str> = page.items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["/ALICE", "/BOB"], "名称升序");
        assert_eq!(page.items[0].refno, "8191_3");
        assert_eq!(page.items[0].owner.as_deref(), Some("8191_1"));
        assert_eq!(page.items[0].sesno, Some(6));
        assert_eq!(page.items[0].attributes.get("NAME"), Some(&json!("/ALICE")));
        for item in &page.items {
            assert!(!item.attributes.contains_key("PASS"), "{item:?}");
        }
        assert_eq!(page.redacted, ["PASS"], "USER 元数据里有 PASS，解得开、然后被隐去");
        let second = elements_on(&db, 8191, Some("USER"), None, 1, 1).await.unwrap();
        assert_eq!(second.total, 2);
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0].name, "/BOB");
        let searched = elements_on(&db, 8191, None, Some("ali"), 0, 50).await.unwrap();
        assert_eq!(searched.total, 1);
        assert_eq!(searched.items[0].refno, "8191_3");
        let world = elements_on(&db, 8191, Some("WORL"), None, 0, 50).await.unwrap();
        assert_eq!(world.items[0].owner, None, "库顶没有父");
        assert!(world.items[0].attributes.is_empty(), "没有属性行就是空表");
        let none = elements_on(&db, 8191, Some("NOPE"), None, 0, 50).await.unwrap();
        assert_eq!(none.total, 0);
        assert!(none.items.is_empty());
    }

    /// 内存库上建生产那句 `pe_dbnum_noun`（从 `common.surql` 里抠出来，索引跟着脚本变）。
    async fn mem_db_with_pe_index() -> Surreal<Any> {
        let db = mem_db().await;
        let index = aios_core::function::embedded_script("common.surql")
            .expect("aios_core 内置了 common.surql")
            .lines()
            .find(|line| line.starts_with("DEFINE INDEX") && line.contains("pe_dbnum_noun"))
            .expect("common.surql 里定义了 pe_dbnum_noun");
        db.query(index).await.unwrap().check().unwrap();
        db
    }

    /// 总数和这一页用同一组条件：库上有 `pe_dbnum_noun` 时，墓碑和名称搜索也得算进去（真机 USER 里搜 ACCO
    #[tokio::test]
    async fn totals_follow_every_filter_on_a_db_with_the_production_index() {
        let db = mem_db_with_pe_index().await;
        seed(&db).await;
        for (noun, q, expected, why) in [
            (None, None, 4, "全库，墓碑不算"),
            (Some("USER"), None, 2, "按类型，墓碑不算"),
            (None, Some("ali"), 1, "只按名称"),
            (Some("USER"), Some("ali"), 1, "类型加名称"),
            (Some("USER"), Some("gone"), 0, "名称只中了墓碑"),
            (Some("USER"), Some("nobody"), 0, "搜不到"),
        ] {
            let page = elements_on(&db, 8191, noun, q, 0, 50).await.unwrap();
            assert_eq!(page.items.len(), expected, "{why}: 这一页");
            assert_eq!(page.total, expected as u64, "{why}: 总数要和这一页的条件一致");
        }
    }

    /// 类型计数在有 `pe_dbnum_noun` 的库上也不算墓碑。
    #[tokio::test]
    async fn noun_counts_skip_tombstones_on_a_db_with_the_production_index() {
        let db = mem_db_with_pe_index().await;
        seed(&db).await;
        let counts = noun_counts_on(&db, &[8191]).await.unwrap();
        assert_eq!(
            counts[&8191],
            [
                NounCount { noun: "USER".into(), rows: 2 },
                NounCount { noun: "TEAM".into(), rows: 1 },
                NounCount { noun: "WORL".into(), rows: 1 },
            ]
        );
    }

    /// 一页一页往后翻：每个元素正好出现一次，顺序和一次取全一样。2.1.4 在 `pe_dbnum_noun` 上做
    /// `ORDER BY … LIMIT … START` 先按索引顺序截再排序，第一页就不对；没有名字的元素并列，先后也不固定
    #[tokio::test]
    async fn paging_walks_every_element_once_in_name_order_on_a_db_with_the_production_index() {
        let db = mem_db_with_pe_index().await;
        let mut sql = String::new();
        for i in 1..=24 {
            sql.push_str(&format!(
                "CREATE pe:⟨8191_{i}⟩ CONTENT {{ name: '/U{:02}', noun: 'USER', dbnum: 8191, sesno: 1, deleted: false }};",
                25 - i
            ));
        }
        for i in 25..=32 {
            sql.push_str(&format!("CREATE pe:⟨8191_{i}⟩ CONTENT {{ noun: 'USER', dbnum: 8191, sesno: 1, deleted: false }};"));
        }
        db.query(sql).await.unwrap().check().unwrap();
        for noun in [Some("USER"), None] {
            let whole = elements_on(&db, 8191, noun, None, 0, 100).await.unwrap();
            let expected: Vec<String> = whole.items.iter().map(|item| item.refno.clone()).collect();
            assert_eq!(expected.len(), 32);
            let named: Vec<&str> = whole
                .items
                .iter()
                .map(|item| item.name.as_str())
                .filter(|name| !name.is_empty())
                .collect();
            assert!(named.windows(2).all(|pair| pair[0] <= pair[1]), "一次取全也按名称有序：{named:?}");
            for size in [5, 7] {
                let mut walked = Vec::new();
                let mut start = 0;
                while start < expected.len() {
                    let page = elements_on(&db, 8191, noun, None, start, size).await.unwrap();
                    walked.extend(page.items.into_iter().map(|item| item.refno));
                    start += size;
                }
                assert_eq!(walked, expected, "noun={noun:?}，每页 {size} 个");
            }
        }
    }

    #[tokio::test]
    async fn a_page_longer_than_one_attribute_chunk_keeps_every_element_with_its_own_attributes() {
        let db = mem_db().await;
        let count = ATTRIBUTE_CHUNK * 2 + 3;
        let mut sql = String::new();
        for i in 1..=count {
            sql.push_str(&format!(
                "CREATE type::thing('USER', '8191_{i}') CONTENT {{ TYPE: 'USER', NAME: 'U{i:03}', PASS: 'x' }}; \
                 CREATE pe:⟨8191_{i}⟩ CONTENT {{ name: 'U{i:03}', noun: 'USER', dbnum: 8191, sesno: 1, deleted: false, refno: type::thing('USER', '8191_{i}') }};"
            ));
        }
        db.query(sql).await.unwrap().check().unwrap();
        let page = elements_on(&db, 8191, None, None, 0, count).await.unwrap();
        assert_eq!((page.total, page.items.len()), (count as u64, count));
        for (index, item) in page.items.iter().enumerate() {
            let name = format!("U{:03}", index + 1);
            assert_eq!(item.name, name);
            assert_eq!(item.attributes.get("NAME"), Some(&json!(name)), "属性归到自己的元素上");
        }
        assert_eq!(page.redacted, ["PASS"]);
    }

    #[tokio::test]
    async fn elements_on_preserves_array_refs_and_newly_unblocked_noun_attributes() {
        let db = mem_db().await;
        db.query(
            "CREATE type::thing('HROD', '8191_10') CONTENT { \
                TYPE: 'HROD', NAME: '/HR-1', REFNO: pe:⟨8191_10⟩, \
                CRFA: [pe:⟨8191_1⟩, pe:⟨8191_2⟩] \
             }; \
             CREATE pe:⟨8191_10⟩ CONTENT { name: '/HR-1', noun: 'HROD', dbnum: 8191, sesno: 1, deleted: false, refno: type::thing('HROD', '8191_10') }; \
             CREATE type::thing('MDBL', '8191_11') CONTENT { \
                TYPE: 'MDBL', NAME: '/MDBL-1', DESC: 'meta list', REFNO: pe:⟨8191_11⟩, \
                DBLIST: [pe:⟨8191_1⟩] \
             }; \
             CREATE pe:⟨8191_11⟩ CONTENT { name: '/MDBL-1', noun: 'MDBL', dbnum: 8191, sesno: 2, deleted: false, refno: type::thing('MDBL', '8191_11') };",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        let page = elements_on(&db, 8191, None, None, 0, 50).await.unwrap();
        assert_eq!(page.total, 2);

        let hrod = page.items.iter().find(|item| item.noun == "HROD").unwrap();
        assert_eq!(hrod.attributes.get("CRFA"), Some(&json!(["8191_1", "8191_2"])));
        assert!(!hrod.attributes.contains_key("id"));

        let mdbl = page.items.iter().find(|item| item.noun == "MDBL").unwrap();
        assert_eq!(mdbl.attributes.get("DESC"), Some(&json!("meta list")));
        assert_eq!(mdbl.attributes.get("DBLIST"), Some(&json!(["8191_1"])));
        assert!(!mdbl.attributes.contains_key("id"));
    }
}
