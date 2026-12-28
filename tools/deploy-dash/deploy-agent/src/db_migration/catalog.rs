//! 两库的只读清单。只使用数据库返回的结构做判断，绝不在目标重放源库 DDL。
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::OnceLock;
use std::time::Duration;

use crate::db_access::{self, Auth, DbTarget};
use crate::db_admin::defines;
use crate::proto::{DbMigrationSide, DbMigrationTable, db_table_kind as kind};
use crate::surreal_cbor::{Cbor, RpcReply};

use super::{Connection, Source, failure, field, ident, validate_name};
use crate::server::Site;

type Definitions = BTreeMap<String, String>;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Schema {
    pub name: String,
    pub kind: String,
    pub full: bool,
    pub constraints: Option<Cbor>,
    pub plain: bool,
    pub drop_writes: bool,
    pub fields: Definitions,
    pub indexes: Definitions,
    pub events: bool,
    pub inspected: bool,
}

#[derive(Default)]
pub(crate) struct Catalog {
    pub tables: BTreeMap<String, Schema>,
    pub counts: BTreeMap<String, u64>,
    pub nouns: HashSet<String>,
    pub nouns_unknown: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Pair {
    pub source: Schema,
    pub target: Option<Schema>,
    pub count: Option<u64>,
    pub target_count: Option<u64>,
}

impl Pair {
    pub fn matches(&self, other: &Self) -> bool {
        self == other
    }
}

pub(super) struct Comparison {
    pub rows: Vec<DbMigrationTable>,
    pub eligible: BTreeMap<String, Pair>,
}

fn dictionary() -> &'static HashSet<String> {
    static NOUNS: OnceLock<HashSet<String>> = OnceLock::new();
    NOUNS.get_or_init(|| {
        #[derive(serde::Deserialize)]
        struct Noun {
            noun_name: String,
        }
        let data = include_str!("../../../../../resource/dict/noun_flags.json");
        serde_json::from_str::<Vec<Noun>>(data)
            .expect("E3D noun 字典格式")
            .into_iter()
            .map(|n| n.noun_name)
            .collect()
    })
}

// 与 element_batch、fast_delete、schema_install、bootstrap::retire_publish_run_tables 对齐。
// datacenter_version / datacenter_delete 属于交付历史，与 E3D 重建无关。
fn protected(name: &str, src: &Catalog, dst: &Catalog) -> Option<&'static str> {
    if dictionary().contains(name)
        || src.nouns.contains(name)
        || dst.nouns.contains(name)
        || matches!(name, "ATT_UDA" | "USER" | "TEAM" | "MDB" | "CURD")
    {
        return Some("E3D 属性表");
    }
    if (src.nouns_unknown || dst.nouns_unknown)
        && name.len() <= 6
        && name
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
    {
        return Some("未能核实 PE 类型，暂时保护可能的属性表");
    }
    match name.to_ascii_lowercase().as_str() {
        "pe_stats" | "pe" | "pe_owner" | "att_uda" | "ses" | "ref_rev" | "ref_rev_rebuild"
        | "tree_idx" | "tree_idx_state" | "pe_ptset" | "inst_info" | "inst_geo" | "inst_relate"
        | "geo_relate" | "tubi_relate" | "aabb" | "trans" | "world_trans" | "model_line"
        | "neg_relate" | "nearest_relate" | "cal_equi" | "room_relate" | "room_panel_relate"
        | "room_panel_anchor" | "room_build" | "room_member_epoch" | "spatial_epoch" | "pbs"
        | "pbs_owner" | "pdms_major" | "pbs_build" => Some("E3D 初始化或增量更新可重建"),
        n if n.starts_with("legacy_stage_") => Some("旧库导出临时数据"),
        "legacy_export_cursor"
        | "side_effect_pending"
        | "dbnum_watermark"
        | "dbnum_write_state"
        | "queue_control"
        | "storage_version"
        | "model_scope_regen"
        | "cross_db_handoff"
        | "cata_dependency_state"
        | "read_through_cache"
        | "read_through_commit"
        | "surreal_schema_meta"
        | "surreal_schema_changelog"
        | "model_publish_run"
        | "model_publish_fragment"
        | "model_publish_ack"
        | "model_publish_database"
        | "model_publish_error"
        | "model_publish_superseded"
        | "model_update_pending"
        | "incr_side_effect_pending"
        | "published_file_input"
        | "increment_update_attempt"
        | "room_published_inst"
        | "room_published_topology"
        | "room_topology_source"
        | "gen_root"
        | "root_dependency"
        | "dbnum_info_table"
        | "dbnum_stats_state" => Some("站点控制、版本或已退役的生成状态"),
        _ => None,
    }
}

