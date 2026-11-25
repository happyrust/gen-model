//! `/api/v1/pbs/*`：PBS 树的重建与读取（计划 `.planning/2026-11-25-pbs-tree` Phase 3）。
//!
//! - `POST /rebuild`：占门、开回执、后台跑 [`pbs_rebuild::run`]，202 立即返回；进度在 `/health.pbs`。
//! - `GET /roots`、`/children?parent=pbs:<id>`、`/ancestors?refno=<a_b|a/b>`：逐层读。重建进行中三条都回空、
//!   带 `rebuilding: true`，免得读到半棵。
//!
//! vendor 生成的节点 id 都是字符串：根是 `pbs:⟨0⟩`（不是数字 `pbs:0`），构件是 `pbs:⟨a_b⟩`，骨架是名字的哈希串；
//! 查询一律 `type::thing('pbs', $id)` 配字符串。父子边的 id 是 `pbs_owner:[父, 序号]`，边上没有 `order_num` 字段，
//! 排序取 `record::id(id)[1]`；落库的 `children_cnt` 不可信（骨架一律 0），读时现算。
//! 读查询都带显式 `db` 参数（生产传 `SUL_DB`），供 `mem://` 隔离测试。

use std::collections::HashSet;
use std::path::Path;

use axum::Json;
use axum::extract::Query;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use super::ApiError;
use crate::fast_model::pbs_rebuild::{self, PbsRun};

/// 两份配置表的位置：vendor 按进程工作目录的相对路径打开，准入时按同一个路径查。
const PBS_RESOURCES: [&str; 2] = ["resource/ssc_level.xlsx", "resource/专业分类.xlsx"];

/// 根节点 `pbs:⟨0⟩` 的 id；`roots` 就是它的直接子。
const ROOT_ID: &str = "0";

const ANCESTOR_DEPTH_LIMIT: usize = 64;

/// 服务端算好的节点类别（前端不猜）：房间 = 房间段建的节点（FRMW、有 refno、id 是房间码的哈希）；
/// 构件节点的 id 就是 refno，支吊架下的框架 FRMW 也是构件；没有 refno 的是骨架与专业节点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PbsNodeKind {
    Fixed,
    Room,
    Element,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PbsNode {
    /// `pbs:<id>`，就是 `children` 的 `parent` 参数
    pub id: String,
    pub name: String,
    pub noun: Option<String>,
    /// `a_b`
    pub refno: Option<String>,
    pub children_cnt: u64,
    pub kind: PbsNodeKind,
}

/// 构件 → 根的祖先链，根在前。虚根 `pbs:⟨0⟩`（`/*`）不在里面：第一个是 `roots` 里的那一个。
/// `complete = false` = 上溯到半路断了（节点没有父边或父节点不在），给的是能走到的那一截。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct PbsPath {
    pub path: Vec<PbsNode>,
    pub complete: bool,
}

#[derive(Debug, Deserialize)]
struct NodeRow {
    id: String,
    name: Option<String>,
    noun: Option<String>,
    refno: Option<String>,
    children_cnt: Option<u64>,
}

impl NodeRow {
    fn into_node(self) -> PbsNode {
        let refno = self.refno.as_deref().and_then(normalize_refno);
        let kind = match (&refno, self.noun.as_deref()) {
            (Some(refno), Some("FRMW")) if *refno != self.id => PbsNodeKind::Room,
            (Some(_), _) => PbsNodeKind::Element,
            (None, _) => PbsNodeKind::Fixed,
        };
        PbsNode {
            id: format!("pbs:{}", self.id),
            name: self.name.unwrap_or_default(),
            noun: self.noun,
            refno,
            children_cnt: self.children_cnt.unwrap_or(0),
            kind,
        }
    }
}

#[derive(Debug, Deserialize)]
struct NodeWithParentRow {
    #[serde(flatten)]
    node: NodeRow,
    parent: Option<String>,
}

/// `a_b` / `a/b` / 前导 `=` / 带表名前缀的写法 → `a_b`；不是 refno 形状回 `None`。
fn normalize_refno(raw: &str) -> Option<String> {
    let bare = raw.trim().rsplit(':').next()?.trim_matches(|c| matches!(c, '⟨' | '⟩' | '`' | '=' | ' '));
    let (head, tail) = bare.split_once(['_', '/'])?;
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    (digits(head) && digits(tail)).then(|| format!("{head}_{tail}"))
}

