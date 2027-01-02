//! 以记录 ID 范围分页。每批在目标库的一笔事务内查重、写入和核对，提交后才记进度。
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::{
    Action, Connection, Source, Work, attachments, ddl, failure, field, ident, one, single_result,
};
use std::collections::HashSet;

use crate::db_access::{self, Auth, DbError, DbTarget};
use crate::db_mock;
use crate::proto::{
    self, DbMigrationReport as Report, DbMigrationState as State, LogLevel, db_table_kind,
};
use crate::server::{Shared, Site};
use crate::surreal_cbor::{self, Cbor, RpcReply};

const BATCH: usize = 200;
const BATCH_BYTES: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(60);

fn record_table(v: &Cbor) -> Option<&str> {
    let Cbor::Tag(8, inner) = v else { return None };
    let Cbor::Array(parts) = inner.as_ref() else {
        return None;
    };
    let [Cbor::Text(name), _] = parts.as_slice() else {
        return None;
    };
    Some(name)
}

fn id_of<'a>(row: &'a Cbor, name: &str) -> Result<&'a Cbor, &'static str> {
    field(row, "id")
        .filter(|id| record_table(id) == Some(name))
        .ok_or("记录 ID 无效或不属于所选表")
}

async fn page(
    src: &DbTarget,
    name: &str,
    cursor: Option<&Cbor>,
    limit: &mut usize,
) -> Result<Vec<Cbor>, &'static str> {
    loop {
        let mut vars = vec![
            ("tb".into(), Cbor::Text(name.into())),
            ("lim".into(), Cbor::Int(*limit as i128)),
        ];
        let sql = match cursor {
            None => "SELECT * FROM type::table($tb) LIMIT $lim;",
            Some(last) => {
                vars.push(("last".into(), last.clone()));
                "SELECT * FROM type::thing($tb, record::id($last)>..) LIMIT $lim;"
            }
        };
        match db_access::rpc(src, &Auth::ExternalViewer, sql, vars, TIMEOUT).await {
            Err(DbError::TooLarge) if *limit > 1 => *limit = (*limit / 2).max(1),
            Err(e) => return Err(failure(e)),
            Ok(RpcReply::Statements(mut s)) if s.len() == 1 && s[0].ok => {
                let Cbor::Array(rows) = s.remove(0).result else {
                    return Err("源库分页结果格式不正确");
                };
                if rows.len() > *limit {
                    return Err("源库分页超出请求范围");
                }
                for row in &rows {
                    if Some(id_of(row, name)?) == cursor {
                        return Err("源库分页游标未前进");
                    }
                }
                return Ok(rows);
            }
            _ => return Err("读取源库记录失败，请核对表和读取权限"),
        }
    }
}

// TYPE ANY 也能通过 RELATE 写边。普通对象恰好有 in/out 时，要查询实际图索引才能区分。
async fn edge_ids(src: &DbTarget, w: &Work, rows: &[Cbor]) -> Result<Vec<Cbor>, &'static str> {
    let name = &w.choice.name;
    let mut candidates = vec![];
    for row in rows {
        if ["in", "out"]
            .iter()
            .all(|k| field(row, k).and_then(record_table).is_some())
        {
            candidates.push(id_of(row, name)?.clone());
        }
    }
    if w.pair.source.kind == db_table_kind::RELATION {
        if candidates.len() != rows.len() {
            return Err("关系记录缺少有效的 in / out");
        }
        return Ok(candidates);
    }
    if candidates.is_empty() {
        return Ok(vec![]);
    }
    let sql = format!("SELECT VALUE id FROM $ids WHERE id IN in->{};", ident(name));
    let vars = vec![("ids".into(), Cbor::Array(candidates))];
    let reply = db_access::rpc(src, &Auth::ExternalViewer, &sql, vars, TIMEOUT)
        .await
        .map_err(failure)?;
    if let RpcReply::Statements(mut s) = reply
        && s.len() == 1
        && s[0].ok
        && let Cbor::Array(ids) = s.remove(0).result
        && ids.iter().all(|id| record_table(id) == Some(name))
    {
        return Ok(ids);
    }
    Err("无法核实源库关系记录")
}

