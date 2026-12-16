//! 连接层（`aios_db.db`）：只读观察面，直查 SurrealDB 或调用现成只读函数。
//!
//! 刻意**不**走 `query_service::QueryService` 的 `e3d.element.*` 工具——那条路
//! 背后是 E3D TTY 驱动（拉起真实 E3D 进程跑 PML），是另一套环境依赖；这里的
//! 元素查询全部直查库内 `pe` / `inst_relate`。
//!
//! `dbnum_statuses` / `preview_manual_update` 构造进程级 `AiosDBManager`（目录
//! 扫描 + 解析簿记，与服务端预览端点同源），会写观察性簿记字段，但不碰模型 /
//! 增量数据。

use std::sync::Arc;

use pyo3::prelude::*;
use serde_json::json;
use tokio::sync::OnceCell;

use aios_core::SUL_DB;
use aios_database::model_domain::direct_tree::{DirectTreeProvider, DirectTreeService};
use aios_database::e3d_direct::element_attributes::{
    ElementAttributeProvider, ElementAttributeService,
};
use aios_database::runtime_exec::db_manager_host::AiosDBManager;

use crate::{anyhow_to_py, ensure_connected, pythonized, runtime};

static MANAGER: OnceCell<Arc<AiosDBManager>> = OnceCell::const_new();
static DIRECT_TREE: OnceCell<DirectTreeProvider> = OnceCell::const_new();
static ELEMENT_ATTRIBUTES: OnceCell<ElementAttributeProvider> = OnceCell::const_new();

/// 进程级唯一的 manager（首次调用构造：监控目录解析 + 头扫描，之后复用）。
pub(crate) async fn manager() -> anyhow::Result<&'static Arc<AiosDBManager>> {
    MANAGER
        .get_or_try_init(|| async { Ok(Arc::new(AiosDBManager::init_form_config().await?)) })
        .await
}

pub(crate) fn current_identity() -> (String, String) {
    let option = aios_core::get_db_option();
    (
        option.project_name.trim().to_owned(),
        aios_core::helper::to_e3d_name(option.mdb_name.trim()).into_owned(),
    )
}

/// 进程级复用的直连树服务（e3d-io 底座；每次 `.get()` 会校验文件头是否前移并按需重载）。
pub(crate) async fn direct_tree() -> anyhow::Result<Arc<DirectTreeService>> {
    let provider = DIRECT_TREE
        .get_or_try_init(|| async {
            let (project, mdb) = current_identity();
            anyhow::Ok(DirectTreeProvider::new(project, mdb))
        })
        .await?;
    provider.get().await
}

/// 进程级复用的直读属性服务（与 web 服务 `AppState.element_attributes` 同源）。
pub(crate) async fn element_attributes() -> anyhow::Result<Arc<ElementAttributeService>> {
    let provider = ELEMENT_ATTRIBUTES
        .get_or_try_init(|| async {
            let (project, mdb) = current_identity();
            anyhow::Ok(ElementAttributeProvider::new(project, mdb))
        })
        .await?;
    provider.get().await
}

/// 读透属性备份队列健康快照（与 `AppState.element_attributes.health()` 同源）。
pub(crate) async fn element_attributes_health()
-> aios_database::e3d_direct::element_attributes::ReadThroughHealth {
    match ELEMENT_ATTRIBUTES.get() {
        Some(provider) => provider.health().await,
        None => Default::default(),
    }
}

/// 读透形态人工执行后刷新已打开的属性缓存（与 `/update/execute` 读透分支刷
/// `AppState.element_attributes` 同源）。本进程还没打开过属性服务时返回 `None`：没有缓存可刷，
/// 不为此新开一份。
pub(crate) async fn refresh_element_attributes_if_open()
-> Option<anyhow::Result<aios_database::e3d_direct::element_attributes::EnsureReceipt>> {
    let provider = ELEMENT_ATTRIBUTES.get()?;
    Some(provider.refresh_cached().await)
}

/// 读取当前 `(project, mdb)` 在 `MdbMemoryStore` 中已预热快照的 `(snapshot_epoch, session_vector)`。
pub(crate) fn mdb_snapshot_epoch_and_vector() -> (u64, Vec<serde_json::Value>) {
    let (project, mdb) = current_identity();
    let snapshot = aios_database::e3d_direct::mdb_memory_store::get(&project, &mdb);
    let session_vector = snapshot
        .as_ref()
        .map(|snapshot| snapshot.session_fingerprint())
        .unwrap_or_default()
        .into_iter()
        .map(|(dbnum, _, sesno)| json!({ "dbnum": dbnum, "sesno": sesno }))
        .collect();
    let epoch = snapshot
        .as_ref()
        .map(|snapshot| snapshot.epoch())
        .unwrap_or_default();
    (epoch, session_vector)
}