/// `pbs:<id>`（id 可以带 `⟨⟩` 或反引号）→ 裸 id；别的表、空 id 回 `None`。
fn parse_pbs_id(raw: &str) -> Option<String> {
    let id = raw.trim().strip_prefix("pbs:")?;
    let id = id.trim_matches(|c| matches!(c, '⟨' | '⟩' | '`'));
    (!id.is_empty()).then(|| id.to_owned())
}

fn missing_resources(base: &Path) -> Vec<&'static str> {
    PBS_RESOURCES
        .iter()
        .copied()
        .filter(|resource| !base.join(resource).is_file())
        .collect()
}

/// `parent` 的直接子，按边 id 里的序号升序。
pub(crate) async fn children_on(db: &Surreal<Any>, parent_id: &str) -> anyhow::Result<Vec<PbsNode>> {
    let mut response = db
        .query(
            "LET $parent = type::thing('pbs', $parent_id); \
             SELECT \
               <string> record::id(in) AS id, \
               in.name AS name, \
               in.noun AS noun, \
               (IF in.refno = NONE OR in.refno = NULL THEN NONE ELSE <string> in.refno END) AS refno, \
               array::len(in<-pbs_owner) AS children_cnt, \
               record::id(id)[1] AS order_num \
             FROM $parent<-pbs_owner \
             ORDER BY order_num ASC;",
        )
        .bind(("parent_id", parent_id.to_owned()))
        .await?
        .check()?;
    let rows: Vec<NodeRow> = response.take(1)?;
    Ok(rows.into_iter().map(NodeRow::into_node).collect())
}

/// 一个节点本身，连同它的父（多父时取任一条）。节点不在回 `None`。
async fn node_with_parent_on(
    db: &Surreal<Any>,
    id: &str,
) -> anyhow::Result<Option<(PbsNode, Option<String>)>> {
    let mut response = db
        .query(
            "LET $node = type::thing('pbs', $node_id); \
             SELECT \
               <string> record::id(id) AS id, \
               name, \
               noun, \
               (IF refno = NONE OR refno = NULL THEN NONE ELSE <string> refno END) AS refno, \
               array::len(<-pbs_owner) AS children_cnt, \
               (SELECT VALUE <string> record::id(out) FROM $node->pbs_owner LIMIT 1)[0] AS parent \
             FROM $node;",
        )
        .bind(("node_id", id.to_owned()))
        .await?
        .check()?;
    let rows: Vec<NodeWithParentRow> = response.take(1)?;
    Ok(rows
        .into_iter()
        .next()
        .map(|row| (row.node.into_node(), row.parent)))
}

/// 从 `pbs:⟨refno⟩` 沿 `->pbs_owner` 上溯到虚根。构件不在 PBS 树里回 `None`；成环、超深报错。
pub(crate) async fn ancestors_on(db: &Surreal<Any>, refno: &str) -> anyhow::Result<Option<PbsPath>> {
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut complete = false;
    let mut next = Some(refno.to_owned());
    while let Some(id) = next.take() {
        if id == ROOT_ID {
            complete = true;
            break;
        }
        if !seen.insert(id.clone()) {
            anyhow::bail!("PBS 祖先链在 pbs:{id} 处成环");
        }
        if chain.len() >= ANCESTOR_DEPTH_LIMIT {
            anyhow::bail!("PBS 祖先链超过 {ANCESTOR_DEPTH_LIMIT} 层");
        }
        let Some((node, parent)) = node_with_parent_on(db, &id).await? else {
            if chain.is_empty() {
                return Ok(None);
            }
            break;
        };
        chain.push(node);
        next = parent;
    }
    chain.reverse();
    Ok(Some(PbsPath {
        path: chain,
        complete,
    }))
}

fn read_failed(error: anyhow::Error) -> ApiError {
    ApiError::coded(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        format!("读 PBS 树失败: {error:#}"),
    )
}