fn batch_sql(name: &str) -> String {
    let table = ident(name);
    format!("BEGIN;
        IF array::len((SELECT VALUE id FROM $rows WHERE meta::tb(id) != $tb)) > 0 {{ THROW 'wrong_table'; }};
        IF array::len((SELECT VALUE id FROM $rows.id)) > 0 {{ THROW 'unexpected_existing'; }};
        IF array::len($edges) > 0 {{ INSERT RELATION INTO {table} $rows; }}
        ELSE {{ INSERT INTO {table} $rows; }};
        IF (SELECT * FROM $rows.id) != $rows {{ THROW 'row_mismatch'; }};
        RETURN true;
        COMMIT;")
}

async fn check_endpoints(
    site: &Site,
    src: &DbTarget,
    dst: &DbTarget,
    names: &HashSet<&str>,
    rows: &[Cbor],
    edges: &[Cbor],
) -> Result<(), String> {
    if edges.is_empty() {
        return Ok(());
    }
    let mut expected = [vec![], vec![]];
    for row in rows {
        if !field(row, "id").is_some_and(|i| edges.contains(i)) {
            continue;
        }
        for k in ["in", "out"] {
            let id = field(row, k).ok_or("缺少关系端点")?;
            let table = record_table(id).ok_or("关系端点无效")?;
            let list = &mut expected[usize::from(!names.contains(table))];
            if !list.contains(id) {
                list.push(id.clone());
            }
        }
    }
    for (other, ids) in expected.into_iter().enumerate() {
        if ids.is_empty() {
            continue;
        }
        let sql = "SELECT VALUE id FROM $ids;";
        let vars = vec![("ids".into(), Cbor::Array(ids.clone()))];
        let reply = if other == 0 {
            db_access::rpc(src, &Auth::ExternalViewer, sql, vars, TIMEOUT).await
        } else {
            db_access::read_rpc(site.root(), dst, sql, vars, TIMEOUT).await
        };
        let Cbor::Array(found) = single_result(reply.map_err(failure)?)? else {
            return Err("关系端点检查结果无效".into());
        };
        if ids.iter().any(|id| !found.contains(id)) {
            return Err("关系端点缺失，请同时导入关联表或核实 AMS 数据".into());
        }
    }
    Ok(())
}

// Graph traversal returns actual edge IDs including TYPE ANY, not just declared RELATION tables.
async fn check_clear(
    site: &Site,
    dst: &DbTarget,
    w: &Work,
    clear: &HashSet<&str>,
) -> Result<(), String> {
    let name = &w.choice.name;
    let mut cursor = None;
    let mut seen = 0;
    loop {
        let mut vars = vec![("tb".into(), Cbor::Text(name.clone()))];
        let from = if let Some(id) = cursor.take() {
            vars.push(("last".into(), id));
            "type::thing($tb, record::id($last)>..)"
        } else {
            "type::table($tb)"
        };
        // Traversing a relationship returns its own endpoints as neighbours. They
        // are not cascaded by deleting the relationship; additional edges are.
        let q = format!(
            "SELECT id, in, out, (type::is::record(in) AND type::is::record(out) AND id IN in->{}) AS real_edge, ->? AS outgoing, <-? AS incoming FROM {from} LIMIT {BATCH};",
            ident(name)
        );
        let reply = db_access::read_rpc(site.root(), dst, &q, vars, TIMEOUT)
            .await
            .map_err(failure)?;
        let Cbor::Array(rows) = single_result(reply)? else {
            return Err("无法检查清空影响".into());
        };
        for row in &rows {
            for dir in ["outgoing", "incoming"] {
                let Some(Cbor::Array(ids)) = field(row, dir) else {
                    return Err("无法核实关系边".into());
                };
                if field(row, "real_edge") == Some(&Cbor::Bool(true)) {
                    let endpoint = if dir == "outgoing" { "out" } else { "in" };
                    if ids.len() != 1 || ids.first() != field(row, endpoint) {
                        return Err(format!("{name} 存在嵌套关系或异常端点，不能安全清空"));
                    }
                    continue;
                }
                for edge in ids {
                    let tb = record_table(edge).ok_or("无法识别关联表")?;
                    if !clear.contains(tb) {
                        return Err(format!("清空 {name} 会影响未授权关系表 {tb}"));
                    }
                }
            }
        }
        seen += rows.len() as u64;
        if rows.len() < BATCH {
            break;
        }
        if Some(seen) > w.pair.target_count {
            return Err("清空表数据变化".into());
        }
        cursor = Some(id_of(rows.last().unwrap(), name)?.clone());
    }
    if Some(seen) != w.pair.target_count {
        return Err(format!("{name} 目标行数变化"));
    }
    Ok(())
}

pub(super) async fn preflight(
    site: &Site,
    conn: &Connection,
    work: &[Work],
) -> Result<attachments::Manifest, String> {
    let Source::Viewer(src) = &conn.source else {
        return Ok(Default::default());
    };
    let dst = conn.target(site).await?;
    let names = work.iter().map(|w| w.choice.name.as_str()).collect();
    let clear = work
        .iter()
        .filter(|w| w.pair.target.is_some())
        .map(|w| w.choice.name.as_str())
        .collect();
    let mut refs = attachments::References::default();
    for w in work {
        let name = &w.choice.name;
        if w.pair.target.is_some() {
            check_clear(site, &dst, w, &clear).await?;
        }
        let mut cursor = None;
        let mut limit = BATCH;
        let mut seen = 0;
        loop {
            let rows = page(src, name, cursor.as_ref(), &mut limit).await?;
            if rows.is_empty() {
                break;
            }
            let edges = edge_ids(src, w, &rows).await?;
            check_endpoints(site, src, &dst, &names, &rows, &edges)
                .await
                .map_err(|m| format!("{name}：{m}"))?;
            for row in &rows {
                refs.add(name, row);
            }
            seen += rows.len() as u64;
            if rows.len() < limit {
                break;
            }
            if Some(seen) > w.pair.count {
                return Err("源数据已改变".into());
            }
            cursor = Some(id_of(rows.last().unwrap(), name)?.clone());
        }
        if Some(seen) != w.pair.count {
            return Err(format!("{name} 源行数变化，请重新比对"));
        }
    }
    let root = site.root().to_owned();
    tokio::task::spawn_blocking(move || refs.inspect(&root))
        .await
        .map_err(|_| "附件预检中断")?
}

async fn transaction(dst: &DbTarget, sql: &str) -> Result<(), &'static str> {
    let reply = db_access::rpc(dst, &Auth::Root, sql, vec![], TIMEOUT)
        .await
        .map_err(|_| "未收到事务确认，提交状态未知，须人工核查")?;
    match reply {
        RpcReply::Statements(s) if s.len() == 1 && s[0].ok && s[0].result == Cbor::Bool(true) => {
            Ok(())
        }
        _ => Err("目标库拒绝事务，请核查结构、行数与外部关系"),
    }
}

