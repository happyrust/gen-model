//! 布尔降级账本。
//! 起因：2026-08-19 现场，BEND `24384/23259` 的正实体网格进不了 manifold
//! `regen_root` 连撞 5 次撞成死信——同一批里另外 9 个根做完了也没用，
//! 也就没有 `last_error` 与死信计数），控制台那句 `println!` 会滚走。这张表补的
//! SELECT * FROM geom_error ORDER BY last_seen_at DESC;
//! SELECT target, geom, occurrences, last_error FROM geom_error WHERE kind = 'bool_pos';
//! ## 为什么直接写 `SUL_DB`
//! 只对**表里确实有行**的目标发 DELETE（[`KNOWN`]，首次记账/销账时从表里播种）。
//! 否则每一轮布尔成功的几万个元素都要陪跑一条 DELETE，而其中绝大多数本来就不在

use std::collections::HashSet;
use std::sync::Mutex;

use aios_core::SUL_DB;

use crate::store_ops::dbnum_state::escape_surql_str;

pub const TABLE: &str = "geom_error";

/// 正实体网格载不进 manifold 的诊断类型。
pub(crate) const BOOL_POS: &str = "bool_pos";
/// 负实体网格载不进 manifold 的诊断类型。
pub(crate) const BOOL_NEG: &str = "bool_neg";
/// 基本体数据无法产生可用 BREP（缺失、非法或变换含 NaN）。
pub(crate) const PRIMITIVE: &str = "primitive";
/// 设备 / 阀门重算楼板边时射线打不中（有几何但脚下没楼板，或压根没有子件几何）。
pub(crate) const EQUIP_FLOOR_MISS: &str = "equip_floor_miss";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeometryFailurePolicy {
    Required,
    BestEffortFallback,
}

const BOOL_KINDS: [&str; 2] = [BOOL_POS, BOOL_NEG];

/// 本进程已知在表里有行的目标；决定一次成功要不要发 DELETE。
static KNOWN: Mutex<Option<HashSet<String>>> = Mutex::new(None);

fn known() -> std::sync::MutexGuard<'static, Option<HashSet<String>>> {
    KNOWN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn known_key(kind: &str, target: &str) -> String { format!("{kind}\0{target}") }

fn record_id(kind: &str, target: &str) -> String { format!("{TABLE}:['{kind}', '{}']", escape_surql_str(target)) }

/// 累计计数只涨不覆盖、首见时刻只写一次——同一块坏几何会被成百上千个实例踩到，
fn render_upsert(kind: &str, target: &str, geom: &str, error: &str) -> String {
    format!(
        "UPSERT {id} SET kind = '{kind}', target = '{target_text}', geom = '{geom_text}', \
         occurrences = (occurrences?:0) + 1, \
         first_seen_at = first_seen_at?:time::now(), \
         last_seen_at = time::now(), last_error = '{error_text}';",
        id = record_id(kind, target),
        target_text = escape_surql_str(target),
        geom_text = escape_surql_str(geom),
        error_text = escape_surql_str(error),
    )
}

fn render_primitive_upsert(target: &str, noun: &str, error: &str) -> String {
    format!(
        "UPSERT {id} SET kind = '{PRIMITIVE}', target = '{target_text}', noun = '{noun_text}', \
         occurrences = (occurrences?:0) + 1, \
         first_seen_at = first_seen_at?:time::now(), \
         last_seen_at = time::now(), last_error = '{error_text}';",
        id = record_id(PRIMITIVE, target),
        target_text = escape_surql_str(target),
        noun_text = escape_surql_str(noun),
        error_text = escape_surql_str(error),
    )
}

/// 一个元素布尔成功就把它这两类降级记录一起清掉：正/负实体是同一件事的两侧，
fn render_clear(target: &str) -> String {
    BOOL_KINDS
        .iter()
        .map(|kind| format!("DELETE {};", record_id(kind, target)))
        .collect()
}

fn render_clear_kind(kind: &str, target: &str) -> String { format!("DELETE {};", record_id(kind, target)) }

/// 把表里现有的行播种进 [`KNOWN`]。
async fn seed() -> anyhow::Result<()> {
    if known().is_some() {
        return Ok(());
    }
    let mut response = SUL_DB.query(format!("SELECT kind, target FROM {TABLE};")).await?.check()?;
    #[derive(serde::Deserialize)]
    struct Row {
        kind: String,
        target: String,
    }
    let rows: Vec<Row> = response.take(0)?;
    *known() = Some(
        rows.into_iter()
            .map(|row| known_key(&row.kind, &row.target))
            .collect(),
    );
    Ok(())
}