/// POST /api/v1/pbs/rebuild — 全量重建 PBS 树（先清后建）。只同步做准入与占门，好立刻回 202 / 409 / 503；
/// 六段在后台跑，每一步做了什么看 `/health.pbs.reinit`。
pub async fn pbs_rebuild() -> Result<impl IntoResponse, ApiError> {
    if !crate::options::store_mode().is_durable() {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "unsupported",
            "Mem 档（AIOS_STORE_MODE=mem）的库在进程里，PBS 树与回执都活不过重启，不支持重建",
        ));
    }
    let Some(db_option) = pbs_rebuild::installed_db_option() else {
        return Err(ApiError::service_unavailable(
            "not_ready",
            "启动还没走到存配置那一步（或进程不是经 run_app 起来的），稍后再试",
        ));
    };
    let cwd = std::env::current_dir().unwrap_or_default();
    let missing = missing_resources(&cwd);
    if !missing.is_empty() {
        return Err(ApiError::service_unavailable(
            "resource_missing",
            format!(
                "缺 PBS 配置表：{}（按进程工作目录 {} 找）",
                missing.join("、"),
                cwd.display()
            ),
        ));
    }
    let Some(ticket) = pbs_rebuild::try_begin() else {
        return Err(ApiError::coded(
            StatusCode::CONFLICT,
            "updating",
            "PBS 树正在重建，等这一趟走完再试",
        ));
    };
    let run = PbsRun::open(pbs_rebuild::TRIGGER_API);
    tokio::spawn(pbs_rebuild::run(ticket, run, db_option.clone()));
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "status": "accepted",
            "phase": "clear",
            "progress_in": "/api/v1/health -> pbs",
        })),
    ))
}

/// GET /api/v1/pbs/roots — 虚根 `pbs:⟨0⟩` 的直接子。
pub async fn pbs_roots() -> Result<Json<Value>, ApiError> {
    if pbs_rebuild::is_running() {
        return Ok(Json(json!({ "nodes": [], "rebuilding": true })));
    }
    let nodes = children_on(&aios_core::SUL_DB, ROOT_ID)
        .await
        .map_err(read_failed)?;
    Ok(Json(json!({ "nodes": nodes, "rebuilding": false })))
}

#[derive(Debug, Deserialize)]
pub struct PbsChildrenQuery {
    parent: String,
}

/// GET /api/v1/pbs/children?parent=pbs:<id> — 一层子节点。
pub async fn pbs_children(Query(query): Query<PbsChildrenQuery>) -> Result<Json<Value>, ApiError> {
    let parent = parse_pbs_id(&query.parent)
        .ok_or_else(|| ApiError::bad_request(format!("parent 要写成 pbs:<id>，收到 {}", query.parent)))?;
    if pbs_rebuild::is_running() {
        return Ok(Json(json!({ "nodes": [], "rebuilding": true })));
    }
    let nodes = children_on(&aios_core::SUL_DB, &parent)
        .await
        .map_err(read_failed)?;
    Ok(Json(json!({ "nodes": nodes, "rebuilding": false })))
}

#[derive(Debug, Deserialize)]
pub struct PbsAncestorsQuery {
    refno: String,
}

