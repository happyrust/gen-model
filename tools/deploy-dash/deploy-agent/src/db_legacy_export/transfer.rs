use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::catalog::{self, Group};
use super::project::{field, object, record, value_hash};
use super::runner::{self, Result, TIMEOUT, Vars, single};
use crate::db_access::{self, Auth, DbTarget};
use crate::db_migration;
use crate::proto::{
    DbLegacyExportProgress as Report, DbLegacyExportState as State, DbLegacyExportTable as Table,
    MirrorCommit as Commit, MirrorPhase as Phase, db_table_kind,
};
use crate::surreal_cbor::{self, Cbor, RpcReply, angle};

pub(super) struct Connection {
    pub backend_port: u16,
    pub source: DbTarget,
    pub target: DbTarget,
}

#[derive(PartialEq, Clone)]
pub(super) struct Manifest {
    pub tables: Vec<Table>,
    pub excluded: BTreeMap<String, String>,
    definitions: Vec<String>,
    pub evidence: super::evidence::Evidence,
    pub digest: String,
    source_data: BTreeMap<String, String>,
}

// 关系记录上的通配遍历也返回自己的两个端点，不能把它们误判为外部业务边。
const EXTRA_EDGES: &str = "array::len(array::complement(array::concat(->?,<-?),[in,out])) > 0";

fn rows(value: Cbor) -> Result<Vec<Cbor>> {
    match value {
        Cbor::Array(a) => Ok(a),
        _ => Err("记录列表格式错误"),
    }
}

fn count(value: &Cbor) -> Result<u64> {
    match value {
        Cbor::Array(a) if a.is_empty() => Ok(0),
        Cbor::Array(a) if a.len() == 1 => match field(&a[0], "n") {
            Some(Cbor::Int(n)) => u64::try_from(*n).map_err(|_| "行数异常"),
            _ => Err("无法确认表行数"),
        },
        _ => Err("无法确认表行数"),
    }
}

/// 旧库一张表的形状。
///
/// 只取旧读侧真正在意的部分：表类型、模式、字段和索引。表目录里的其他字段
/// （权限、变更流之类）与过渡无关，不进指纹，避免无关改动误判成结构变化。
struct Shape {
    /// `INFO FOR DB` 里的表类型原样。
    kind: Cbor,
    full: bool,
    drop: bool,
    plain: bool,
    fields: Cbor,
    indexes: Cbor,
}

impl Shape {
    fn hash(&self) -> String {
        value_hash(&object([
            ("kind".into(), self.kind.clone()),
            ("full".into(), Cbor::Bool(self.full)),
            ("drop".into(), Cbor::Bool(self.drop)),
            ("plain".into(), Cbor::Bool(self.plain)),
            ("fields".into(), self.fields.clone()),
            ("indexes".into(), self.indexes.clone()),
        ]))
    }
}

/// 「有行、没有表定义」的表，与随后被显式定义成 `TYPE ANY SCHEMALESS` 的表，
/// 对旧读侧完全等价：都是 ANY、无字段、无索引、权限全关。
/// 指纹必须对这两种状态一致，否则补完定义之后清单会自己跟自己不一致。
fn undefined_shape() -> Shape {
    Shape {
        kind: object([("kind".into(), Cbor::Text("ANY".into()))]),
        full: false,
        drop: false,
        plain: true,
        fields: Cbor::Map(vec![]),
        indexes: Cbor::Map(vec![]),
    }
}
impl Connection {
    async fn rpc(&self, sql: &str, vars: Vars, timeout: Duration) -> Result<RpcReply> {
        db_access::rpc(&self.target, &Auth::ExternalOwner, sql, vars, timeout)
            .await
            .map_err(|_| "旧库通信失败，请核对连接和库级账号")
    }

    async fn one(&self, sql: &str, vars: Vars) -> Result<Cbor> {
        single(self.rpc(sql, vars, TIMEOUT).await?)
    }