/// 仅识别数字双段的业务键，区分字符串键、数值键和复合键。
pub(crate) fn is_refno_key(key: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    key.split_once('_')
        .is_some_and(|(a, b)| digits(a) && digits(b))
}

pub(crate) fn clean_refno_text(raw: &str) -> String {
    let key = raw
        .trim()
        .trim_start_matches('=')
        .trim_start_matches("pe:")
        .trim_start_matches('=');
    // 同时接受 SurrealDB 4 输出的反引号和 SurrealQL 的尖括号。
    key.strip_prefix('`')
        .and_then(|s| s.strip_suffix('`'))
        .or_else(|| key.strip_prefix('⟨')?.strip_suffix('⟩'))
        .filter(|s| is_refno_key(s))
        .unwrap_or(key)
        .to_owned()
}

pub(crate) fn normalize_refno(refno: &str) -> String {
    clean_refno_text(refno).replace('/', "_")
}

/// 跑一条只读 SQL，取第 0 条语句的干净 JSON。
pub(crate) async fn take_json(
    sql: String,
    binds: Vec<(&'static str, serde_json::Value)>,
) -> anyhow::Result<serde_json::Value> {
    let mut request = SUL_DB.query(sql);
    for (key, value) in binds {
        request = request.bind((key, value));
    }
    let mut response = request
        .await?
        .check()
        .map_err(|error| anyhow::anyhow!("查询失败: {error}"))?;
    let value: surrealdb::types::Value = response
        .take(0usize)
        .map_err(|error| anyhow::anyhow!("解码查询结果失败: {error}"))?;
    Ok(crate::convert::surreal_to_json(value))
}

/// 名字精确匹配的元素 refno 列表（`dbnum` 限定库；名字只保证库内唯一，跨库同名常见）。
#[pyfunction]
#[pyo3(signature = (name, dbnum=None))]
pub fn by_name(py: Python<'_>, name: String, dbnum: Option<u32>) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let value = py
        .detach(|| {
            runtime().block_on(take_json(
                format!(
                    "SELECT VALUE record::id(id) FROM pe WHERE name = $name AND deleted = false{};",
                    dbnum
                        .map(|dbnum| format!(" AND dbnum = {dbnum}"))
                        .unwrap_or_default()
                ),
                vec![("name", json!(name))],
            ))
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 名为 `parent` 的元素下、类型为 `noun` 的子元素 refno 列表。
///
/// 几何图元（CONE / PANE / CAP…）在 PDMS 里没有自己的名字，「有名父 + noun」
/// 是它们最稳定的定位方式（与 tests/common 的先例同款）。`parent` 不唯一时报错。
#[pyfunction]
#[pyo3(signature = (parent, noun, dbnum=None))]
pub fn child_of(
    py: Python<'_>,
    parent: String,
    noun: String,
    dbnum: Option<u32>,
) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let value = py
        .detach(|| {
            runtime().block_on(async {
                let hits = take_json(
                    format!(
                        "SELECT VALUE record::id(id) FROM pe WHERE name = $name AND deleted = false{};",
                        dbnum
                            .map(|dbnum| format!(" AND dbnum = {dbnum}"))
                            .unwrap_or_default()
                    ),
                    vec![("name", json!(parent))],
                )
                .await?;
                let parents = hits.as_array().cloned().unwrap_or_default();
                if parents.len() != 1 {
                    anyhow::bail!("父元素 {parent} 匹配到 {} 个，须唯一", parents.len());
                }
                let owner = parents[0].as_str().unwrap_or_default().to_string();
                take_json(
                    format!(
                        "SELECT VALUE record::id(id) FROM pe \
                         WHERE owner = type::record('pe', $owner) AND noun = $noun AND deleted = false{};",
                        dbnum
                            .map(|dbnum| format!(" AND dbnum = {dbnum}"))
                            .unwrap_or_default()
                    ),
                    vec![("owner", json!(owner)), ("noun", json!(noun))],
                )
                .await
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 一个元素的 `pe` 行（不存在返回 None）。
#[pyfunction]
pub fn pe(py: Python<'_>, refno: String) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let refno = normalize_refno(&refno);
    let value = py
        .detach(|| {
            runtime().block_on(take_json(
                "SELECT * FROM type::record('pe', $refno);".into(),
                vec![("refno", json!(refno))],
            ))
        })
        .map_err(anyhow_to_py)?;
    let first = value
        .as_array()
        .and_then(|rows| rows.first())
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    pythonized(py, &first)
}

/// 一个元素的直接成员（`owner` 反查，未删除的）。
#[pyfunction]
pub fn members(py: Python<'_>, refno: String) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let refno = normalize_refno(&refno);
    let value = py
        .detach(|| {
            runtime().block_on(take_json(
                "SELECT record::id(id) AS refno, noun, name, sesno \
                 FROM pe WHERE owner = type::record('pe', $refno) AND deleted = false;"
                    .into(),
                vec![("refno", json!(refno))],
            ))
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 从元素沿 `owner` 一路向上到 WORL 的链（含自己；最多 64 跳防环）。
#[pyfunction]
pub fn owner_chain(py: Python<'_>, refno: String) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let refno = normalize_refno(&refno);
    let value = py
        .detach(|| {
            runtime().block_on(async {
                let mut chain = Vec::new();
                let mut current = refno.clone();
                for _ in 0..64 {
                    let rows = take_json(
                        "SELECT record::id(id) AS refno, noun, name, \
                         IF owner != NONE AND owner != NULL { record::id(owner) } ELSE { NONE } \
                         AS owner FROM type::record('pe', $refno);"
                            .into(),
                        vec![("refno", json!(current))],
                    )
                    .await?;
                    let Some(row) = rows.as_array().and_then(|rows| rows.first()).cloned() else {
                        break;
                    };
                    let noun = row["noun"].as_str().unwrap_or_default().to_string();
                    let owner = row["owner"].as_str().map(str::to_string);
                    chain.push(row);
                    if noun.eq_ignore_ascii_case("WORL") || noun.eq_ignore_ascii_case("WORLD") {
                        break;
                    }
                    match owner {
                        Some(owner) if !owner.is_empty() && owner != current => current = owner,
                        _ => break,
                    }
                }
                if chain.is_empty() {
                    anyhow::bail!("元素 {refno} 不存在");
                }
                anyhow::Ok(serde_json::Value::Array(chain))
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 一个元素**及其子树**的几何实例边（`inst_relate`），FETCH 展开 aabb 与 world_trans。
///
/// 实例边挂在具体图元上；交付单元根（EQUI/BRAN…）自身通常没有直接实例，靠
/// `anc`（祖先链的 RefU64 u64 数组，含自身）把整棵子树的实例收进来。只走
/// `idx_inst_relate_anc`，不 OR 无索引的 `in = …` 臂——那会把整条谓词退化成
/// 全表扫（`model.export_obj` 同款账，preload.rs 实测 1.57s vs 3.1ms）。
#[pyfunction]
pub fn inst(py: Python<'_>, refno: String) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let normalized = normalize_refno(&refno);
    let refno_u64 = {
        use std::str::FromStr;
        aios_core::RefU64::from_str(&normalized)
            .map(|parsed| ((parsed.get_0() as u64) << 32) | parsed.get_1() as u64)
            .map_err(|error| {
                anyhow::anyhow!(
                    "refno {refno} 解析失败（{error}）——期待 =a/b、a/b 或 a_b 形制。\
                     解析不出来时 anc 谓词永不命中，宁可报错也不静默返回空集"
                )
            })
            .map_err(anyhow_to_py)?
    };
    let value = py
        .detach(|| {
            runtime().block_on(async {
                // ① 子树：走 idx_inst_relate_anc（anc 含自身，一跳圈住整棵）。
                let subtree = take_json(
                    "SELECT * FROM inst_relate WHERE anc CONTAINS $refno_u64 \
                     FETCH aabb, world_trans;"
                        .into(),
                    vec![("refno_u64", json!(refno_u64))],
                )
                .await?;
                if subtree.as_array().is_some_and(|rows| !rows.is_empty()) {
                    return anyhow::Ok(subtree);
                }
                // ② 回落图跳：只拿元素**自己**那一跳的实例边（生产同款形态，
                //    preload.rs 的实测账 3.1ms）。anc 未回填的存量库、以及测试
                //    夹具那种直接 RELATE 出来的数据都靠这条兜住。
                let own = take_json(
                    "SELECT * FROM array::flatten(\
                       SELECT VALUE ->inst_relate FROM [type::record('pe', $refno)]) \
                     FETCH aabb, world_trans;"
                        .into(),
                    vec![("refno", json!(normalized))],
                )
                .await?;
                if own.as_array().is_some_and(|rows| !rows.is_empty()) {
                    return anyhow::Ok(own);
                }
                // ③ 两条都空：可能真没几何，也可能 anc 没回填——图跳只看自己那
                //    一跳，看不到后代。后者必须响亮说出来，不能让调用方把「查不
                //    全」读成「没有」。探针与 export_obj / rs-core
                //    `inst_relate_anc_ready` 同口径（LIMIT 1，只在空结果分支付）。
                let unfilled = take_json(
                    "SELECT VALUE record::id(id) FROM inst_relate WHERE anc = NONE LIMIT 1;".into(),
                    vec![],
                )
                .await?;
                if unfilled.as_array().is_some_and(|rows| !rows.is_empty()) {
                    anyhow::bail!(
                        "元素 {refno} 自己没有实例边，而库里还有 anc 未回填的 \
                         inst_relate 行——子树收集不可信，先启动一次 gen-model\
                         （启动回填幂等自愈）再查"
                    );
                }
                anyhow::Ok(own)
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &value)
}

/// 一个库的权威应用水位（未登记为 0）。
#[pyfunction]
pub fn watermark(py: Python<'_>, dbnum: u32) -> PyResult<u32> {
    ensure_connected()?;
    py.detach(|| {
        runtime().block_on(
            aios_database::store_ops::sesno_range::SesnoRangeResolver::query_watermark(dbnum),
        )
    })
    .map_err(anyhow_to_py)
}

/// 水位状态 + 阻断/排除（`GET /dbnums` 同源，`DbnumStatusReport` 原样）。
#[pyfunction]
#[pyo3(signature = (project=None, mdb=None))]
pub fn dbnum_statuses(
    py: Python<'_>,
    project: Option<String>,
    mdb: Option<String>,
) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let report = py
        .detach(|| {
            runtime().block_on(async {
                let mgr = manager().await?;
                let project = project.unwrap_or_else(|| mgr.db_option.project_name.clone());
                aios_database::runtime_exec::manual_update::ManualUpdateService::new(mgr)
                    .dbnum_statuses(&project, mdb.as_deref())
                    .await
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &report)
}

/// 手动更新只读预览（`POST /update/preview` 同源，`ManualUpdatePreview` 原样）。
///
/// 会刷新扫描观察字段（与服务端预览端点一致），不碰模型/增量数据。
#[pyfunction]
#[pyo3(signature = (project=None, mdb=None))]
pub fn preview_manual_update(
    py: Python<'_>,
    project: Option<String>,
    mdb: Option<String>,
) -> PyResult<Py<PyAny>> {
    ensure_connected()?;
    let preview = py
        .detach(|| {
            runtime().block_on(async {
                let mgr = manager().await?;
                let project = project.unwrap_or_else(|| mgr.db_option.project_name.clone());
                aios_database::runtime_exec::manual_update::ManualUpdateService::new(mgr)
                    .preview_manual_update(&project, mdb.as_deref())
                    .await
            })
        })
        .map_err(anyhow_to_py)?;
    pythonized(py, &preview)
}

// `db.pending_model_units` / `db.window_blocks` / `db.root_attempts` 随第二条异步账退役
// （ADR-072 D5）：模型待重试行、窗口阻断记录、逐根失败记录三张账都没有了——任务的计划
// 只在内存，失败根集看 `/dbnums` 的镜像字段（`db.dbnum_statuses`），崩溃残留看写入标记。

pub fn register(py: Python<'_>, db: &Bound<'_, PyModule>) -> PyResult<()> {
    let _ = py;
    db.add_function(wrap_pyfunction!(by_name, db)?)?;
    db.add_function(wrap_pyfunction!(child_of, db)?)?;
    db.add_function(wrap_pyfunction!(pe, db)?)?;
    db.add_function(wrap_pyfunction!(members, db)?)?;
    db.add_function(wrap_pyfunction!(owner_chain, db)?)?;
    db.add_function(wrap_pyfunction!(inst, db)?)?;
    db.add_function(wrap_pyfunction!(watermark, db)?)?;
    db.add_function(wrap_pyfunction!(dbnum_statuses, db)?)?;
    db.add_function(wrap_pyfunction!(preview_manual_update, db)?)?;
    Ok(())
}