pub(crate) fn is_noun(name: &str) -> bool {
    dictionary().contains(name) && !matches!(name, "MDB" | "CURD" | "USER" | "TEAM")
}

fn changed(a: &Definitions, b: &Definitions) -> Vec<String> {
    a.keys()
        .chain(b.keys())
        .filter(|k| a.get(*k) != b.get(*k))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn blocked(
    a: &Schema,
    b: Option<&Schema>,
    fields: &[String],
    indexes: &[String],
) -> Option<&'static str> {
    if a.kind == kind::VIEW || b.is_some_and(|s| s.kind == kind::VIEW) {
        return Some("视图由数据库维护");
    }
    if !a.inspected || b.is_some_and(|s| !s.inspected) {
        return Some("未能完整读取表结构");
    }
    if a.drop_writes || b.is_some_and(|s| s.drop_writes) {
        return Some("DROP 表不保存记录");
    }
    if !validate_name(&a.name) {
        return Some("表名不安全");
    }
    let Some(b) = b else {
        return super::ddl::create(a).err();
    };
    if a.kind != b.kind || a.constraints != b.constraints || a.full != b.full {
        return Some("表类型、模式或关系约束不同");
    }
    if b.events {
        return Some("目标表有事件、关联视图或未能核实副作用");
    }
    if !fields.is_empty() {
        return Some("字段定义不同");
    }
    if indexes.iter().any(|k| {
        [a.indexes.get(k), b.indexes.get(k)]
            .into_iter()
            .flatten()
            .any(|d| {
                d.split_whitespace()
                    .any(|w| w.eq_ignore_ascii_case("UNIQUE"))
            })
    }) {
        return Some("唯一索引不同");
    }
    None
}

fn side(s: &Schema, db: &Catalog) -> DbMigrationSide {
    DbMigrationSide {
        kind: s.kind.clone(),
        schemafull: s.full,
        count: db.counts.get(&s.name).copied(),
    }
}

pub(super) fn compare(src: &Catalog, dst: &Catalog) -> Comparison {
    let mut eligible = BTreeMap::new();
    let mut rows = Vec::new();
    let empty = Definitions::new();
    for name in src
        .tables
        .keys()
        .chain(dst.tables.keys())
        .collect::<BTreeSet<_>>()
    {
        let a = src.tables.get(name);
        let b = dst.tables.get(name);
        let fields = changed(
            a.map_or(&empty, |s| &s.fields),
            b.map_or(&empty, |s| &s.fields),
        );
        let indexes = changed(
            a.map_or(&empty, |s| &s.indexes),
            b.map_or(&empty, |s| &s.indexes),
        );
        let protection = protected(name, src, dst);
        let problem = protection.or_else(|| match a {
            Some(a) => blocked(a, b, &fields, &indexes),
            None => Some("仅目标库有，保留原数据"),
        });
        let manual = matches!(name.as_str(), "parse_error" | "geom_error");
        let reason = match problem {
            Some(reason) => reason,
            None if manual => "导入将影响当前健康状态，需手动选择",
            None if b.is_none() => "自动建表并导入",
            None if !indexes.is_empty() => "非唯一索引不同，可导入",
            None => "结构一致",
        };
        if let Some(a) = a
            && problem.is_none()
        {
            eligible.insert(
                name.clone(),
                Pair {
                    source: a.clone(),
                    target: b.cloned(),
                    count: src.counts.get(name).copied(),
                    target_count: dst.counts.get(name).copied(),
                },
            );
        }
        let category = if protection.is_some() {
            "protected"
        } else if a.is_none() {
            "target_only"
        } else if problem.is_some() {
            "blocked"
        } else if b.is_some() {
            "existing"
        } else {
            "create"
        };
        rows.push(DbMigrationTable {
            category: category.into(),
            name: name.clone(),
            source: a.map(|s| side(s, src)),
            target: b.map(|s| side(s, dst)),
            eligible: problem.is_none(),
            selected: problem.is_none() && !manual,
            reason: reason.into(),
            fields,
            indexes,
        });
    }
    rows.sort_by_key(|r| (!r.eligible, !r.selected));
    Comparison { rows, eligible }
}