async fn create(dst: &DbTarget, w: &Work) -> Result<(), &'static str> {
    let statements = ddl::create(&w.pair.source)?;
    transaction(
        dst,
        &format!("BEGIN; {}; RETURN true; COMMIT;", statements.join("; ")),
    )
    .await
}

// Check every count in the same transaction as the deletes. Delete actual edges first.
// No vertex deletion is allowed while any unselected graph edge remains.
async fn clear_all(dst: &DbTarget, work: &[Work]) -> Result<(), &'static str> {
    use std::fmt::Write;
    let mut checks = String::from("BEGIN;");
    let mut edges = String::new();
    let mut nodes = String::new();
    for w in work
        .iter()
        .filter(|w| w.choice.action == Action::ClearImport)
    {
        let t = ident(&w.choice.name);
        let n = w.pair.target_count.ok_or("清空表行数未知")?;
        write!(
            checks,
            "IF ((SELECT count() AS n FROM {t} GROUP ALL)[0].n ?? 0) != {n} {{ THROW 'count'; }};"
        )
        .unwrap();
        // Do not cascade through an edge that is itself a vertex, even if another
        // writer added its neighbour between preflight and this transaction.
        write!(checks,"IF array::len((SELECT VALUE id FROM {t} WHERE type::is::record(in) AND type::is::record(out) AND id IN in->{t} AND ((->?) != [out] OR (<-?) != [in]) LIMIT 1)) > 0 {{ THROW 'nested_edge'; }};").unwrap();
        write!(edges,"DELETE {t} WHERE type::is::record(in) AND type::is::record(out) AND id IN in->{t} RETURN NONE;").unwrap();
        write!(nodes,"IF array::len((SELECT VALUE id FROM {t} WHERE array::len(->?) > 0 OR array::len(<-?) > 0 LIMIT 1)) != 0 {{ THROW 'external'; }}; DELETE {t} RETURN NONE; IF array::len((SELECT VALUE id FROM {t} LIMIT 1)) != 0 {{ THROW 'clear'; }};").unwrap();
    }
    if nodes.is_empty() {
        return Ok(());
    }
    transaction(dst, &format!("{checks}{edges}{nodes}RETURN true;COMMIT;")).await
}