/// 这个元素这一轮布尔做成了：销账。没在册的目标一个 DELETE 都不发。
pub(crate) async fn note_success(target: &str) {
    if let Err(error) = seed().await {
        log::warn!("[geom_error] 已有降级行播种失败（本轮不销账）: {error:#}");
        return;
    }
    let listed = known().as_ref().is_some_and(|set| {
        BOOL_KINDS
            .iter()
            .any(|kind| set.contains(&known_key(kind, target)))
    });
    if !listed {
        return;
    }
    if let Err(error) = SUL_DB
        .query(render_clear(target))
        .await
        .and_then(|response| response.check())
    {
        log::warn!("[geom_error] 布尔降级销账失败 target={target}: {error}");
        return;
    }
    if let Some(set) = known().as_mut() {
        for kind in BOOL_KINDS {
            set.remove(&known_key(kind, target));
        }
    }
}

fn render_equip_floor_miss_upsert(target: &str, noun: &str, reason: &str) -> String {
    format!(
        "UPSERT {id} SET kind = '{EQUIP_FLOOR_MISS}', target = '{target_text}', \
         noun = '{noun_text}', \
         occurrences = (occurrences?:0) + 1, \
         first_seen_at = first_seen_at?:time::now(), \
         last_seen_at = time::now(), last_error = '{reason_text}';",
        id = record_id(EQUIP_FLOOR_MISS, target),
        target_text = escape_surql_str(target),
        noun_text = escape_surql_str(noun),
        reason_text = escape_surql_str(reason),
    )
}

/// 记一次「设备 / 阀门重算楼板边时射线打不中」。
pub(crate) async fn note_equip_floor_miss(target: &str, noun: &str, reason: &str) {
    if let Err(seed_error) = seed().await {
        log::warn!("[geom_error] 已有错误行播种失败（继续尝试写当前楼板未挂）: {seed_error:#}");
    }
    if let Err(write_error) = SUL_DB
        .query(render_equip_floor_miss_upsert(target, noun, reason))
        .await
        .and_then(|response| response.check())
    {
        log::warn!("[geom_error] 楼板未挂记录落库失败 target={target}: {write_error}");
        return;
    }
    if let Some(set) = known().as_mut() {
        set.insert(known_key(EQUIP_FLOOR_MISS, target));
    }
}

fn clear_deleted_floor_misses_sql() -> String {
    format!(
        "DELETE {TABLE} WHERE kind = '{EQUIP_FLOOR_MISS}' AND string::starts_with(target, 'pe:') \
         AND type::thing('pe', string::slice(target, 3)).deleted = true RETURN BEFORE;"
    )
}

#[derive(serde::Deserialize)]
struct RemovedFloorMiss {
    target: String,
}

/// 软删后已断开父边，正常的设备和阀门枚举再也不会访问这些目标。
pub(crate) async fn clear_deleted_floor_misses() -> anyhow::Result<()> {
    let mut response = SUL_DB.query(clear_deleted_floor_misses_sql()).await?.check()?;
    let removed: Vec<RemovedFloorMiss> = response.take(0)?;
    if let Some(set) = known().as_mut() {
        for row in removed {
            set.remove(&known_key(EQUIP_FLOOR_MISS, &row.target));
        }
    }
    Ok(())
}

/// 这台设备 / 阀门这一轮重新挂上了楼板边：销掉它的楼板未挂记录。
/// 与 [`note_success`] 同一条纪律：先播种，只对**表里确实有行**的目标发 DELETE，
/// 否则每轮几千台正常设备都要陪跑一条 DELETE。
pub(crate) async fn clear_equip_floor_miss(target: &str) -> anyhow::Result<()> {
    clear_equip_floor_misses(std::slice::from_ref(&target.to_string())).await
}

