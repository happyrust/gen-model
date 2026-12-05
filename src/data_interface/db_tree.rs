//! SurrealDB-backed model-tree and name search queries for the Web API (`?source=db`).
//!
//! Reads persisted `MDB` / `pe` / `pe_owner` tables from `SUL_DB`. Intended for
//! durable deployments (`store_mode = rocksdb`); in-memory / read-through mode
//! does not persist element tables and returns [`DbTreeError::NotDurable`].

use aios_core::rs_surreal::IndexedResultsSerdeExt;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

use aios_core::pdms_types::{EleOperation, EleTreeNode};
use aios_core::{DBType, RefU64, RefnoEnum};
use serde::Deserialize;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

use crate::data_interface::mdb_membership::ISOD_STYP;

/// Maximum ancestor chain depth returned by [`db_tree_ancestors_on`].
const MAX_ANCESTOR_DEPTH: usize = 64;
/// Maximum candidates scanned per prefix query when paging [`db_search_names_on`].
const MAX_DB_SEARCH_WINDOW: usize = 2500;

/// Data source selected for `/api/v1/tree/*` and `/api/v1/search`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TreeSource {
    /// Read E3D SYS/DESI/ISOD database files directly via `e3d-io` (`DirectTreeService`).
    #[default]
    Direct,
    /// Query persisted `MDB` / `pe` / `pe_owner` records in SurrealDB (`SUL_DB`).
    Db,
}

impl TreeSource {
    /// Parses the `?source=` query parameter. Empty or omitted defaults to [`Self::Direct`].
    pub fn parse(raw: Option<&str>) -> Result<Self, String> {
        let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(Self::Direct);
        };
        if raw.eq_ignore_ascii_case("direct") || raw.eq_ignore_ascii_case("e3d") {
            return Ok(Self::Direct);
        }
        if raw.eq_ignore_ascii_case("db")
            || raw.eq_ignore_ascii_case("database")
            || raw.eq_ignore_ascii_case("surreal")
        {
            return Ok(Self::Db);
        }
        Err(format!(
            "source 只接受 direct / e3d / db / database: {raw}"
        ))
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Db => "db",
        }
    }
}

/// Domain error returned by SurrealDB tree queries so the HTTP layer can map
/// missing nodes to `404` and non-durable `mem` mode to `422 precondition`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbTreeError {
    NotDurable,
    NotFound(RefU64),
}

impl fmt::Display for DbTreeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotDurable => write!(
                f,
                "当前服务运行在内存（read-through）存储模式，未持久化 pe / pe_owner 表，无法使用数据库查询接口；请切换为 E3D 项目数据或启用 rocksdb 存储模式"
            ),
            Self::NotFound(refno) => {
                write!(f, "数据库中不存在元素 {}（或已删除）", RefnoEnum::from(*refno).to_pdms_str())
            }
        }
    }
}

impl std::error::Error for DbTreeError {}

/// Ensures the current store mode persists `pe` / `pe_owner` element tables.
pub fn ensure_db_tree_available() -> Result<(), DbTreeError> {
    if crate::options::store_mode().is_durable() {
        Ok(())
    } else {
        Err(DbTreeError::NotDurable)
    }
}

/// One tree node read from SurrealDB together with its resolved `dbnum`.
#[derive(Debug, Clone)]
pub struct DbTreeNode {
    pub node: EleTreeNode,
    pub dbnum: Option<u32>,
}

/// One name search hit returned by [`db_search_names_on`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbSearchHit {
    pub name: String,
    pub refno: RefnoEnum,
    pub dbnum: u32,
    pub noun: String,
}

#[derive(Debug, Deserialize)]
struct RawDbTreeRow {
    refno: RefnoEnum,
    #[serde(default)]
    noun: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    owner: Option<RefnoEnum>,
    #[serde(default)]
    dbnum: Option<i64>,
    #[serde(default)]
    edge_order: Option<i64>,
    #[serde(default)]
    children_count: Option<u64>,
    #[serde(default)]
    op: Option<EleOperation>,
    #[serde(default)]
    status_code: Option<String>,
}