async fn commit(
    dst: &DbTarget,
    w: &Work,
    rows: Vec<Cbor>,
    edges: Vec<Cbor>,
) -> Result<(), &'static str> {
    let sql = batch_sql(&w.choice.name);
    let vars = vec![
        ("rows".into(), Cbor::Array(rows)),
        ("edges".into(), Cbor::Array(edges)),
        ("tb".into(), Cbor::Text(w.choice.name.clone())),
    ];
    match db_access::rpc(dst, &Auth::Root, &sql, vars, TIMEOUT).await {
        Ok(RpcReply::Statements(s)) if s.len() == 1 && s[0].ok => {
            if s[0].result == Cbor::Bool(true) {
                return Ok(());
            }
            Err("写入状态未知，停止迁移，请人工核查目标表")
        }
        Ok(RpcReply::Statements(s)) => {
            for st in s {
                if let Cbor::Text(msg) = st.result {
                    if msg.contains("row_mismatch") {
                        return Err("写入后字段不一致，本批已回滚");
                    }
                    if msg.contains("unexpected_existing") {
                        return Err("出现未预期的同 ID 数据，本批已回滚");
                    }
                    if msg.contains("already contains") {
                        return Err("唯一索引冲突，本批已回滚");
                    }
                }
            }
            Err("目标库拒绝事务，请检查字段约束、索引及关系端点")
        }
        Ok(RpcReply::Error { .. }) => Err("目标库无法执行批次，请检查数据库版本和字段类型"),
        Err(_) => Err("未收到事务确认，本批提交状态未知。请人工核查目标表，禁止直接重试"),
    }
}

struct Runner<'a> {
    site: &'a Site,
    sh: &'a Shared,
    id: u64,
    cancel: Arc<AtomicBool>,
    report: Report,
}