/// 批量销账：一次 `DELETE ... WHERE target IN [...]` 替掉逐条 DELETE。
/// 阀门侧每轮要对 500+ 台已挂边的阀门销账，逐条一个请求在真库实测要 2～3 秒；
pub(crate) async fn clear_equip_floor_misses(targets: &[String]) -> anyhow::Result<()> {
    if targets.is_empty() {
        return Ok(());
    }
    seed().await?;
    let listed: Vec<&String> = {
        let guard = known();
        targets
            .iter()
            .filter(|target| {
                guard
                    .as_ref()
                    .is_some_and(|set| set.contains(&known_key(EQUIP_FLOOR_MISS, target)))
            })
            .collect()
    };
    if listed.is_empty() {
        return Ok(());
    }
    let list = listed
        .iter()
        .map(|target| format!("'{}'", escape_surql_str(target)))
        .collect::<Vec<_>>().join(",");
    SUL_DB.query(format!("DELETE {TABLE} WHERE kind = '{EQUIP_FLOOR_MISS}' AND target IN [{list}];")).await?.check()?;
    if let Some(set) = known().as_mut() {
        for target in &listed {
            set.remove(&known_key(EQUIP_FLOOR_MISS, target));
        }
    }
    Ok(())
}

/// `/health` 用：现在有多少件的布尔被降级了、最近一条长什么样。
pub async fn snapshot() -> Option<serde_json::Value> {
    #[derive(serde::Deserialize)]
    struct Row {
        kind: String,
        target: String,
        #[serde(default)]
        geom: Option<String>,
        #[serde(default)]
        noun: Option<String>,
        #[serde(default)]
        occurrences: u64,
        #[serde(default)]
        last_error: Option<String>,
        #[serde(default)]
        last_seen_at: Option<String>,
    }
    let query = format!(
        "SELECT kind, target, geom, noun, occurrences, last_error, \
         type::string(last_seen_at) AS last_seen_at \
         FROM {TABLE} ORDER BY last_seen_at DESC;"
    );
    let rows: Vec<Row> = SUL_DB
        .query(query)
        .await
        .and_then(|response| response.check())
        .and_then(|mut response| response.take(0))
        .unwrap_or_default();
    let latest = rows.first()?;
    let mut by_kind = serde_json::Map::new();
    for row in &rows {
        let count = by_kind
            .entry(row.kind.clone())
            .or_insert_with(|| serde_json::json!(0));
        *count = serde_json::json!(count.as_u64().unwrap_or_default() + 1);
    }
    Some(serde_json::json!({
        "total": rows.len(),
        "by_kind": by_kind,
        "occurrences": rows.iter().map(|row| row.occurrences).sum::<u64>(),
        "last_kind": latest.kind,
        "last_target": latest.target,
        "last_geom": latest.geom,
        "last_noun": latest.noun,
        "last_error": latest.last_error,
        "last_seen_at": latest.last_seen_at,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upsert_accumulates_instead_of_overwriting() {
        let sql = render_upsert(BOOL_POS, "24384/23259", "9217283283071768476", "manifold3d status: NotManifold");
        assert!(sql.contains("occurrences = (occurrences?:0) + 1"), "{sql}");
        assert!(sql.contains("first_seen_at = first_seen_at?:time::now()"), "{sql}");
        assert!(sql.contains("last_seen_at = time::now()"), "{sql}");
        assert!(sql.starts_with("UPSERT geom_error:['bool_pos', '24384/23259']"), "{sql}");
    }

    #[test]
    fn a_success_clears_both_sides_of_the_same_element() {
        let sql = render_clear("24384/23259");
        assert!(sql.contains("DELETE geom_error:['bool_pos', '24384/23259'];"), "{sql}");
        assert!(sql.contains("DELETE geom_error:['bool_neg', '24384/23259'];"), "{sql}");
    }

    #[test]
    fn primitive_success_only_clears_the_primitive_error() {
        let sql = render_clear_kind(PRIMITIVE, "24381/38635");
        assert_eq!(sql, "DELETE geom_error:['primitive', '24381/38635'];");
        assert!(!sql.contains("bool_pos"), "{sql}");
        assert!(!sql.contains("bool_neg"), "{sql}");
    }

    #[test]
    fn primitive_failure_persists_noun_dimensions_and_reference() {
        let sql = render_primitive_upsert(
            "24381/38635",
            "NCYL",
            "primitive 24381_38635 (NCYL) produced an invalid BREP shape; DIAM=0, HEIG=0",
        );
        assert!(sql.contains("geom_error:['primitive', '24381/38635']"), "{sql}");
        assert!(sql.contains("noun = 'NCYL'"), "{sql}");
        assert!(sql.contains("DIAM=0, HEIG=0"), "{sql}");
    }

    #[test]
    fn quotes_cannot_break_the_statement() {
        let sql = render_upsert(BOOL_NEG, "o'brien/1", "o'geom", "o'boom");
        assert!(!sql.contains("o'brien"), "{sql}");
        assert!(sql.contains("o\\'brien"), "{sql}");
        assert!(sql.contains("o\\'geom"), "{sql}");
        assert!(sql.contains("o\\'boom"), "{sql}");
    }

    #[test]
    fn equip_floor_miss_is_its_own_kind_and_clears_only_itself() {
        let sql = render_equip_floor_miss_upsert("pe:24381_46895", "EQUI", "no_floor_below");
        assert!(sql.contains("geom_error:['equip_floor_miss', 'pe:24381_46895']"), "{sql}");
        assert!(sql.contains("noun = 'EQUI'"), "{sql}");
        assert!(sql.contains("last_error = 'no_floor_below'"), "{sql}");
        assert!(sql.contains("occurrences = (occurrences?:0) + 1"), "{sql}");
        assert!(!sql.contains("bool_pos"), "{sql}");
        assert!(!sql.contains("primitive"), "{sql}");
        let clear = render_clear_kind(EQUIP_FLOOR_MISS, "pe:24381_46895");
        assert_eq!(clear, "DELETE geom_error:['equip_floor_miss', 'pe:24381_46895'];");
        assert!(!clear.contains("bool_pos"), "{clear}");
        assert!(!clear.contains("primitive"), "{clear}");
    }

    #[test]
    fn the_two_miss_reasons_stay_distinguishable() {
        let no_geom = render_equip_floor_miss_upsert("pe:1_1", "EQUI", "no_child_geometry");
        let no_floor = render_equip_floor_miss_upsert("pe:1_1", "EQUI", "no_floor_below");
        assert!(no_geom.contains("last_error = 'no_child_geometry'"), "{no_geom}");
        assert!(no_floor.contains("last_error = 'no_floor_below'"), "{no_floor}");
        assert_ne!(no_geom, no_floor);
    }

    #[tokio::test]
    async fn deleted_floor_misses_require_a_tombstone_and_preserve_other_errors() -> anyhow::Result<()> {
        let db = surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("test").use_db("deleted_floor_misses").await?;
        db.query(
            "CREATE pe:1_1 SET deleted = true; CREATE pe:1_2 SET deleted = false; \
             CREATE pe:1_3 SET deleted = true; CREATE pe:1_4 SET noun = 'EQUI';",
        )
        .await?
        .check()?;
        for (target, noun) in [
            ("pe:1_1", "EQUI"),
            ("pe:1_2", "VALV"),
            ("pe:1_3", "VALV"),
            ("pe:1_4", "EQUI"),
            ("pe:1_5", "EQUI"),
            ("xx:1_1", "EQUI"),
        ] {
            db.query(render_equip_floor_miss_upsert(target, noun, "no_floor_below"))
                .await?.check()?;
        }
        db.query(render_upsert(BOOL_POS, "pe:1_1", "g", "bad mesh")).await?.check()?;
        let mut result = db.query(clear_deleted_floor_misses_sql()).await?.check()?;
        let rows: Vec<RemovedFloorMiss> = result.take(0)?;
        let removed: HashSet<_> = rows.iter().map(|r| r.target.as_str()).collect();
        assert_eq!(removed, HashSet::from(["pe:1_1", "pe:1_3"]));
        let mut again = db.query(clear_deleted_floor_misses_sql()).await?.check()?;
        assert!(again.take::<Vec<RemovedFloorMiss>>(0)?.is_empty());
        let mut result = db.query("SELECT kind, target FROM geom_error;").await?.check()?;
        let rows: Vec<serde_json::Value> = result.take(0)?;
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().any(|r| r["kind"] == BOOL_POS && r["target"] == "pe:1_1"));
        Ok(())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_ledger_statements_round_trip_on_surreal() {
        use surrealdb::engine::any::connect;
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("test").use_db("geom_error").await.expect("select fixture db");
        db.query(render_upsert(BOOL_POS, "24384/23259", "9217283283071768476", "manifold3d status: NotManifold"))
        .await.expect("first upsert").check().expect("first upsert statement");
        let mut response = db
            .query(format!("SELECT type::string(first_seen_at) AS first_seen_at FROM {TABLE};"))
            .await.expect("read first_seen_at").check().expect("read first_seen_at statement");
        let first: Vec<serde_json::Value> = response.take(0).expect("decode first_seen_at");
        let first_seen = first[0]["first_seen_at"].clone();
        db.query(render_upsert(BOOL_POS, "24384/23259", "9217283283071768476", "manifold3d status: NotManifold"))
        .await.expect("second upsert").check().expect("second upsert statement");
        let mut response = db
            .query(format!(
                "SELECT kind, target, geom, occurrences, \
                 type::string(first_seen_at) AS first_seen_at FROM {TABLE};"
            ))
            .await.expect("read").check().expect("read statement");
        let rows: Vec<serde_json::Value> = response.take(0).expect("decode");
        assert_eq!(rows.len(), 1, "同一目标同一类只占一行: {rows:?}");
        assert_eq!(rows[0]["occurrences"], 2, "计数必须累加而不是覆盖");
        assert_eq!(rows[0]["target"], "24384/23259");
        assert_eq!(rows[0]["geom"], "9217283283071768476");
        assert_eq!(rows[0]["first_seen_at"], first_seen, "首见时刻只写一次");
        db.query(render_clear("24384/23259")).await.expect("clear").check().expect("clear statement");
        let mut response = db
            .query(format!("SELECT target FROM {TABLE};")).await.expect("recount").check().expect("recount statement");
        let remaining: Vec<serde_json::Value> = response.take(0).expect("decode remaining");
        assert!(remaining.is_empty(), "销账之后不该还有行: {remaining:?}");
        db.query(render_primitive_upsert(
            "24381/38635",
            "NCYL",
            "primitive 24381_38635 (NCYL) produced an invalid BREP shape; DIAM=0, HEIG=0",
        ))
        .await.expect("primitive upsert").check().expect("primitive upsert statement");
        let mut response = db
            .query(format!("SELECT kind, target, noun, last_error FROM {TABLE};"))
            .await.expect("read primitive").check().expect("read primitive statement");
        let rows: Vec<serde_json::Value> = response.take(0).expect("decode primitive");
        assert_eq!(rows.len(), 1, "基本体错误必须真实落库: {rows:?}");
        assert_eq!(rows[0]["kind"], PRIMITIVE);
        assert_eq!(rows[0]["target"], "24381/38635");
        assert_eq!(rows[0]["noun"], "NCYL");
        assert!(
            rows[0]["last_error"]
                .as_str()
                .is_some_and(|error| error.contains("DIAM=0") && error.contains("HEIG=0")),
            "尺寸诊断必须跟记录一起落库: {rows:?}"
        );
        db.query(render_clear_kind(PRIMITIVE, "24381/38635"))
            .await.expect("clear primitive").check().expect("clear primitive statement");
        let mut response = db
            .query(format!("SELECT target FROM {TABLE};"))
            .await.expect("recount primitive").check().expect("recount primitive statement");
        let remaining: Vec<serde_json::Value> = response.take(0).expect("decode primitive remaining");
        assert!(remaining.is_empty(), "基本体恢复后必须销账: {remaining:?}");
        db.query(render_equip_floor_miss_upsert("pe:24381_46895", "EQUI", "no_floor_below"))
        .await.expect("floor miss upsert 1").check().expect("floor miss upsert statement 1");
        db.query(render_equip_floor_miss_upsert("pe:24381_46895", "EQUI", "no_floor_below"))
        .await.expect("floor miss upsert 2").check().expect("floor miss upsert statement 2");
        let mut response = db
            .query(format!("SELECT kind, target, noun, occurrences, last_error FROM {TABLE};"))
            .await.expect("read floor miss").check().expect("read floor miss statement");
        let rows: Vec<serde_json::Value> = response.take(0).expect("decode floor miss");
        assert_eq!(rows.len(), 1, "同一设备只占一行: {rows:?}");
        assert_eq!(rows[0]["kind"], EQUIP_FLOOR_MISS);
        assert_eq!(rows[0]["target"], "pe:24381_46895");
        assert_eq!(rows[0]["noun"], "EQUI");
        assert_eq!(rows[0]["occurrences"], 2, "计数必须累加");
        assert_eq!(rows[0]["last_error"], "no_floor_below");
        db.query(render_clear_kind(EQUIP_FLOOR_MISS, "pe:24381_46895"))
            .await.expect("clear floor miss").check().expect("clear floor miss statement");
        let mut response = db
            .query(format!("SELECT target FROM {TABLE};"))
            .await.expect("recount floor miss").check().expect("recount floor miss statement");
        let remaining: Vec<serde_json::Value> = response.take(0).expect("decode floor miss remaining");
        assert!(remaining.is_empty(), "挂上楼板后必须销账: {remaining:?}");
    }
}