pub(crate) fn parse_table(t: &Cbor) -> Result<Schema, &'static str> {
    let Some(Cbor::Text(name)) = field(t, "name") else {
        return Err("表名无法识别");
    };
    let ty = field(t, "kind").ok_or("缺少表类型")?;
    let Some(Cbor::Text(mode)) = field(ty, "kind") else {
        return Err("表类型无法识别");
    };
    let kind = match mode.as_str() {
        _ if field(t, "view").is_some() => kind::VIEW,
        "RELATION" => kind::RELATION,
        "ANY" | "NORMAL" => kind::NORMAL,
        _ => return Err("数据库返回了未知表类型"),
    };
    let Some(Cbor::Bool(full)) = field(t, "full") else {
        return Err("未能确认表模式");
    };
    let Some(Cbor::Bool(drop_writes)) = field(t, "drop") else {
        return Err("未能确认表的存储属性");
    };
    let plain = field(t, "changefeed").is_none()
        && field(t, "permissions").is_some_and(|p| {
            ["create", "update", "delete", "select"]
                .iter()
                .all(|k| field(p, k) == Some(&Cbor::Bool(false)))
        });
    Ok(Schema {
        name: name.clone(),
        kind: kind.into(),
        full: *full,
        plain,
        drop_writes: *drop_writes,
        constraints: Some(ty.clone()),
        ..Default::default()
    })
}

fn inspect(schema: &mut Schema, info: &Cbor) {
    let Some(Cbor::Map(events)) = field(info, "events") else {
        return;
    };
    schema.events =
        !events.is_empty() || !matches!(field(info,"tables"), Some(Cbor::Map(t)) if t.is_empty());
    for (key, dest) in [
        ("fields", &mut schema.fields),
        ("indexes", &mut schema.indexes),
    ] {
        let Some(Cbor::Map(m)) = field(info, key) else {
            return;
        };
        *dest = defines(info, key)
            .into_iter()
            .map(|d| (d.name, d.define))
            .collect();
        if dest.len() != m.len() {
            return;
        }
    }
    schema.inspected = true;
}

enum Reader<'a> {
    External(&'a DbTarget),
    Site(&'a Site, &'a DbTarget),
    Verify(&'a DbTarget, &'a Auth),
}

impl Reader<'_> {
    async fn query(&self, sql: &str, seconds: u64) -> Result<RpcReply, &'static str> {
        let timeout = Duration::from_secs(seconds);
        match self {
            Self::External(t) => {
                db_access::rpc(t, &Auth::ExternalViewer, sql, vec![], timeout).await
            }
            Self::Verify(t, auth) => db_access::rpc(t, auth, sql, vec![], timeout).await,
            Self::Site(site, t) => db_access::read_rpc(site.root(), t, sql, vec![], timeout).await,
        }
        .map_err(failure)
    }

    async fn one(&self, sql: &str) -> Result<Cbor, &'static str> {
        super::single_result(self.query(sql, 15).await?)
    }
}