impl RawDbTreeRow {
    fn into_db_tree_node(self, fallback_order: usize) -> DbTreeNode {
        let noun = self.noun.unwrap_or_default().trim().to_string();
        let mut name = self.name.unwrap_or_default().trim().to_string();
        if name.is_empty() && !noun.is_empty() {
            name.clone_from(&noun);
        }
        let dbnum = self.dbnum.and_then(|value| u32::try_from(value).ok());
        let order = self
            .edge_order
            .and_then(|value| u16::try_from(value).ok())
            .unwrap_or_else(|| u16::try_from(fallback_order).unwrap_or(u16::MAX));
        let children_count = self
            .children_count
            .and_then(|value| u16::try_from(value).ok())
            .unwrap_or(0);
        DbTreeNode {
            node: EleTreeNode {
                refno: self.refno,
                noun,
                name,
                owner: self.owner.unwrap_or_default(),
                order,
                children_count,
                op: self.op.unwrap_or_default(),
                mod_cnt: None,
                children_updated: None,
                status_code: self.status_code,
            },
            dbnum,
        }
    }
}

const MDB_ELEMENT_DBNOS_SQL: &str = r#"
    RETURN (
        SELECT dbnos, array::len(dbnos) AS n
        FROM (
            SELECT (
                SELECT VALUE DBNO
                FROM CURD.refno
                WHERE type::string(STYP) IN $element_db_types
            ) AS dbnos
            FROM MDB
            WHERE NAME = $mdb
        )
        ORDER BY n DESC
        LIMIT 1
    )[0].dbnos ?? [];
"#;