    async fn inventory(
        &self,
        root: &Path,
        dest: bool,
        own_stage: Option<&str>,
        excluded: &mut BTreeMap<String, String>,
        candidates: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, (u64, String)>> {
        let query = "INFO FOR DB STRUCTURE;";
        let info = if dest {
            self.one(query, vec![]).await?
        } else {
            runner::read(root, &self.source, query, vec![]).await?
        };
        let Some(Cbor::Array(tables)) = field(&info, "tables") else {
            return Err("无法读取表清单");
        };
        let mut names = BTreeMap::new();
        let mut shapes: BTreeMap<String, Shape> = BTreeMap::new();
        let mut listed = BTreeSet::new();
        for raw in tables {
            let schema = db_migration::catalog::parse_table(raw)?;
            let name = schema.name;
            listed.insert(name.clone());
            if let Some((_, why)) = catalog::SKIPPED.iter().find(|(n, _)| *n == name) {
                excluded.insert(name.clone(), (*why).to_owned());
            }
            if dest && Some(name.as_str()) == own_stage {
                continue;
            }
            if dest && name.starts_with("legacy_stage_") {
                return Err("目标含未收尾的镜像暂存表，请核实原任务");
            }
            if catalog::projection(&name).is_none() {
                excluded
                    .entry(name.clone())
                    .or_insert_with(|| "非镜像表，保留原状".into());
                continue;
            }
            if schema.kind == db_table_kind::VIEW || schema.drop_writes {
                return Err("清单中有视图或不存储数据的表，不能安全替换");
            }
            if dest {
                let relation = catalog::projection(&name).unwrap().relation;
                let ty = schema.constraints.as_ref().and_then(|ty| field(ty, "kind"));
                if matches!(ty,Some(Cbor::Text(k)) if (k=="NORMAL" && relation) || (k=="RELATION" && !relation))
                {
                    return Err("目标表类型与旧格式不兼容");
                }
                shapes.insert(
                    name.clone(),
                    Shape {
                        kind: schema.constraints.clone().unwrap_or(Cbor::Null),
                        full: schema.full,
                        drop: schema.drop_writes,
                        plain: schema.plain,
                        fields: Cbor::Map(vec![]),
                        indexes: Cbor::Map(vec![]),
                    },
                );
            }
            names.insert(name, (0, value_hash(raw)));
        }
        // 旧库里可能残留「有行、没有表定义」的表：事务里隐式建表被回滚时，
        // 表目录条目会一起丢掉，而行数据留下了。清单只按表清单工作，
        // 这种表会被当成不存在，于是重复全量必然对不上行数。
        // 这里按源库给出的表名逐个补查，把缺失的表按实际行数补进清单。
        // 查询行数不会建出表定义，所以补查本身是安全的。
        if dest {
            let missing: Vec<String> = candidates
                .iter()
                .filter(|name| !listed.contains(*name))
                .cloned()
                .collect();
            for chunk in missing.chunks(32) {
                let mut sql = String::new();
                for name in chunk {
                    write!(sql, "SELECT count() AS n FROM {} GROUP ALL;", angle(name)).unwrap();
                }
                let reply = self.rpc(&sql, vec![], TIMEOUT).await?;
                let RpcReply::Statements(stmts) = reply else {
                    return Err("旧库表行数读取失败");
                };
                let mut it = stmts.iter();
                for name in chunk {
                    let Some(st) = it.next().filter(|s| s.ok) else {
                        return Err("未能核对旧库表行数");
                    };
                    // 指纹按补完定义之后的形状算，否则补定义会让清单自己跟自己不一致。
                    shapes.insert(name.clone(), undefined_shape());
                    let n = count(&st.result)?;
                    names.insert(name.clone(), (n, String::new()));
                }
                if it.next().is_some() {
                    return Err("表信息返回数量异常");
                }
            }
        }
        let keys: Vec<_> = names.keys().cloned().collect();
        for chunk in keys.chunks(32) {
            let mut sql = String::new();
            for name in chunk {
                let tb = angle(name);
                write!(sql, "INFO FOR TABLE {tb};").unwrap();
                write!(sql, "SELECT count() AS n FROM {tb} GROUP ALL;").unwrap();
            }
            let reply = if dest {
                self.rpc(&sql, vec![], TIMEOUT).await?
            } else {
                db_access::read_rpc(root, &self.source, &sql, vec![], TIMEOUT)
                    .await
                    .map_err(|_| "新库计数失败")?
            };
            let RpcReply::Statements(stmts) = reply else {
                return Err("表信息读取失败");
            };
            let mut it = stmts.iter();
            let mut next = || {
                it.next()
                    .filter(|s| s.ok)
                    .map(|s| &s.result)
                    .ok_or("未能核对表结构和行数")
            };
            for name in chunk {
                let (n, hash) = names.get_mut(name).unwrap();
                let def = next()?;
                if !dest {
                    *hash = value_hash(&object([
                        ("schema".into(), Cbor::Text(hash.clone())),
                        ("details".into(), def.clone()),
                    ]));
                } else {
                    if !matches!(field(def,"events"), Some(Cbor::Map(m)) if m.is_empty()) {
                        return Err("旧库导入表存在事件，无法保证不影响其他业务表");
                    }
                    let shape = shapes.get_mut(name).unwrap();
                    shape.fields = field(def, "fields").ok_or("旧库缺少结构信息")?.clone();
                    shape.indexes = field(def, "indexes").ok_or("旧库缺少结构信息")?.clone();
                    *hash = shape.hash();
                }
                *n = count(next()?)?;
            }
            if it.next().is_some() {
                return Err("表信息返回数量异常");
            }
        }
        Ok(names)
    }

    pub async fn manifest(&self, root: &Path, own_stage: Option<&str>) -> Result<Manifest> {
        db_migration::check_distinct(&self.target, &self.source).await?;
        self.check_owner().await?;
        let evidence = super::evidence::collect(root, &self.source, self.backend_port).await?;
        let mut excluded = BTreeMap::new();
        let source = self
            .inventory(root, false, own_stage, &mut excluded, &BTreeSet::new())
            .await?;
        if !source.get("pe").is_some_and(|(n, _)| *n > 0) {
            return Err("当前站点没有可用的 pe 数据，禁止清理旧库");
        }
        // 旧库可能残留「有行、没有表定义」的表，只能按源库给出的表名去找。
        let mut candidates: BTreeSet<String> = source.keys().cloned().collect();
        if source.contains_key("inst_relate") || source.contains_key("tubi_relate") {
            candidates.extend(["aabb", "trans", "inst_info"].map(str::to_string));
        }
        let dest = self
            .inventory(root, true, own_stage, &mut excluded, &candidates)
            .await?;
        let mut keys: BTreeSet<_> = source.keys().cloned().collect();
        keys.extend(dest.keys().cloned());
        // 缺表不是已经确认的空表。不能因源库只剩属性而清掉旧库全部模型或房间。
        for anchor in [
            "inst_relate",
            "tubi_relate",
            "room_relate",
            "room_panel_relate",
        ] {
            if dest.get(anchor).is_some_and(|v| v.0 > 0) && !source.contains_key(anchor) {
                return Err("新库缺少旧库已有的模型或房间主表，无法证明可以清空");
            }
        }
        if !evidence.gaps.is_empty() {
            if dest.values().any(|(n, _)| *n != 0) || !self.blank(own_stage).await? {
                return Err("源库完整性证据不足，非空旧库禁止清理；仅可使用空白隔离库试导");
            }
        }
        if source.contains_key("inst_relate") || source.contains_key("tubi_relate") {
            keys.extend(["aabb", "trans", "inst_info"].map(str::to_string));
        }
        let mut tables = Vec::new();
        for name in keys {
            let Some(rule) = catalog::projection(&name) else {
                continue;
            };
            tables.push(Table {
                total: Some(source.get(&name).map_or(0, |x| x.0)),
                target_count: dest.get(&name).map_or(0, |x| x.0),
                group: rule.group.label().into(),
                fields: rule.fields.iter().map(|s| (*s).into()).collect(),
                name,
                ..Default::default()
            });
        }
        // 关系在顶点之后写入，删除时逆序，防止 SurrealDB 删除顶点时级联删边。
        tables.sort_by_key(|t| {
            let rule = catalog::projection(&t.name).unwrap();
            (
                rule.relation,
                matches!(t.name.as_str(), "inst_relate" | "tubi_relate"),
            )
        });
        let definitions: Vec<_> = source
            .iter()
            .map(|(k, (_, hash))| format!("source:{k}:{hash}"))
            .chain(
                dest.iter()
                    .map(|(k, (_, hash))| format!("target:{k}:{hash}")),
            )
            .collect();
        let mut source_data = BTreeMap::new();
        let mut target_data = BTreeMap::new();
        for table in &tables {
            let name = &table.name;
            let (s, t) = tokio::try_join!(
                self.fingerprint(root, name, false, table.total.unwrap_or(0), false),
                self.fingerprint(root, name, true, table.target_count, false)
            )?;
            source_data.insert(name.clone(), s);
            target_data.insert(name.clone(), t);
        }
        let digest = value_hash(&Cbor::Text(
            serde_json::json!([
                definitions,
                tables,
                evidence.digest,
                evidence.gaps,
                source_data,
                target_data
            ])
            .to_string(),
        ));
        Ok(Manifest {
            digest,
            evidence,
            source_data,
            tables,
            excluded,
            definitions,
        })
    }

    async fn check_owner(&self) -> Result<()> {
        let user = self
            .one(
                &format!(
                    "INFO FOR USER {} ON DB STRUCTURE;",
                    angle(self.target.username())
                ),
                vec![],
            )
            .await?;
        if !matches!(field(&user,"roles"),Some(Cbor::Array(a)) if a.contains(&Cbor::Text("OWNER".into())))
            || field(&user, "base") != Some(&Cbor::Text("DATABASE".into()))
            || field(&user, "name") != Some(&Cbor::Text(self.target.username().into()))
        {
            return Err("旧库需要独立的库级 OWNER 账号");
        }
        Ok(())
    }
    async fn blank(&self, own_stage: Option<&str>) -> Result<bool> {
        let db = self.one("INFO FOR DB STRUCTURE;", vec![]).await?;
        let Some(Cbor::Array(tables)) = field(&db, "tables") else {
            return Err("不能核实隔离库为空");
        };
        for raw in tables {
            let name = db_migration::catalog::parse_table(raw)?.name;
            if Some(name.as_str()) == own_stage || catalog::projection(&name).is_some() {
                continue;
            }
            if name == "legacy_export_cursor" || !db_migration::validate_name(&name) {
                return Ok(false);
            }
            let items = rows(
                self.one(
                    &format!("SELECT VALUE id FROM {} LIMIT 1;", angle(&name)),
                    vec![],
                )
                .await?,
            )?;
            if !items.is_empty() {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// 旧库里必须先有这几张表的定义。
    ///
    /// 事务里隐式建表时，回滚会把表目录条目一起回滚，而行数据后来又写进去，
    /// 于是旧库留下「有行、无表定义」的表。旧读侧和清单都按表清单工作，
    /// 这种表会被当成不存在，重复全量必然对不上行数。
    /// 所以缺失的表必须在导入事务之外先显式定义。
    async fn ensure_tables(&self, names: &[String]) -> Result<()> {
        if names.is_empty() {
            return Ok(());
        }
        let db = self.one("INFO FOR DB STRUCTURE;", vec![]).await?;
        let listed: Vec<String> = match field(&db, "tables") {
            Some(Cbor::Array(items)) => items
                .iter()
                .filter_map(|t| match field(t, "name") {
                    Some(Cbor::Text(n)) => Some(n.clone()),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        for name in names {
            if listed.iter().any(|n| n == name) {
                continue;
            }
            // 旧库的表都是 ANY SCHEMALESS，与旧写侧隐式建表的形状一致。
            self.one(
                &format!("DEFINE TABLE {} TYPE ANY SCHEMALESS;", angle(name)),
                vec![],
            )
            .await?;
        }
        Ok(())
    }

    async fn stage(
        &self,
        stage: &str,
        index: usize,
        name: &str,
        batch: runner::Batch,
    ) -> Result<()> {
        let content = object([
            ("tb".into(), Cbor::Text(name.into())),
            ("rows".into(), Cbor::Array(batch.rows)),
            ("infos".into(), Cbor::Array(batch.infos)),
            ("boxes".into(), Cbor::Array(batch.boxes)),
            ("poses".into(), Cbor::Array(batch.transforms)),
        ]);
        let id = record(stage, Cbor::Int(index as i128));
        let saved=self.one("BEGIN; CREATE $key CONTENT $data; RETURN (SELECT * OMIT id FROM $key)[0] = $data; COMMIT;",
            vec![("key".into(),id),("data".into(),content)]).await?;
        if saved != Cbor::Bool(true) {
            return Err("暂存数据核对失败");
        }
        Ok(())
    }

    async fn fingerprint(
        &self,
        root: &Path,
        table: &str,
        dest: bool,
        total: u64,
        verify_edges: bool,
    ) -> Result<String> {
        let mut forward = Adjacency::default();
        let mut reverse = Adjacency::default();
        let mut digest = RowsDigest::default();
        let mut last = None;
        let mut limit = 512;
        while (digest.0.len() as u64) < total {
            let page = runner::page(
                root,
                if dest { &self.target } else { &self.source },
                table,
                last.as_ref(),
                &mut limit,
                dest,
            )
            .await?;
            if page.is_empty() {
                return Err("数据量已变，请重新预览");
            }
            last = page.last().and_then(|r| field(r, "id")).cloned();
            if verify_edges {
                for row in &page {
                    forward.add(row, "in")?;
                    reverse.add(row, "out")?;
                }
            }
            digest.add(&page);
        }
        if digest.0.len() as u64 != total {
            return Err("数据量已变，请重新预览");
        }
        if verify_edges {
            forward.verify(self, table, "->").await?;
            reverse.verify(self, table, "<-").await?;
        }
        Ok(digest.finish())
    }

    async fn load(
        &self,
        root: &Path,
        stage: &str,
        manifest: &Manifest,
        report: &mut Report,
        cancel: &AtomicBool,
        publish: &mut impl FnMut(&Report, bool) -> Result<()>,
    ) -> Result<()> {
        let info = runner::read(root, &self.source, "INFO FOR DB STRUCTURE;", vec![]).await?;
        let Some(Cbor::Array(defs)) = field(&info, "tables") else {
            return Err("无法核实新旧库隔离");
        };
        if defs
            .iter()
            .any(|d| field(d, "name") == Some(&Cbor::Text(stage.into())))
        {
            return Err("新旧库指向同一数据库，已停止");
        }
        // 在事务外显式建表，防止 SurrealDB 2.1.4 回滚后留下有行无定义的表。
        let wanted: Vec<_> = report.tables.iter().map(|t| t.name.clone()).collect();
        self.ensure_tables(&wanted).await?;
        let mut sql = String::from("BEGIN;\n");
        for item in &report.tables {
            let tb = angle(&item.name);
            writeln!(sql,"IF ((SELECT count() AS n FROM {tb} GROUP ALL)[0].n ?? 0) != {} {{ THROW 'count_changed'; }};",item.target_count).unwrap();
        }
        for item in report.tables.iter().rev().filter(|t| t.target_count > 0) {
            let tb = angle(&item.name);
            let guard = if catalog::projection(&item.name).unwrap().relation {
                EXTRA_EDGES
            } else {
                "array::len(->?) > 0 OR array::len(<-?) > 0"
            };
            writeln!(sql,"IF array::len((SELECT VALUE id FROM {tb} WHERE {guard} LIMIT 1)) > 0 {{ THROW 'outside_edge'; }};
                DELETE {tb} RETURN NONE;
                IF array::len((SELECT VALUE id FROM {tb} LIMIT 1)) > 0 {{ THROW 'not_empty'; }};").unwrap();
        }
        report.phase = Phase::Staging;
        publish(report, true)?;
        let mut index = 0;
        let mut expected = Expected::default();
        for i in 0..report.tables.len() {
            let name = report.tables[i].name.clone();
            let rule = catalog::projection(&name).ok_or("未知镜像表")?;
            report.tables[i].state = State::Running;
            publish(report, false)?;
            let mut last = None;
            let mut limit = 200;
            let start = index;
            let total = report.tables[i].total.ok_or("源表行数未知")?;
            let mut raw = RowsDigest::default();
            while report.tables[i].staged < total {
                if cancel.load(Ordering::Acquire) {
                    return Err(CANCELLED);
                }
                let page =
                    runner::page(root, &self.source, &name, last.as_ref(), &mut limit, false)
                        .await?;
                if page.is_empty() || report.tables[i].staged + page.len() as u64 > total {
                    return Err("新库行数已变，请重新预览");
                }
                last = page.last().and_then(|r| field(r, "id")).cloned();
                raw.add(&page);
                let n = page.len();
                let mut batch = runner::prepare(root, &self.source, &name, page).await?;
                expected.accept(&name, &mut batch)?;
                self.stage(stage, index, &name, batch).await?;
                index += 1;
                report.tables[i].staged += n as u64;
                publish(report, false)?;
            }
            if raw.finish() != manifest.source_data[&name] {
                return Err("暂存内容与源库预览不一致");
            }
            if start < index {
                append_import(&mut sql, stage, &name, start, index, rule.relation)
            }
        }
        expected.seal(&mut report.tables)?;
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED);
        }
        if self.manifest(root, Some(stage)).await? != *manifest {
            return Err("暂存期间来源、结构、写入状态或内容已变，请重新预览");
        }
        for item in &report.tables {
            let name = &item.name;
            let tb = angle(name);
            let n = item.staged + item.generated;
            writeln!(sql,"IF ((SELECT count() AS n FROM {tb} GROUP ALL)[0].n ?? 0) != {n} {{ THROW 'write_count'; }};").unwrap();
            let invalid = match name.as_str() {
                "pe" => Some("refno != NONE AND !record::exists(refno)"),
                "inst_relate" | "tubi_relate" => Some(
                    "!record::exists(in) OR !record::exists(out) OR aabb.d = NONE OR world_trans.d = NONE OR aabb.d != aabb_d OR world_trans.d != world_trans_d",
                ),
                "geo_relate" | "room_relate" | "room_panel_relate" => {
                    Some("!record::exists(in) OR !record::exists(out)")
                }
                _ => None,
            };
            if let Some(filter) = invalid {
                writeln!(sql,"IF array::len((SELECT VALUE id FROM {tb} WHERE {filter} LIMIT 1))>0 {{ THROW 'missing_dependency'; }};").unwrap();
            }
        }
        // 只有最终事务可以写入 committed；连接中断后据此区分已提交与未知。
        writeln!(
            sql,
            "IF {stage}:receipt.digest != $receipt_digest OR {stage}:receipt.committed != false {{ THROW 'invalid_receipt'; }}; UPDATE {stage}:receipt SET committed=true RETURN NONE; RETURN true; COMMIT;"
        )
        .unwrap();
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED);
        }
        report.phase = Phase::Committing;
        report.commit = Commit::Unknown;
        if let Err(e) = publish(report, true) {
            report.commit = Commit::NotStarted;
            return Err(e);
        }
        let reply = self
            .rpc(
                &sql,
                vec![("receipt_digest".into(), Cbor::Text(report.digest.clone()))],
                Duration::from_secs(3600),
            )
            .await
            .map_err(|_| UNKNOWN)?;
        if let RpcReply::Statements(stmts) = &reply {
            let mut error = None;
            for s in stmts.iter().filter(|s| !s.ok) {
                error.get_or_insert("旧库事务返回错误，业务数据未提交");
                if let Cbor::Text(msg) = &s.result {
                    if msg.contains("outside_edge") {
                        error = Some("存在清理范围外的图关系，事务已回滚")
                    }
                    if msg.contains("count_changed") {
                        error = Some("旧库数据量已变，事务已回滚，请重新预览")
                    }
                    if msg.contains("missing_dependency") {
                        error = Some("必要引用悬空，事务已回滚")
                    }
                }
            }
            if let Some(e) = error {
                report.commit = Commit::RolledBack;
                return Err(e);
            }
        }
        if single(reply) != Ok(Cbor::Bool(true)) {
            return Err(UNKNOWN);
        }
        self.verify(root, report, publish).await
    }

    async fn verify(
        &self,
        root: &Path,
        report: &mut Report,
        publish: &mut impl FnMut(&Report, bool) -> Result<()>,
    ) -> Result<()> {
        report.phase = Phase::Verifying;
        report.commit = Commit::Committed;
        for t in &mut report.tables {
            t.inserted = t.staged;
            t.cleared = t.target_count;
        }
        publish(report, true)?;
        for i in 0..report.tables.len() {
            let t = &mut report.tables[i];
            let tb = angle(&t.name);
            let n = count(
                &self
                    .one(&format!("SELECT count() AS n FROM {tb} GROUP ALL;"), vec![])
                    .await?,
            )?;
            if n != t.inserted + t.generated
                || self
                    .fingerprint(
                        root,
                        &t.name,
                        true,
                        n,
                        catalog::projection(&t.name)
                            .ok_or("回执表不属于镜像范围")?
                            .relation,
                    )
                    .await?
                    != t.expected_digest
            {
                return Err("业务已提交，独立回读内容或计数不一致，请保留现场");
            }
            t.verified = n;
            t.state = State::Succeeded;
            publish(report, false)?;
        }
        report.verified = true;
        publish(report, true)
    }

    async fn cleanup(
        &self,
        stage: &str,
        report: &mut Report,
        publish: &mut impl FnMut(&Report, bool) -> Result<()>,
    ) -> Result<()> {
        report.phase = Phase::Cleanup;
        publish(report, true)?;
        self.one(&format!("REMOVE TABLE {stage};"), vec![])
            .await
            .map_err(|_| "暂存未清理，请重新授权核实；不要重复清库")?;
        report.cleanup_pending = false;
        Ok(())
    }

    pub async fn run(
        &self,
        root: &Path,
        stage: &str,
        manifest: &Manifest,
        report: &mut Report,
        cancel: &AtomicBool,
        mut publish: impl FnMut(&Report, bool) -> Result<()>,
    ) -> Result<()> {
        if !valid_stage(stage)
            || report.digest != manifest.digest
            || report.tables != manifest.tables
            || report.trial != !manifest.evidence.gaps.is_empty()
            || self.manifest(root, None).await? != *manifest
        {
            return Err("新旧库清单、数据或完成证据已变，请重新预览");
        }
        if cancel.load(Ordering::Acquire) {
            return Err(CANCELLED);
        }
        report.cleanup_pending = true;
        if let Err(e) = publish(report, true) {
            report.cleanup_pending = false;
            return Err(e);
        }
        self.one(
            &format!("DEFINE TABLE {stage} TYPE NORMAL SCHEMALESS PERMISSIONS NONE;"),
            vec![],
        )
        .await?;
        let result = async {
            self.one(
                &format!("CREATE {stage}:receipt SET digest=$digest, committed=false RETURN NONE;"),
                vec![("digest".into(), Cbor::Text(report.digest.clone()))],
            )
            .await?;
            self.load(root, stage, manifest, report, cancel, &mut publish)
                .await
        }
        .await;
        if report.commit == Commit::Unknown
            || (report.commit == Commit::Committed && result.is_err())
        {
            return result;
        }
        let cleanup = self.cleanup(stage, report, &mut publish).await;
        // 如果业务回滚且清理也失败，保留首因，cleanup_pending 单独显示。
        result.and(cleanup)
    }

    pub async fn recover(
        &self,
        root: &Path,
        stage: &str,
        report: &mut Report,
        mut publish: impl FnMut(&Report, bool) -> Result<()>,
    ) -> Result<()> {
        if !valid_stage(stage)
            || report.tables.is_empty()
            || !report.cleanup_pending
            || report
                .tables
                .iter()
                .any(|t| catalog::projection(&t.name).is_none())
        {
            return Err("无可核实的镜像任务");
        }
        db_migration::check_distinct(&self.target, &self.source).await?;
        self.check_owner().await?;
        let entry = self
            .one(&format!("SELECT * FROM ONLY {stage}:receipt;"), vec![])
            .await?;
        if super::project::is_none(&entry) {
            if report.commit == Commit::Unknown
                || (report.commit == Commit::Committed && !report.verified)
            {
                return Err(UNKNOWN);
            }
            let info = self.one("INFO FOR DB STRUCTURE;", vec![]).await?;
            if matches!(field(&info,"tables"),Some(Cbor::Array(ts)) if ts.iter().all(|t|field(t,"name")!=Some(&Cbor::Text(stage.into()))))
            {
                report.cleanup_pending = false;
                return Ok(());
            }
            return Err("暂存表缺少所属回执，禁止自动清理");
        }
        if field(&entry, "digest") != Some(&Cbor::Text(report.digest.clone())) {
            return Err("暂存表不属于本任务");
        }
        match field(&entry, "committed") {
            Some(Cbor::Bool(true))
                if matches!(report.commit, Commit::Unknown | Commit::Committed) =>
            {
                if !report.verified {
                    self.verify(root, report, &mut publish).await?
                }
            }
            Some(Cbor::Bool(false))
                if matches!(report.commit, Commit::NotStarted | Commit::RolledBack) => {}
            // 回执仍为 false 可能只是提交请求尚在执行，不能猜作已回滚。
            _ => return Err(UNKNOWN),
        }
        self.cleanup(stage, report, &mut publish).await
    }
}

pub(super) const CANCELLED: &str = "已取消旧库导出";
pub(super) const UNKNOWN: &str = "未收到旧库提交确认，结果未知，请重新授权核实；禁止重做全量";

pub(super) fn valid_stage(s: &str) -> bool {
    s.strip_prefix("legacy_stage_")
        .is_some_and(|v| v.len() == 32 && v.bytes().all(|x| x.is_ascii_hexdigit()))
}

// 反向图核对按端点聚合：同一面板可能有成千上万条边。每个端点只展开一次，
// 逐一核对它的整组边，不能只拿多重集总数或一条样本证明可达。
#[derive(Default)]
struct Adjacency {
    edges: BTreeMap<Vec<u8>, Vec<[u8; 32]>>,
}

impl Adjacency {
    fn add(&mut self, row: &Cbor, column: &str) -> Result<()> {
        let end = field(row, column).ok_or("图关系缺少端点")?;
        let id = field(row, "id").ok_or("图关系缺少记录键")?;
        self.edges
            .entry(surreal_cbor::encode(end))
            .or_default()
            .push(super::project::row_digest(id));
        Ok(())
    }

    async fn verify(self, c: &Connection, table: &str, direction: &str) -> Result<()> {
        let sql = format!(
            "RETURN array::map($vertices, |$v| $v{direction}{});",
            angle(table)
        );
        let mut groups = self.edges.into_iter().peekable();
        while groups.peek().is_some() {
            let mut vertices = Vec::new();
            let mut expected = Vec::new();
            let mut size = 0;
            while vertices.len() < 512 && size < 8192 {
                let Some((key, mut ids)) = groups.next() else {
                    break;
                };
                vertices.push(surreal_cbor::decode(&key).map_err(|_| "图关系键解码失败")?);
                ids.sort_unstable();
                size += ids.len();
                expected.push(ids);
            }
            let actual = rows(
                c.one(&sql, vec![("vertices".into(), Cbor::Array(vertices))])
                    .await?,
            )?;
            if actual.len() != expected.len() {
                return Err("旧库图关系遍历返回条数异常");
            }
            for (ids, group) in expected.into_iter().zip(actual) {
                let mut found: Vec<_> = rows(group)?
                    .iter()
                    .map(super::project::row_digest)
                    .collect();
                found.sort_unstable();
                if found != ids {
                    return Err("业务已提交，旧库关系遍历不一致");
                }
            }
        }
        Ok(())
    }
}

#[derive(Default)]
struct RowsDigest(Vec<[u8; 32]>);
impl RowsDigest {
    fn add(&mut self, rows: &[Cbor]) {
        self.0.extend(rows.iter().map(super::project::row_digest))
    }
    fn finish(mut self) -> String {
        use sha2::{Digest, Sha256};
        self.0.sort_unstable();
        let mut h = Sha256::new();
        for row in self.0 {
            h.update(row)
        }
        format!("{:x}", h.finalize())
    }
}

#[derive(Default)]
struct Expected {
    rows: BTreeMap<String, RowsDigest>,
    // 只缓存会与自动补值重名的三张表的键，不保留整库对象。
    helpers: BTreeMap<String, BTreeMap<[u8; 32], [u8; 32]>>,
    generated: BTreeMap<String, u64>,
    attributes: BTreeSet<String>,
}
impl Expected {
    fn accept(&mut self, name: &str, b: &mut runner::Batch) -> Result<()> {
        use super::project::{is_none, record_table, row_digest};
        self.rows.entry(name.into()).or_default().add(&b.rows);
        if matches!(name, "inst_info" | "aabb" | "trans") {
            let dest = self.helpers.entry(name.into()).or_default();
            for r in &b.rows {
                dest.insert(
                    row_digest(field(r, "id").ok_or("缺少记录键")?),
                    row_digest(r),
                );
            }
        }
        if name == "pe" {
            for r in &b.rows {
                if let Some(id) = field(r, "refno").filter(|v| !is_none(v)) {
                    let table = record_table(id).ok_or("pe.refno 不是记录链接")?;
                    if !catalog::projection(table)
                        .is_some_and(|p| p.group == Group::Attributes && !p.relation)
                    {
                        return Err("pe.refno 指向未映射的属性表，未清理旧库");
                    }
                    self.attributes.insert(table.into());
                }
            }
        }
        for (name, values) in [
            ("inst_info", &mut b.infos),
            ("aabb", &mut b.boxes),
            ("trans", &mut b.transforms),
        ] {
            if values.is_empty() {
                continue;
            }
            let seen = self.helpers.entry(name.into()).or_default();
            let mut unique = Vec::new();
            for r in std::mem::take(values) {
                let id = row_digest(field(&r, "id").ok_or("未知补值键")?);
                let hash = row_digest(&r);
                if let Some(old) = seen.get(&id) {
                    if name != "inst_info" && *old != hash {
                        return Err("兼容值键与已有值冲突");
                    }
                    continue;
                }
                seen.insert(id, hash);
                unique.push(r);
            }
            self.rows.entry(name.into()).or_default().add(&unique);
            *self.generated.entry(name.into()).or_default() += unique.len() as u64;
            *values = unique;
        }
        Ok(())
    }
    fn seal(mut self, tables: &mut [Table]) -> Result<()> {
        if self
            .attributes
            .iter()
            .any(|name| !tables.iter().any(|t| &t.name == name && t.staged > 0))
        {
            return Err("必要的属性表没有数据，未清理旧库");
        }
        for t in tables {
            t.generated = self.generated.remove(&t.name).unwrap_or_default();
            t.expected_digest = self.rows.remove(&t.name).unwrap_or_default().finish()
        }
        if !self.rows.is_empty() {
            return Err("生成的记录不在镜像清单中");
        }
        Ok(())
    }
}

fn append_import(
    sql: &mut String,
    stage: &str,
    name: &str,
    start: usize,
    end: usize,
    relation: bool,
) {
    let tb = angle(name);
    let lit = surreal_cbor::string_literal(name);
    writeln!(sql,"FOR $idx IN {start}..{end} {{
        LET $b=(SELECT * FROM type::thing('{stage}', $idx))[0];
        IF $b.tb!={lit} {{ THROW 'wrong_batch'; }};
        LET $rows=$b.rows;
        IF array::len((SELECT VALUE id FROM $rows WHERE meta::tb(id) != {lit}))>0 {{ THROW 'wrong_table'; }};").unwrap();
    if matches!(name, "inst_relate" | "tubi_relate") {
        sql.push_str(
            "LET $boxes=$b.boxes; LET $poses=$b.poses; LET $infos=$b.infos;
            IF array::len($boxes)>0 { INSERT INTO aabb $boxes RETURN NONE; };
            IF array::len($poses)>0 { INSERT INTO trans $poses RETURN NONE; };
            IF array::len($infos)>0 { INSERT INTO inst_info $infos RETURN NONE; };",
        );
    }
    let keyword = if relation {
        "INSERT RELATION INTO"
    } else {
        "INSERT INTO"
    };
    writeln!(
        sql,
        "{keyword} {tb} $rows RETURN NONE;
        IF (SELECT * FROM $rows.id) != $rows {{ THROW 'row_mismatch'; }};
    }};"
    )
    .unwrap()
}

pub(super) fn sample() -> Manifest {
    let tables = [
        ("pe", Group::Attributes, 36, 28),
        ("BRAN", Group::Attributes, 7, 6),
        ("inst_relate", Group::Model, 22, 18),
        ("room_relate", Group::Room, 9, 12),
    ]
    .into_iter()
    .map(|(name, group, total, target_count)| Table {
        name: name.into(),
        group: group.label().into(),
        total: Some(total),
        target_count,
        fields: catalog::projection(name)
            .unwrap()
            .fields
            .iter()
            .map(|s| (*s).into())
            .collect(),
        ..Default::default()
    })
    .collect();
    Manifest {
        tables,
        excluded: BTreeMap::new(),
        definitions: vec![],
        digest: "mock".into(),
        source_data: BTreeMap::new(),
        evidence: Default::default(),
    }
}