impl Runner<'_> {
    fn publish(&self, persist: bool) {
        self.site
            .update_migration(self.id, self.report.clone(), persist);
        self.sh.publish(self.site);
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    fn committed(&mut self, i: usize, n: u64) {
        let t = &mut self.report.tables[i];
        t.inserted += n;
        *t.batches.get_or_insert(0) += 1;
        self.publish(true);
    }

    fn begin_step(&mut self, i: usize, msg: &str) {
        let t = &mut self.report.tables[i];
        t.state = State::Running;
        t.message = msg.into();
        self.publish(true);
    }

    async fn transfer(
        &mut self,
        i: usize,
        w: &Work,
        src: &DbTarget,
        dst: &DbTarget,
        relations: bool,
    ) -> Result<bool, &'static str> {
        let name = &w.choice.name;
        let mut cursor = None;
        let mut limit = BATCH;
        let mut has_edges = false;
        let mut seen = 0u64;
        while !self.cancelled() {
            let rows = page(src, name, cursor.as_ref(), &mut limit).await?;
            if rows.is_empty() {
                break;
            }
            let short = rows.len() < limit;
            seen += rows.len() as u64;
            if Some(seen) > w.pair.count {
                return Err("源数据已变化");
            }
            cursor = Some(id_of(rows.last().unwrap(), name)?.clone());
            let edge_list = edge_ids(src, w, &rows).await?;
            has_edges |= !edge_list.is_empty();
            let mut rows = rows
                .into_iter()
                .filter(|r| field(r, "id").is_some_and(|id| edge_list.contains(id) == relations))
                .peekable();
            while rows.peek().is_some() {
                if self.cancelled() {
                    return Ok(has_edges);
                }
                let mut bytes = 0;
                let mut batch = vec![];
                while let Some(row) = rows.peek() {
                    let size = surreal_cbor::encode(row).len();
                    if !batch.is_empty() && bytes + size > BATCH_BYTES {
                        break;
                    }
                    bytes += size;
                    batch.push(rows.next().unwrap());
                }
                let n = batch.len() as u64;
                let edges = if relations {
                    batch
                        .iter()
                        .map(|r| id_of(r, name).cloned())
                        .collect::<Result<Vec<_>, _>>()?
                } else {
                    vec![]
                };
                commit(dst, w, batch, edges).await?;
                self.committed(i, n);
            }
            if short {
                break;
            }
        }
        if !self.cancelled() && Some(seen) != w.pair.count {
            return Err("源数据已变化");
        }
        Ok(has_edges)
    }

    async fn run(
        &mut self,
        conn: &Connection,
        work: &[Work],
        manifest: attachments::Manifest,
    ) -> Result<(), &'static str> {
        let Source::Viewer(src) = &conn.source else {
            for (i, w) in work.iter().enumerate() {
                if self.cancelled() {
                    break;
                }
                let name = &w.choice.name;
                self.begin_step(i, "模拟导入");
                db_mock::migration_reset(self.site, name);
                let t = &mut self.report.tables[i];
                t.created = w.pair.target.is_none();
                t.cleared = w.pair.target_count;
                for batch in db_mock::migration_rows(name).chunks(BATCH) {
                    tokio::time::sleep(Duration::from_millis(125)).await;
                    if self.cancelled() {
                        return Ok(());
                    }
                    db_mock::migration_batch(self.site, name, batch);
                    self.committed(i, batch.len() as u64);
                }
                self.report.tables[i].state = State::Succeeded;
                self.publish(true);
            }
            return Ok(());
        };
        let dst = conn.target(self.site).await?;
        let manifest = Arc::new(manifest);
        for (i, item) in manifest.items.iter().enumerate() {
            if self.cancelled() {
                return Ok(());
            }
            self.report.pending_file = Some(item.name.clone());
            self.publish(true);
            let m = manifest.clone();
            tokio::task::spawn_blocking(move || m.install(&m.items[i]))
                .await
                .map_err(|_| "附件任务中断")?
                .map_err(|_| "附件复制或校验失败，检查待核查文件")?;
            if !item.reuse {
                self.report.files.push(item.name.clone());
            }
            self.report.pending_file = None;
            self.publish(true);
        }
        let names = work.iter().map(|w| w.choice.name.clone()).collect();
        let check = super::catalog::snapshot(self.site, conn, Some(&names)).await?;
        if !work
            .iter()
            .all(|w| check.eligible.get(&w.choice.name) == Some(&w.pair))
        {
            return Err("执行前结构、保护范围或数量改变");
        }
        for (i, w) in work.iter().enumerate() {
            if w.pair.target.is_none() {
                if self.cancelled() {
                    return Ok(());
                }
                self.begin_step(i, "正在创建表结构");
                create(&dst, w).await?;
                self.report.tables[i].created = true;
                self.report.tables[i].message = "已建表，等待导入".into();
                self.publish(true);
            }
        }
        let check = super::catalog::snapshot(self.site, conn, Some(&names)).await?;
        for (i, w) in work.iter().enumerate() {
            let p = check
                .eligible
                .get(&w.choice.name)
                .ok_or("建表后结构不一致，未清空")?;
            if p.source != w.pair.source
                || p.count != w.pair.count
                || p.target_count != Some(w.pair.target_count.unwrap_or(0))
                || p.target.as_ref() != Some(w.pair.target.as_ref().unwrap_or(&w.pair.source))
            {
                return Err("建表后结构或行数不符，未清空");
            }
            if w.pair.target.is_some() {
                self.begin_step(i, "正在清空，未确认前需人工核查");
            }
        }
        if self.cancelled() {
            return Ok(());
        }
        clear_all(&dst, work).await?;
        for (i, w) in work.iter().enumerate() {
            self.report.tables[i].cleared = w.pair.target_count;
            self.report.tables[i].message = "待导入".into();
        }
        self.publish(true);
        let mut edges = vec![];
        for (i, w) in work.iter().enumerate() {
            if self.cancelled() {
                return Ok(());
            }
            self.begin_step(i, "导入普通记录");
            if w.pair.source.kind == db_table_kind::RELATION
                || self.transfer(i, w, src, &dst, false).await?
            {
                edges.push(i);
            }
        }
        for i in edges {
            if self.cancelled() {
                return Ok(());
            }
            self.begin_step(i, "导入关系边");
            self.transfer(i, &work[i], src, &dst, true).await?;
        }
        for (i, w) in work.iter().enumerate() {
            if self.cancelled() {
                return Ok(());
            }
            self.begin_step(i, "核对行数与内容");
            let name = &w.choice.name;
            let sql = format!("SELECT count() AS n FROM {} GROUP ALL;", ident(name));
            let Cbor::Array(counts) = one(&dst, &Auth::Root, &sql).await? else {
                return Err("目标行数未知");
            };
            let t = &mut self.report.tables[i];
            let matches = match counts.as_slice() {
                [] => t.inserted == 0,
                [r] => field(r, "n") == Some(&Cbor::Int(t.inserted as i128)),
                _ => false,
            };
            if !matches || Some(t.inserted) != t.total {
                return Err("写入后行数不符");
            }
            t.state = State::Succeeded;
            t.message = "行数及逐批回读核对通过".into();
            self.publish(true);
        }
        Ok(())
    }

    fn finish(mut self, error: Option<&'static str>) {
        self.site.set_job_cancellable(self.id, false);
        let cancelled = self.cancelled();
        for t in &mut self.report.tables {
            if matches!(t.state, State::Pending | State::Running) {
                t.state = if cancelled {
                    State::Cancelled
                } else {
                    State::Failed
                };
                t.message = format!(
                    "{} · {}",
                    t.message,
                    error.unwrap_or("已取消，已提交结果保留")
                );
            }
        }
        let success = self
            .report
            .tables
            .iter()
            .filter(|t| t.state == State::Succeeded)
            .count();
        let failed = self
            .report
            .tables
            .iter()
            .filter(|t| t.state == State::Failed)
            .count();
        let changed: u64 = self
            .report
            .tables
            .iter()
            .map(|t| t.inserted + t.replaced)
            .sum();
        let (exit, outcome) = if cancelled {
            (None, "已取消")
        } else if failed == 0 && !self.report.outstanding.is_empty() {
            (
                Some(proto::EXIT_PARTIAL),
                "部分完成（存在跳过或阻塞的业务表）",
            )
        } else if failed == 0 {
            (Some(0), "已写入")
        } else if success != 0
            || changed != 0
            || !self.report.files.is_empty()
            || self
                .report
                .tables
                .iter()
                .any(|t| t.created || t.cleared.is_some())
        {
            (Some(proto::EXIT_PARTIAL), "部分完成")
        } else {
            (Some(1), "失败")
        };
        let message = format!(
            "数据迁移{outcome}，成功 {success} 张表，失败 {failed} 张表，已确认写入 {changed} 行。{}",
            if failed > 0 || cancelled {
                "已停止，已提交结果保留；请核查明细并人工恢复。"
            } else {
                ""
            }
        );
        self.site.update_migration(self.id, self.report, false);
        self.sh
            .finish_migration(self.site, self.id, exit, message.clone());
        self.sh.agent_log(
            if failed == 0 {
                LogLevel::Info
            } else {
                LogLevel::Warn
            },
            format!("{}任务 {} · {message}", self.site.tag(), self.id),
        );
    }
}

pub(super) fn spawn(
    sh: Arc<Shared>,
    site: Arc<Site>,
    id: u64,
    conn: Arc<Connection>,
    work: Vec<Work>,
    report: Report,
    manifest: attachments::Manifest,
) {
    let cancel = site.job_cancel_flag(id).expect("本地迁移任务有取消标志");
    tokio::spawn(async move {
        let (s, t) = (sh.clone(), site.clone());
        let worker = tokio::spawn(async move {
            let mut runner = Runner {
                sh: &s,
                site: &t,
                id,
                cancel,
                report,
            };
            let result = runner.run(&conn, &work, manifest).await;
            runner.finish(result.err());
        });
        if worker.await.is_err() {
            sh.finish_migration(
                &site,
                id,
                Some(1),
                "迁移任务异常中断，请重新比对后重试".into(),
            );
        }
    });
}