/// Queries root nodes (`SITE`, `APPLDW`, `GPWL`) under the MDB's element databases
/// plus optional `extra_dbnums` directly from SurrealDB.
pub async fn db_tree_roots_on(
    db: &Surreal<Any>,
    mdb: &str,
    nouns: &[String],
    extra_dbnums: &[u32],
) -> anyhow::Result<Vec<DbTreeNode>> {
    let mdb_name = aios_core::helper::to_e3d_name(mdb).into_owned();
    let wanted_nouns: Vec<String> = if nouns.is_empty() {
        vec!["SITE".to_string()]
    } else {
        nouns.iter().map(|n| n.trim().to_ascii_uppercase()).collect()
    };
    let element_db_types = vec![
        u8::from(DBType::DESI).to_string(),
        ISOD_STYP.to_string(),
        "DESI".to_string(),
        "ISOD".to_string(),
    ];

    let mut resp = db
        .query(MDB_ELEMENT_DBNOS_SQL)
        .bind(("mdb", mdb_name))
        .bind(("element_db_types", element_db_types))
        .await?
        .check()?;
    let dbnos: Vec<u32> = resp.take(0)?;

    let mut out = Vec::new();
    let mut seen_refnos: HashSet<RefU64> = HashSet::new();

    #[derive(Debug, Deserialize)]
    struct WorldRow {
        id: RefnoEnum,
        #[serde(default)]
        dbnum: Option<i64>,
    }

    let mut worlds: Vec<WorldRow> = if !dbnos.is_empty() {
        let dbnos_i64: Vec<i64> = dbnos.iter().map(|&d| i64::from(d)).collect();
        let mut world_resp = db
            .query(
                "SELECT id, dbnum FROM pe WHERE noun = 'WORL' AND dbnum IN $dbnos AND deleted != true;",
            )
            .bind(("dbnos", dbnos_i64))
            .await?
            .check()?;
        world_resp.take_serde(0)?
    } else {
        // 部分设计库单独初始化但尚未解析 SYST/MDB 时，回退查库中已写入的 WORL 根。
        let mut world_resp = db
            .query("SELECT id, dbnum FROM pe WHERE noun = 'WORL' AND deleted != true;")
            .await?
            .check()?;
        world_resp.take_serde(0)?
    };

    if !dbnos.is_empty() {
        let order_index: HashMap<u32, usize> = dbnos
            .iter()
            .enumerate()
            .map(|(idx, &dbnum)| (dbnum, idx))
            .collect();
        worlds.sort_by_key(|row| {
            row.dbnum
                .and_then(|d| u32::try_from(d).ok())
                .and_then(|d| order_index.get(&d).copied())
                .unwrap_or(usize::MAX)
        });
    } else {
        worlds.sort_by_key(|row| {
            row.dbnum
                .and_then(|d| u32::try_from(d).ok())
                .unwrap_or(u32::MAX)
        });
    }

    for world in worlds {
        let world_key = world.id.refno().to_pe_key();
        let sql = format!(
            r#"
                SELECT
                    in.refno AS refno,
                    in.noun ?? '' AS noun,
                    in.name ?? '' AS name,
                    in.owner AS owner,
                    in.dbnum AS dbnum,
                    record::id(id)[1] AS edge_order,
                    in.op ?? 0 AS op,
                    in.status_code AS status_code,
                    array::len((SELECT VALUE id FROM in<-pe_owner WHERE in.id != NONE AND record::exists(in.id) AND in.deleted != true)) AS children_count
                FROM {world_key}<-pe_owner
                WHERE in.id != NONE
                  AND record::exists(in.id)
                  AND in.deleted != true
                  AND in.noun IN $nouns;
                "#
        );
        let mut child_resp = db
            .query(sql)
            .bind(("nouns", wanted_nouns.clone()))
            .await?
            .check()?;
        let mut rows: Vec<RawDbTreeRow> = child_resp.take_serde(0)?;
        rows.sort_by_key(|row| row.edge_order.unwrap_or(i64::MAX));
        for (idx, row) in rows.into_iter().enumerate() {
            let converted = row.into_db_tree_node(idx);
            if seen_refnos.insert(converted.node.refno.refno()) {
                out.push(converted);
            }
        }
    }

    if !extra_dbnums.is_empty() {
        let extra_i64: Vec<i64> = extra_dbnums.iter().map(|&d| i64::from(d)).collect();
        let mut extra_resp = db
            .query(
                r#"
                SELECT
                    refno,
                    noun,
                    name,
                    owner,
                    dbnum,
                    op ?? 0 AS op,
                    status_code,
                    array::len((SELECT VALUE id FROM <-pe_owner WHERE in.id != NONE AND record::exists(in.id) AND in.deleted != true)) AS children_count
                FROM pe
                WHERE noun IN $nouns
                  AND dbnum IN $extra
                  AND deleted != true;
                "#,
            )
            .bind(("nouns", wanted_nouns))
            .bind(("extra", extra_i64))
            .await?
            .check()?;
        let rows: Vec<RawDbTreeRow> = extra_resp.take_serde(0)?;
        for (idx, row) in rows.into_iter().enumerate() {
            let converted = row.into_db_tree_node(idx);
            if seen_refnos.insert(converted.node.refno.refno()) {
                out.push(converted);
            }
        }
    }

    for (order, item) in out.iter_mut().enumerate() {
        item.node.order = u16::try_from(order).unwrap_or(u16::MAX);
    }
    Ok(out)
}