async fn read(
    reader: Reader<'_>,
    selected: Option<&HashSet<String>>,
) -> Result<Catalog, &'static str> {
    let mut out = inventory(&reader).await?;
    if out.tables.contains_key("pe") {
        // SELECT VALUE … GROUP BY 在 2.1.4 上会得到 NONE，必须取对象里的 noun。
        let nouns = reader
            .one("SELECT noun FROM pe GROUP BY noun TIMEOUT 8s;")
            .await;
        if let Ok(Cbor::Array(items)) = nouns {
            for row in &items {
                if let Some(Cbor::Text(n)) = field(row, "noun") {
                    out.nouns.insert(n.clone());
                } else {
                    out.nouns_unknown = true;
                }
            }
        } else {
            out.nouns_unknown = true;
        }
    }
    if let Some(names) = selected {
        out.tables.retain(|n, _| names.contains(n));
    }
    let mut names: Vec<_> = out
        .tables
        .keys()
        .filter(|n| validate_name(n))
        .cloned()
        .collect();
    names.sort_by_key(|n| protected(n, &out, &out).is_some());
    // 同一次 HTTP 认证读多张表。计数单独限时，超限只标未知，不阻塞结构检查。
    for batch in names.chunks(48) {
        let sql: String = batch
            .iter()
            .map(|n| format!("INFO FOR TABLE {};", ident(n)))
            .collect();
        let Ok(RpcReply::Statements(stmts)) = reader.query(&sql, 15).await else {
            continue;
        };
        if stmts.len() != batch.len() {
            continue;
        }
        for (name, st) in batch.iter().zip(stmts) {
            if st.ok {
                inspect(out.tables.get_mut(name).unwrap(), &st.result);
            }
        }
    }
    count_tables(&reader, &names, &mut out).await;
    Ok(out)
}

async fn inventory(reader: &Reader<'_>) -> Result<Catalog, &'static str> {
    let info = reader.one("INFO FOR DB STRUCTURE;").await?;
    let Some(Cbor::Array(tables)) = field(&info, "tables") else {
        return Err("无法读取数据库表清单");
    };
    let mut out = Catalog::default();
    for t in tables {
        let schema = parse_table(t)?;
        out.tables.insert(schema.name.clone(), schema);
    }
    Ok(out)
}

async fn count_tables(reader: &Reader<'_>, names: &[String], out: &mut Catalog) {
    let _ = tokio::time::timeout(Duration::from_secs(30), async {
        for batch in names.chunks(24) {
            let sql: String = batch
                .iter()
                .map(|n| {
                    format!(
                        "SELECT count() AS n FROM {} GROUP ALL TIMEOUT 1s;",
                        ident(n)
                    )
                })
                .collect();
            let Ok(RpcReply::Statements(stmts)) = reader.query(&sql, 4).await else {
                continue;
            };
            if stmts.len() != batch.len() {
                continue;
            }
            for (name, st) in batch.iter().zip(stmts) {
                if st.ok
                    && let Cbor::Array(ref items) = st.result
                    && let [row] = items.as_slice()
                    && let Some(Cbor::Int(v)) = field(row, "n")
                    && let Ok(n) = u64::try_from(*v)
                {
                    out.counts.insert(name.clone(), n);
                } else if st.ok && matches!(&st.result, Cbor::Array(items) if items.is_empty()) {
                    out.counts.insert(name.clone(), 0);
                }
            }
        }
    })
    .await;
}

pub(super) async fn acceptance_counts(
    dst: &DbTarget,
    auth: &Auth,
    selected: &HashSet<String>,
) -> Result<Catalog, &'static str> {
    let reader = Reader::Verify(dst, auth);
    let mut out = inventory(&reader).await?;
    let names: Vec<_> = out
        .tables
        .keys()
        .filter(|n| selected.contains(*n) && validate_name(n))
        .cloned()
        .collect();
    count_tables(&reader, &names, &mut out).await;
    Ok(out)
}

pub(super) async fn snapshot(
    site: &Site,
    conn: &Connection,
    selected: Option<&HashSet<String>>,
) -> Result<Comparison, &'static str> {
    match &conn.source {
        Source::Sample => {
            let (a, b) = crate::db_mock::migration_catalogs(site);
            Ok(compare(&a, &b))
        }
        Source::Viewer(src) => {
            let dst = conn.target(site).await?;
            let (a, b) = tokio::try_join!(
                read(Reader::External(src), selected),
                read(Reader::Site(site, &dst), selected)
            )?;
            Ok(compare(&a, &b))
        }
    }
}
