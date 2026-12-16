//! 以记录 ID 范围分页。每批在目标库的一笔事务内查重、写入和核对，提交后才记进度。
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::{Connection, Source, Work, failure, field, ident, one};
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

fn batch_sql(name: &str, replace: bool) -> String {
    let table = ident(name);
    let choose = if replace {
        "$rows"
    } else {
        "(SELECT * FROM $rows WHERE id NOT IN $existing)"
    };
    let normal = if replace {
        "FOR $row IN $normal { UPSERT $row.id CONTENT $row; };".to_string()
    } else {
        format!("INSERT INTO {table} $normal;")
    };
    // UPDATE CONTENT 不能更改边的 in/out。只重建本批同 ID 且确实为边的记录，绝不删除普通顶点。
    let (check_edges, replace_edges) = if replace {
        (
            format!(
                "LET $old_edges = SELECT VALUE id FROM $existing
                WHERE type::is::record(in) AND type::is::record(out) AND id IN in->{table};
            LET $matched = SELECT VALUE id FROM $existing WHERE id IN $edges;
            IF $old_edges != $matched {{ THROW 'edge_kind'; }};"
            ),
            "DELETE $old_edges;",
        )
    } else {
        (String::new(), "")
    };
    format!("BEGIN;
        IF array::len((SELECT VALUE id FROM $rows WHERE meta::tb(id) != $tb)) > 0 {{ THROW 'wrong_table'; }};
        LET $existing = SELECT VALUE id FROM $rows.id;
        {check_edges}
        LET $write = {choose};
        LET $normal = SELECT * FROM $write WHERE id NOT IN $edges;
        LET $rel = SELECT * FROM $write WHERE id IN $edges;
        IF array::len($normal) > 0 {{ {normal} }};
        IF array::len($rel) > 0 {{ {replace_edges} INSERT RELATION INTO {table} $rel; }};
        IF (SELECT * FROM $write.id) != $write {{ THROW 'row_mismatch'; }};
        RETURN array::len($existing);
        COMMIT;")
}

async fn commit(
    dst: &DbTarget,
    w: &Work,
    rows: Vec<Cbor>,
    edges: Vec<Cbor>,
) -> Result<u64, &'static str> {
    let n = rows.len() as u64;
    let sql = batch_sql(&w.choice.name, w.choice.replace);
    let vars = vec![
        ("rows".into(), Cbor::Array(rows)),
        ("edges".into(), Cbor::Array(edges)),
        ("tb".into(), Cbor::Text(w.choice.name.clone())),
    ];
    match db_access::rpc(dst, &Auth::Root, &sql, vars, TIMEOUT).await {
        Ok(RpcReply::Statements(s)) if s.len() == 1 && s[0].ok => {
            if let Cbor::Int(existing) = s[0].result
                && (0..=n as i128).contains(&existing)
            {
                return Ok(existing as u64);
            }
            Err("未能确认本批写入数，请重新比对后重试")
        }
        Ok(RpcReply::Statements(s)) => {
            for st in s {
                if let Cbor::Text(msg) = st.result {
                    if msg.contains("row_mismatch") {
                        return Err("写入后字段不一致，本批已回滚");
                    }
                    if msg.contains("edge_kind") {
                        return Err("同 ID 记录的关系类型不同，本批已回滚");
                    }
                    if msg.contains("already contains") {
                        return Err("唯一索引冲突，本批已回滚");
                    }
                }
            }
            Err("目标库拒绝事务，请检查字段约束、索引及关系端点")
        }
        Ok(RpcReply::Error { .. }) => Err("目标库无法执行批次，请检查数据库版本和字段类型"),
        Err(_) => Err("未收到事务确认，本批提交状态未知。请重新比对后按 ID 重试"),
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

    fn committed(&mut self, i: usize, n: u64, existing: u64) {
        let t = &mut self.report.tables[i];
        t.inserted += n - existing;
        if t.replace {
            t.replaced += existing;
        } else {
            t.skipped += existing;
        }
        self.publish(false);
    }

    async fn table(
        &mut self,
        i: usize,
        w: &Work,
        db: Option<(&DbTarget, &DbTarget)>,
    ) -> Result<(), &'static str> {
        let name = &w.choice.name;
        let Some((src, dst)) = db else {
            let rows = db_mock::migration_rows(name);
            for batch in rows.chunks(BATCH) {
                tokio::time::sleep(Duration::from_millis(125)).await;
                if self.cancelled() {
                    break;
                }
                let existing = db_mock::migration_batch(self.site, name, batch, w.choice.replace);
                self.report.tables[i].created = w.pair.target.is_none();
                self.committed(i, batch.len() as u64, existing);
            }
            return Ok(());
        };
        if w.pair.target.is_none() {
            let mode = match w
                .pair
                .source
                .constraints
                .as_ref()
                .and_then(|v| field(v, "kind"))
            {
                Some(Cbor::Text(k)) if k == "NORMAL" => "NORMAL",
                _ => "ANY",
            };
            let sql = format!(
                "DEFINE TABLE {} TYPE {mode} SCHEMALESS PERMISSIONS NONE;",
                ident(name)
            );
            one(dst, &Auth::Root, &sql)
                .await
                .map_err(|_| "创建目标表失败，可能已由其他操作建表，请重新比对")?;
            self.report.tables[i].created = true;
        }
        let mut cursor = None;
        let mut limit = BATCH;
        while !self.cancelled() {
            let rows = page(src, name, cursor.as_ref(), &mut limit).await?;
            if rows.is_empty() {
                break;
            }
            let short = rows.len() < limit;
            cursor = Some(id_of(rows.last().unwrap(), name)?.clone());
            let mut rows = rows.into_iter().peekable();
            while rows.peek().is_some() {
                if self.cancelled() {
                    return Ok(());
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
                let n = batch.len();
                if bytes >= BATCH_BYTES / 2 {
                    limit = limit.min(n);
                }
                let edges = edge_ids(src, w, &batch).await?;
                if self.cancelled() {
                    return Ok(());
                }
                let existing = commit(dst, w, batch, edges).await?;
                self.committed(i, n as u64, existing);
            }
            if short {
                break;
            }
        }
        Ok(())
    }

    async fn run(&mut self, conn: &Connection, work: &[Work]) -> Result<(), &'static str> {
        let db = match &conn.source {
            Source::Viewer(src) => Some((src, conn.target(self.site).await?)),
            Source::Sample => None,
        };
        for (i, w) in work.iter().enumerate() {
            if self.cancelled() {
                break;
            }
            self.report.tables[i].state = State::Running;
            self.publish(true);
            let result = self.table(i, w, db.as_ref().map(|(s, t)| (*s, t))).await;
            let cancelled = self.cancelled();
            let t = &mut self.report.tables[i];
            t.state = match result {
                Err(msg) => {
                    t.message = msg.into();
                    State::Failed
                }
                Ok(()) if cancelled => State::Cancelled,
                Ok(()) => State::Succeeded,
            };
            let level = if t.state == State::Failed {
                LogLevel::Warn
            } else {
                LogLevel::Info
            };
            let line = format!(
                "{} · 新增 {}，替换 {}，跳过 {}。{}",
                t.name, t.inserted, t.replaced, t.skipped, t.message
            );
            self.site.append_init_log(self.id, level, line);
            self.site.bump_logs();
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
                t.message = error.unwrap_or("已取消，已提交批次保留").into();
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
        } else if failed == 0 {
            (Some(0), "已完成")
        } else if success != 0 || changed != 0 {
            (Some(proto::EXIT_PARTIAL), "部分完成")
        } else {
            (Some(1), "失败")
        };
        let message = format!(
            "数据迁移{outcome}，成功 {success} 张表，失败 {failed} 张表，已确认写入 {changed} 行。{}",
            error.unwrap_or("")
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
            let result = runner.run(&conn, &work).await;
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