/// Queries direct children of `parent` from `pe_owner` in SurrealDB, preserving stored slot order.
pub async fn db_tree_children_on(
    db: &Surreal<Any>,
    parent: RefU64,
) -> anyhow::Result<Vec<DbTreeNode>> {
    let parent_key = parent.to_pe_key();
    let exists_sql = format!(
        "SELECT VALUE id FROM {parent_key} WHERE deleted != true LIMIT 1;"
    );
    let mut exists_resp = db.query(exists_sql).await?.check()?;
    let existing: Vec<RefnoEnum> = exists_resp.take(0)?;
    if existing.is_empty() {
        return Err(DbTreeError::NotFound(parent).into());
    }

    let sql = format!(
        r#"
        SELECT
            in.refno AS refno,
            in.noun ?? '' AS noun,
            in.name ?? '' AS name,
            in.owner AS owner,
            in.dbnum AS dbnum,
            record::id(id)[1] AS edge_order,
            in.op ?? 0 AS op,
            in.status_code AS status_code,
            array::len((SELECT VALUE id FROM in<-pe_owner WHERE in.id != NONE AND record::exists(in.id) AND in.deleted != true)) AS children_count
        FROM {parent_key}<-pe_owner
        WHERE in.id != NONE
          AND record::exists(in.id)
          AND in.deleted != true;
        "#
    );
    let mut resp = db.query(sql).await?.check()?;
    let mut rows: Vec<RawDbTreeRow> = resp.take_serde(0)?;
    rows.sort_by_key(|row| row.edge_order.unwrap_or(i64::MAX));
    Ok(rows
        .into_iter()
        .enumerate()
        .map(|(idx, row)| row.into_db_tree_node(idx))
        .collect())
}

/// Walks the `pe.owner` chain from `start` up to the root (`WORL`).
/// Returns `start` first, matching `/api/v1/tree/ancestors`.
pub async fn db_tree_ancestors_on(
    db: &Surreal<Any>,
    start: RefU64,
) -> anyhow::Result<Vec<RefnoEnum>> {
    let indexed =
        match crate::data_interface::tree_idx::indexed_ancestor_refnos_on(db, start).await {
            Ok(indexed) => indexed.filter(|indexed| indexed.len() < MAX_ANCESTOR_DEPTH),
            Err(error) => {
                log::warn!("[tree_idx] 按索引取 {start} 的祖先出错，改沿 owner 走: {error:#}");
                None
            }
        };
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = Some(RefnoEnum::from(start));
    match indexed {
        // 索引里有它，它就是没删的元素。库里那一段链直接用；从顶起接着沿 `pe.owner` 往上读，
        // 顶上的 WORL、库里没有的属主不在索引的键里，照原样补上。
        Some(indexed) => {
            if let Some((top, below)) = indexed.split_last() {
                for refno in below {
                    chain.push(RefnoEnum::from(*refno));
                    seen.insert(*refno);
                }
                cursor = Some(RefnoEnum::from(*top));
            }
        }
        None => {
            let start_key = start.to_pe_key();
            let exists_sql = format!(
                "SELECT VALUE id FROM {start_key} WHERE deleted != true LIMIT 1;"
            );
            let mut exists_resp = db.query(exists_sql).await?.check()?;
            let existing: Vec<RefnoEnum> = exists_resp.take(0)?;
            if existing.is_empty() {
                return Err(DbTreeError::NotFound(start).into());
            }
        }
    }

    while let Some(current) = cursor {
        if chain.len() >= MAX_ANCESTOR_DEPTH {
            break;
        }
        let pe_key = current.refno().to_pe_key();
        let sql = format!(
            r#"
            SELECT VALUE [
                id,
                owner,
                owner.owner,
                owner.owner.owner,
                owner.owner.owner.owner,
                owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner,
                owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner.owner
            ]
            FROM ONLY {pe_key};
            "#
        );
        let mut resp = db.query(sql).await?.check()?;
        let hops: Vec<Option<RefnoEnum>> = resp.take(0)?;
        if hops.is_empty() {
            break;
        }

        let mut hop_count = 0usize;
        let mut last_added: Option<RefnoEnum> = None;
        let mut stopped = false;
        for maybe_refno in hops {
            hop_count += 1;
            let Some(refno) = maybe_refno else {
                stopped = true;
                break;
            };
            if refno.refno().0 == 0 || !seen.insert(refno.refno()) {
                stopped = true;
                break;
            }
            chain.push(refno);
            last_added = Some(refno);
            if chain.len() >= MAX_ANCESTOR_DEPTH {
                stopped = true;
                break;
            }
        }
        if stopped || hop_count < 16 {
            break;
        }
        let Some(tail) = last_added else {
            break;
        };
        let tail_key = tail.refno().to_pe_key();
        let mut next_resp = db
            .query(format!("SELECT VALUE owner FROM {tail_key} LIMIT 1;"))
            .await?
            .check()?;
        let next_owner: Vec<Option<RefnoEnum>> = next_resp.take(0)?;
        cursor = next_owner
            .into_iter()
            .flatten()
            .next()
            .filter(|r| r.refno().0 != 0 && !seen.contains(&r.refno()));
    }

    if chain.is_empty() {
        chain.push(RefnoEnum::from(start));
    }
    Ok(chain)
}