/// GET /api/v1/pbs/ancestors?refno=<a_b|a/b> — 构件 → 根的祖先链（根在前）。不在 PBS 树里回 404。
pub async fn pbs_ancestors(Query(query): Query<PbsAncestorsQuery>) -> Result<Json<Value>, ApiError> {
    let refno = normalize_refno(&query.refno)
        .ok_or_else(|| ApiError::bad_request(format!("refno 要写成 a_b 或 a/b，收到 {}", query.refno)))?;
    if pbs_rebuild::is_running() {
        return Ok(Json(json!({ "path": [], "complete": false, "rebuilding": true })));
    }
    match ancestors_on(&aios_core::SUL_DB, &refno).await {
        Ok(Some(found)) => Ok(Json(json!({
            "path": found.path,
            "complete": found.complete,
            "rebuilding": false,
        }))),
        Ok(None) => Err(ApiError::not_found(format!("构件 {refno} 不在 PBS 树里"))),
        Err(error) => Err(read_failed(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn mem_db(name: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("new isolated memory database");
        db.use_ns("pbs_api").use_db(name).await.expect("fixture namespace and database");
        db
    }

    /// 按 vendor 的写法种一棵小树：字符串 id、`pbs_owner:[父, 序号]` 的边、落库的 children_cnt 不可信。
    /// 虚根 0 → 一号机组(10) → { 厂房(12, 序号 1), 房间 R710(9001，id 是房间码的哈希、refno 24381_7, 序号 0)
    /// → { 构件 24383_68481, 支吊架 24383_300 → 框架 FRMW 24383_301 } }；另有一个孤儿构件 24383_99（节点在，父边没写进去）。
    async fn seeded(name: &str) -> Surreal<Any> {
        let db = mem_db(name).await;
        db.query(
            "CREATE pbs:⟨0⟩ SET name = '/*', children_cnt = 1; \
             CREATE pbs:⟨10⟩ SET name = '一号机组', children_cnt = 0; \
             CREATE pbs:⟨12⟩ SET name = '厂房', children_cnt = 0; \
             CREATE pbs:⟨9001⟩ SET name = 'R710', noun = 'FRMW', refno = '24381_7', children_cnt = 0; \
             CREATE pbs:⟨24383_68481⟩ SET name = '/1RX-PIPE-001', noun = 'BRAN', refno = '24383_68481', children_cnt = 0; \
             CREATE pbs:⟨24383_300⟩ SET name = '/1RB04-MSUP-E0026', noun = 'STRU', refno = '24383_300'; \
             CREATE pbs:⟨24383_301⟩ SET name = '/1RB04-MSUP-E0026-FRMW1', noun = 'FRMW', refno = '24383_301'; \
             CREATE pbs:⟨24383_99⟩ SET name = '孤儿', noun = 'EQUI', refno = '24383_99'; \
             RELATE pbs:⟨10⟩->pbs_owner:[pbs:⟨0⟩, 0]->pbs:⟨0⟩; \
             RELATE pbs:⟨12⟩->pbs_owner:[pbs:⟨10⟩, 1]->pbs:⟨10⟩; \
             RELATE pbs:⟨9001⟩->pbs_owner:[pbs:⟨10⟩, 0]->pbs:⟨10⟩; \
             RELATE pbs:⟨24383_68481⟩->pbs_owner:[pbs:⟨9001⟩, 0]->pbs:⟨9001⟩; \
             RELATE pbs:⟨24383_300⟩->pbs_owner:[pbs:⟨9001⟩, 1]->pbs:⟨9001⟩; \
             RELATE pbs:⟨24383_301⟩->pbs_owner:[pbs:⟨24383_300⟩, 0]->pbs:⟨24383_300⟩;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        db
    }

    #[tokio::test]
    async fn children_are_ordered_by_edge_sequence_with_live_counts_and_kinds() {
        let db = seeded("children").await;
        let roots = children_on(&db, ROOT_ID).await.unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].id, "pbs:10");
        assert_eq!(roots[0].children_cnt, 2, "现算，不读落库的 0");
        assert_eq!(roots[0].kind, PbsNodeKind::Fixed);

        let level = children_on(&db, "10").await.unwrap();
        let ids: Vec<&str> = level.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(ids, ["pbs:9001", "pbs:12"], "按边 id 里的序号排");
        assert_eq!(level[0].kind, PbsNodeKind::Room);
        assert_eq!(level[0].refno.as_deref(), Some("24381_7"));
        assert_eq!(level[0].children_cnt, 2);
        assert_eq!(level[1].kind, PbsNodeKind::Fixed);

        let in_room = children_on(&db, "9001").await.unwrap();
        let kinds: Vec<(Option<&str>, PbsNodeKind)> =
            in_room.iter().map(|node| (node.noun.as_deref(), node.kind)).collect();
        assert_eq!(kinds, [(Some("BRAN"), PbsNodeKind::Element), (Some("STRU"), PbsNodeKind::Element)]);
        let frame = children_on(&db, "24383_300").await.unwrap();
        assert_eq!(
            (frame[0].noun.as_deref(), frame[0].kind),
            (Some("FRMW"), PbsNodeKind::Element),
            "支吊架下的框架是构件：id 就是 refno，不是房间段建的房间节点"
        );
        assert_eq!(children_on(&db, "24383_68481").await.unwrap(), Vec::new());
        assert_eq!(children_on(&db, "没有这个").await.unwrap(), Vec::new());
    }

    #[tokio::test]
    async fn ancestors_run_from_the_root_level_down_to_the_element() {
        let db = seeded("ancestors").await;
        let found = ancestors_on(&db, "24383_68481").await.unwrap().expect("在树里");
        let ids: Vec<&str> = found.path.iter().map(|node| node.id.as_str()).collect();
        assert_eq!(ids, ["pbs:10", "pbs:9001", "pbs:24383_68481"], "根在前，虚根不在里面");
        assert!(found.complete);

        assert_eq!(ancestors_on(&db, "1_1").await.unwrap(), None, "不在树里");
        let orphan = ancestors_on(&db, "24383_99").await.unwrap().expect("节点在");
        assert_eq!(orphan.path.len(), 1);
        assert!(!orphan.complete, "没有父边，上溯断了");
    }

    #[tokio::test]
    async fn a_cycle_in_the_owner_edges_is_reported_not_looped() {
        let db = seeded("cycle").await;
        db.query("RELATE pbs:⟨10⟩->pbs_owner:[pbs:⟨24383_68481⟩, 0]->pbs:⟨24383_68481⟩; DELETE pbs_owner:[pbs:⟨0⟩, 0];")
            .await
            .unwrap()
            .check()
            .unwrap();
        let error = ancestors_on(&db, "24383_68481").await.unwrap_err();
        assert!(error.to_string().contains("成环"), "{error:#}");
    }

    #[test]
    fn refno_and_parent_parameters_accept_the_usual_spellings() {
        assert_eq!(normalize_refno("24383_68481").as_deref(), Some("24383_68481"));
        assert_eq!(normalize_refno("24383/68481").as_deref(), Some("24383_68481"));
        assert_eq!(normalize_refno(" =24383/68481 ").as_deref(), Some("24383_68481"));
        assert_eq!(normalize_refno("pe:⟨24383_68481⟩").as_deref(), Some("24383_68481"));
        assert_eq!(normalize_refno("24383"), None);
        assert_eq!(normalize_refno("a_b"), None);

        assert_eq!(parse_pbs_id("pbs:12").as_deref(), Some("12"));
        assert_eq!(parse_pbs_id("pbs:⟨24383_68481⟩").as_deref(), Some("24383_68481"));
        assert_eq!(parse_pbs_id("pe:12"), None, "只收 pbs 表");
        assert_eq!(parse_pbs_id("pbs:"), None);
        assert_eq!(parse_pbs_id("12"), None);
    }

    #[test]
    fn missing_resources_are_named_relative_to_the_working_directory() {
        let dir = std::env::temp_dir().join(format!("pbs-resources-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("resource")).unwrap();
        assert_eq!(missing_resources(&dir), PBS_RESOURCES.to_vec());
        std::fs::write(dir.join("resource/ssc_level.xlsx"), b"x").unwrap();
        assert_eq!(missing_resources(&dir), vec!["resource/专业分类.xlsx"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn both_health_bodies_carry_the_pbs_section() {
        let handlers = include_str!("handlers.rs");
        assert_eq!(
            handlers
                .matches("\"pbs\": crate::fast_model::pbs_rebuild::health(),")
                .count(),
            2,
            "/health 的两套响应体（连上 / 连不上库）都要有 pbs 段：部署面板按 m.h.pbs 读"
        );
    }

    #[test]
    fn the_four_routes_are_mounted() {
        let router = include_str!("mod.rs");
        for route in [
            ".route(\"/api/v1/pbs/rebuild\", post(pbs::pbs_rebuild))",
            ".route(\"/api/v1/pbs/roots\", get(pbs::pbs_roots))",
            ".route(\"/api/v1/pbs/children\", get(pbs::pbs_children))",
            ".route(\"/api/v1/pbs/ancestors\", get(pbs::pbs_ancestors))",
        ] {
            assert!(router.contains(route), "没挂：{route}");
        }
    }
}