#[derive(Debug, Deserialize)]
struct RawDbSearchRow {
    id: RefnoEnum,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    noun: Option<String>,
    #[serde(default)]
    dbnum: Option<i64>,
}

/// Prefix range scan against `pe.name` (`name >= $lo AND name < $hi`), returning
/// `(page_items, total_found_in_window, truncated)`.
///
/// Uses index-friendly range bounds (matching `plant-ui-data::search_names_by_prefix`)
/// rather than `string::contains`, avoiding full table scans on large `pe` tables.
pub async fn db_search_names_on(
    db: &Surreal<Any>,
    query: &str,
    limit: usize,
    cursor: usize,
) -> anyhow::Result<(Vec<DbSearchHit>, usize, bool)> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok((Vec::new(), 0, false));
    }

    let limit = limit.clamp(1, 500);
    let scan_limit = cursor
        .saturating_add(limit)
        .saturating_add(1)
        .min(MAX_DB_SEARCH_WINDOW);

    let slash_prefix = aios_core::helper::to_e3d_name(trimmed).into_owned();
    let mut prefixes = Vec::new();
    for candidate in [
        slash_prefix.clone(),
        slash_prefix.to_uppercase(),
        trimmed.to_string(),
        trimmed.to_uppercase(),
    ] {
        if !candidate.is_empty() && !prefixes.contains(&candidate) {
            prefixes.push(candidate);
        }
    }

    let mut dedup: BTreeMap<(String, RefU64), DbSearchHit> = BTreeMap::new();
    for prefix in prefixes {
        let mut resp = db
            .query(
                r#"
                SELECT id, name, noun ?? '' AS noun, dbnum
                FROM pe
                WHERE name >= $lo
                  AND name < $hi
                  AND deleted != true
                LIMIT $limit;
                "#,
            )
            .bind(("lo", prefix.clone()))
            .bind(("hi", format!("{prefix}\u{10FFFF}")))
            .bind(("limit", scan_limit))
            .await?
            .check()?;
        let rows: Vec<RawDbSearchRow> = resp.take_serde(0)?;
        for row in rows {
            let refno_u64 = row.id.refno();
            let dbnum = row
                .dbnum
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(0);
            let name = row.name.unwrap_or_default();
            let noun = row.noun.unwrap_or_default().trim().to_string();
            let key = (name.clone(), refno_u64);
            dedup.entry(key).or_insert(DbSearchHit {
                name,
                refno: row.id,
                dbnum,
                noun,
            });
        }
    }

    let all: Vec<DbSearchHit> = dedup.into_values().collect();
    let total = all.len();
    let page: Vec<DbSearchHit> = all.into_iter().skip(cursor).take(limit).collect();
    let truncated = cursor.saturating_add(page.len()) < total;
    Ok((page, total, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn seed_test_db() -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("connect mem surreal");
        db.use_ns("test_ns")
            .use_db("test_db")
            .await
            .expect("select ns/db");

        db.query(
            r#"
            DEFINE TABLE pe SCHEMALESS;
            DEFINE INDEX pe_name_idx ON pe FIELDS name;
            DEFINE TABLE pe_owner TYPE RELATION IN pe OUT pe SCHEMALESS;
            DEFINE TABLE MDB SCHEMALESS;
            DEFINE TABLE CURD SCHEMALESS;

            CREATE pe:100_1 SET refno = WORL:100_1, noun = 'WORL', name = 'WORLD', owner = pe:0_0, dbnum = 8000, deleted = false;
            CREATE pe:100_2 SET refno = SITE:100_2, noun = 'SITE', name = '/SITE-A', owner = pe:100_1, dbnum = 8000, deleted = false;
            CREATE pe:100_3 SET refno = SITE:100_3, noun = 'SITE', name = '', owner = pe:100_1, dbnum = 8000, deleted = false;
            CREATE pe:100_4 SET refno = APPLDW:100_4, noun = 'APPLDW', name = '/APPL-A', owner = pe:100_1, dbnum = 8000, deleted = false;
            CREATE pe:100_5 SET refno = ZONE:100_5, noun = 'ZONE', name = '/ZONE-1', owner = pe:100_2, dbnum = 8000, deleted = false;
            CREATE pe:100_6 SET refno = PIPE:100_6, noun = 'PIPE', name = '/PIPE-101', owner = pe:100_5, dbnum = 8000, deleted = false;
            CREATE pe:100_7 SET refno = PIPE:100_7, noun = 'PIPE', name = '/PIPE-DELETED', owner = pe:100_5, dbnum = 8000, deleted = true;
            CREATE pe:200_1 SET refno = SITE:200_1, noun = 'SITE', name = '/SITE-EXTRA', owner = pe:200_0, dbnum = 8001, deleted = false;

            INSERT RELATION INTO pe_owner [
                { id: pe_owner:[pe:100_1, 0], in: pe:100_2, out: pe:100_1 },
                { id: pe_owner:[pe:100_1, 1], in: pe:100_3, out: pe:100_1 },
                { id: pe_owner:[pe:100_1, 2], in: pe:100_4, out: pe:100_1 },
                { id: pe_owner:[pe:100_2, 0], in: pe:100_5, out: pe:100_2 },
                { id: pe_owner:[pe:100_5, 0], in: pe:100_6, out: pe:100_5 },
                { id: pe_owner:[pe:100_5, 1], in: pe:100_7, out: pe:100_5 }
            ];

            CREATE DB:8000 SET DBNO = 8000, STYP = 1;
            CREATE CURD:1 SET refno = [DB:8000];
            CREATE MDB:all SET NAME = '/ALL', CURD = CURD:1;
            "#,
        )
        .await
        .expect("seed schema and rows")
        .check()
        .expect("seed check");

        db
    }

    #[test]
    fn tree_source_parse_accepts_known_aliases_and_rejects_unknown() {
        assert_eq!(TreeSource::parse(None), Ok(TreeSource::Direct));
        assert_eq!(TreeSource::parse(Some("")), Ok(TreeSource::Direct));
        assert_eq!(TreeSource::parse(Some("direct")), Ok(TreeSource::Direct));
        assert_eq!(TreeSource::parse(Some("E3D")), Ok(TreeSource::Direct));
        assert_eq!(TreeSource::parse(Some("db")), Ok(TreeSource::Db));
        assert_eq!(TreeSource::parse(Some("Database")), Ok(TreeSource::Db));
        assert_eq!(TreeSource::parse(Some("surreal")), Ok(TreeSource::Db));
        assert!(TreeSource::parse(Some("parquet")).is_err());
    }

    #[tokio::test]
    async fn db_tree_queries_roots_children_ancestors_and_search() {
        let db = seed_test_db().await;

        let roots = db_tree_roots_on(&db, "ALL", &["SITE".into()], &[])
            .await
            .expect("roots");
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0].node.name, "/SITE-A");
        assert_eq!(roots[0].node.children_count, 1);
        assert_eq!(roots[0].dbnum, Some(8000));
        assert_eq!(roots[1].node.name, "SITE");

        let with_extra = db_tree_roots_on(&db, "/ALL", &["SITE".into(), "APPLDW".into()], &[8001])
            .await
            .expect("roots with extra");
        assert_eq!(with_extra.len(), 4);
        assert_eq!(with_extra[2].node.noun, "APPLDW");
        assert_eq!(with_extra[3].node.name, "/SITE-EXTRA");

        let zone = RefU64::from_two_nums(100, 5);
        let children = db_tree_children_on(&db, zone).await.expect("children");
        assert_eq!(children.len(), 1, "soft-deleted child must be excluded");
        assert_eq!(children[0].node.name, "/PIPE-101");

        let missing = RefU64::from_two_nums(999, 999);
        let err = db_tree_children_on(&db, missing).await.unwrap_err();
        assert!(matches!(err.downcast_ref::<DbTreeError>(), Some(DbTreeError::NotFound(_))));

        let pipe = RefU64::from_two_nums(100, 6);
        let chain = db_tree_ancestors_on(&db, pipe).await.expect("ancestors");
        let chain_strs: Vec<String> = chain.iter().map(|r| r.to_pdms_str()).collect();
        assert_eq!(chain_strs, vec!["100/6", "100/5", "100/2", "100/1"]);

        let (hits, total, truncated) = db_search_names_on(&db, "pipe", 10, 0)
            .await
            .expect("search");
        assert_eq!(total, 1);
        assert!(!truncated);
        assert_eq!(hits[0].name, "/PIPE-101");
        assert_eq!(hits[0].dbnum, 8000);
        assert_eq!(hits[0].noun, "PIPE");
    }

    #[tokio::test]
    async fn db_tree_roots_on_falls_back_when_mdb_table_is_empty() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("connect mem surreal");
        db.use_ns("test_ns")
            .use_db("empty_mdb")
            .await
            .expect("select ns/db");

        db.query(
            r#"
            DEFINE TABLE pe SCHEMALESS;
            DEFINE TABLE pe_owner TYPE RELATION IN pe OUT pe SCHEMALESS;
            DEFINE TABLE MDB SCHEMALESS;
            DEFINE TABLE CURD SCHEMALESS;

            CREATE pe:300_0 SET refno = WORL:300_0, noun = 'WORL', name = 'WORLD', owner = pe:0_0, dbnum = 7352, deleted = false;
            CREATE pe:300_1 SET refno = SITE:300_1, noun = 'SITE', name = '/INIT-SITE', owner = pe:300_0, dbnum = 7352, deleted = false;
            CREATE pe:300_2 SET refno = SITE:300_2, noun = 'SITE', name = NONE, owner = pe:300_0, dbnum = 7352;
            INSERT RELATION INTO pe_owner [
                { id: pe_owner:[pe:300_0, 0], in: pe:300_1, out: pe:300_0 },
                { id: pe_owner:[pe:300_0, 1], in: pe:300_2, out: pe:300_0 }
            ];
            "#,
        )
        .await
        .expect("seed partial dbnums without MDB")
        .check()
        .expect("seed check");

        let roots = db_tree_roots_on(&db, "ALL", &["SITE".into()], &[])
            .await
            .expect("roots fallback without MDB");
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0].node.name, "/INIT-SITE");
        assert_eq!(roots[0].dbnum, Some(7352));
        assert_eq!(roots[1].node.name, "SITE");
    }

    #[tokio::test]
    async fn db_tree_ancestors_on_matches_between_index_and_fallback() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("connect mem surreal");
        db.use_ns("test_ns")
            .use_db("tree_idx_ancestors")
            .await
            .expect("select ns/db");

        let dbnum = 7997u32;
        let at = |extent: u32, ref1: u32| RefU64::from_two_nums(dbnum | (extent << 13), ref1);
        let world = at(1, 0);
        let meta = at(1, 1);
        let site = at(2, 10);
        let zone = at(2, 20);
        let equi = at(2, 30);
        let sube = at(3, 7);
        let deleted = at(2, 40);
        let missing = at(2, 999);

        db.query(format!(
            "
            DEFINE TABLE pe SCHEMALESS;
            DEFINE TABLE tree_idx SCHEMALESS;
            DEFINE INDEX IF NOT EXISTS tree_idx_target ON tree_idx FIELDS target;
            DEFINE TABLE tree_idx_state SCHEMALESS;
            DEFINE TABLE dbnum_watermark SCHEMALESS;
            DEFINE TABLE dbnum_write_state SCHEMALESS;
            UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, db_type = 'DESI', applied_sesno = 5, sesno = 5;
            CREATE {} SET dbnum = {dbnum}, noun = 'WORL', owner = NONE, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'MNUM', owner = pe:0_0, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'SITE', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'ZONE', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'EQUI', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'SUBE', owner = {}, deleted = false;
            CREATE {} SET dbnum = {dbnum}, noun = 'PIPE', owner = {}, deleted = true;
            ",
            world.to_pe_key(),
            meta.to_pe_key(),
            site.to_pe_key(),
            world.to_pe_key(),
            zone.to_pe_key(),
            site.to_pe_key(),
            equi.to_pe_key(),
            zone.to_pe_key(),
            sube.to_pe_key(),
            equi.to_pe_key(),
            deleted.to_pe_key(),
            zone.to_pe_key(),
        ))
        .await
        .expect("seed db")
        .check()
        .expect("seed check");

        let probe = [sube, site, meta, world];
        let mut fallback = Vec::new();
        for node in probe {
            fallback.push(
                db_tree_ancestors_on(&db, node)
                    .await
                    .expect("fallback ancestors"),
            );
        }
        assert!(matches!(
            db_tree_ancestors_on(&db, deleted)
                .await
                .unwrap_err()
                .downcast_ref::<DbTreeError>(),
            Some(DbTreeError::NotFound(_))
        ));
        assert!(matches!(
            db_tree_ancestors_on(&db, missing)
                .await
                .unwrap_err()
                .downcast_ref::<DbTreeError>(),
            Some(DbTreeError::NotFound(_))
        ));

        crate::data_interface::tree_idx::reconcile_dbnum_on(&db, dbnum)
            .await
            .expect("reconcile");
        assert!(
            crate::data_interface::tree_idx::ready_on(&db, dbnum)
                .await
                .expect("ready")
        );

        for (node, expected) in probe.iter().zip(fallback.iter()) {
            let indexed = db_tree_ancestors_on(&db, *node)
                .await
                .expect("indexed ancestors");
            assert_eq!(&indexed, expected, "node {node} should match fallback");
        }
        assert!(matches!(
            db_tree_ancestors_on(&db, deleted)
                .await
                .unwrap_err()
                .downcast_ref::<DbTreeError>(),
            Some(DbTreeError::NotFound(_))
        ));
        assert!(matches!(
            db_tree_ancestors_on(&db, missing)
                .await
                .unwrap_err()
                .downcast_ref::<DbTreeError>(),
            Some(DbTreeError::NotFound(_))
        ));

        // 断掉 sube 在 pe 上的 owner（保留 site -> world 补顶），仍必须返回完整链路以证明走的是 tree_idx。
        db.query(format!("UPDATE {} SET owner = pe:0_0;", sube.to_pe_key()))
            .await
            .expect("break pe owner")
            .check()
            .expect("break pe owner check");
        let via_index = db_tree_ancestors_on(&db, sube)
            .await
            .expect("ancestors via index");
        assert_eq!(via_index, fallback[0]);
    }
}
