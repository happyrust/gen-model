#![deny(
    clippy::unwrap_used,
    clippy::panic_in_result_fn,
    clippy::fn_params_excessive_bools,
    clippy::struct_excessive_bools,
    clippy::await_holding_lock,
    clippy::let_underscore_lock
)]

use std::ops::Bound;

use anyhow::bail;
use surrealdb::types::ToSql;
use surrealdb_expr::expr::operator::AssignOperator;
use surrealdb_expr::expr::visit::{Visit, Visitor};
use surrealdb_expr::expr::{Data, Expr, Function, Literal, Part, RecordIdKeyLit, RecordIdLit};
use surrealdb_expr::parser::TopLevelExpr;

#[derive(Debug)]
pub struct ReplayUnsafeRejection {
    detail: String,
}

impl std::fmt::Display for ReplayUnsafeRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "journal 准入拒绝（确定性失败，重试无意义）：{}",
            self.detail
        )
    }
}

impl std::error::Error for ReplayUnsafeRejection {}

pub fn is_replay_unsafe(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<ReplayUnsafeRejection>().is_some())
}

fn reject(detail: String) -> anyhow::Error {
    anyhow::Error::new(ReplayUnsafeRejection { detail })
}

pub fn validate_statement(sql: &str) -> anyhow::Result<()> {
    validate_statement_inner(sql).map_err(|error| reject(format!("{error:#}")))
}

fn validate_statement_inner(sql: &str) -> anyhow::Result<()> {
    let query = surrealdb_expr::parser::parse(sql)
        .map_err(|error| anyhow::anyhow!("journal SurrealQL 解析失败：{error}"))?;
    let statements = &query.expressions;
    let transaction = matches!(statements.first(), Some(TopLevelExpr::Begin(_)));
    if transaction && !matches!(statements.last(), Some(TopLevelExpr::Commit)) {
        bail!("journal 显式事务必须以 COMMIT 收口");
    }
    for (index, top) in statements.iter().enumerate() {
        if matches!(top, TopLevelExpr::Begin(_) | TopLevelExpr::Commit) {
            let is_boundary = transaction && (index == 0 || index + 1 == statements.len());
            if is_boundary {
                continue;
            }
            bail!("journal 只接受包住整段脚本的一对 BEGIN/COMMIT");
        }
        if matches!(top, TopLevelExpr::Cancel) {
            bail!("journal 不接受 CANCEL TRANSACTION");
        }
        let TopLevelExpr::Expr(expr) = top else {
            bail!(
                "journal 语句第 {} 段不满足 ReplaySafe：不允许的控制/元语句",
                index + 1
            );
        };
        validate_single(expr).map_err(|error| {
            anyhow::anyhow!(
                "journal 语句第 {} 段不满足 ReplaySafe：{error}\n语句：{}",
                index + 1,
                expr.to_sql()
            )
        })?;
    }
    Ok(())
}

pub fn is_explicit_transaction(sql: &str) -> bool {
    surrealdb_expr::parser::parse(sql).is_ok_and(|query| {
        matches!(query.expressions.first(), Some(TopLevelExpr::Begin(_)))
            && matches!(query.expressions.last(), Some(TopLevelExpr::Commit))
    })
}

/// 已审计的生成级联删除形态：完整事务，顶层只含 LET、DELETE 与条件删除块。
/// 拒绝同样带 [`ReplayUnsafeRejection`] 标记。
pub fn validate_scoped_delete_transaction(sql: &str) -> anyhow::Result<()> {
    validate_scoped_delete_inner(sql).map_err(|error| reject(format!("{error:#}")))
}

fn validate_scoped_delete_inner(sql: &str) -> anyhow::Result<()> {
    let query = surrealdb_expr::parser::parse(sql)
        .map_err(|error| anyhow::anyhow!("级联删除 SurrealQL 解析失败：{error}"))?;
    let statements = &query.expressions;
    if !matches!(statements.first(), Some(TopLevelExpr::Begin(_)))
        || !matches!(statements.last(), Some(TopLevelExpr::Commit))
    {
        bail!("级联删除必须由一对 BEGIN/COMMIT 包住");
    }
    for top in &statements[1..statements.len() - 1] {
        let TopLevelExpr::Expr(expr) = top else {
            bail!("级联删除事务只允许 LET、DELETE 与 IF 块");
        };
        reject_nondeterministic_expr(expr)?;
        if !matches!(expr, Expr::Let(_) | Expr::Delete(_) | Expr::IfElse(_)) {
            bail!("级联删除事务只允许 LET、DELETE 与 IF 块");
        }
    }
    Ok(())
}

/// 资源门禁用的逻辑写行数估算。显式多行 INSERT 精确计数；带 WHERE 的集合写
/// 只能在执行后知道命中量，先按一条逻辑写计。
pub fn estimate_write_rows(sql: &str) -> anyhow::Result<u64> {
    let query = surrealdb_expr::parser::parse(sql)
        .map_err(|error| anyhow::anyhow!("资源估算 SurrealQL 解析失败：{error}"))?;
    #[derive(Default)]
    struct WriteRows(u64);

    impl Visitor for WriteRows {
        type Error = anyhow::Error;

        fn visit_expr(&mut self, expr: &Expr) -> anyhow::Result<()> {
            self.0 += match expr {
                Expr::Create(write) => write.what.len() as u64,
                Expr::Upsert(write) => write.what.len() as u64,
                Expr::Update(write) => write.what.len().max(1) as u64,
                Expr::Delete(write) => write.what.len().max(1) as u64,
                Expr::Insert(write) => match &write.data {
                    Data::ValuesExpression(rows) => rows.len() as u64,
                    Data::SingleExpression(Expr::Literal(Literal::Array(rows))) => {
                        rows.len() as u64
                    }
                    _ => 1,
                },
                _ => 0,
            };
            expr.visit(self)
        }
    }

    let mut rows = WriteRows::default();
    for top in &query.expressions {
        if let TopLevelExpr::Expr(expr) = top {
            rows.visit_expr(expr)?;
        }
    }
    Ok(rows.0)
}

fn validate_single(expr: &Expr) -> anyhow::Result<()> {
    reject_nondeterministic_expr(expr)?;
    match expr {
        Expr::Create(write) => {
            require_explicit_target("CREATE", &write.what)?;
            validate_data(write.data.as_ref())?;
        }
        Expr::Upsert(write) => {
            require_explicit_target("UPSERT", &write.what)?;
            validate_data(write.data.as_ref())?;
        }
        Expr::Update(write) => {
            require_bounded_target("UPDATE", &write.what, write.cond.is_some())?;
            validate_data(write.data.as_ref())?;
        }
        Expr::Delete(write) => {
            require_bounded_target("DELETE", &write.what, write.cond.is_some())?;
        }
        Expr::Insert(write) => {
            require_insert_ids(&write.data)?;
            validate_data(write.update.as_ref())?;
        }
        Expr::Let(_) => {}
        Expr::Relate(_) => {
            bail!("RELATE 的边 id 随机发号——请改用带显式 id 的 INSERT RELATION")
        }
        _ => bail!("journal 不接受此语句类型（只允许有界写与 LET）"),
    }
    Ok(())
}

fn validate_data(data: Option<&Data>) -> anyhow::Result<()> {
    let assignments = match data {
        Some(Data::SetExpression(items) | Data::UpdateExpression(items)) => items,
        _ => return Ok(()),
    };
    if assignments.iter().any(|item| {
        matches!(
            item.operator,
            AssignOperator::Add | AssignOperator::Subtract | AssignOperator::Extend
        )
    }) {
        bail!("相对更新（+=/-=/+?=）重试重放不收敛，必须写绝对终态");
    }
    Ok(())
}

fn require_explicit_target(kind: &str, values: &[Expr]) -> anyhow::Result<()> {
    if values.len() != 1 || !is_explicit_record(&values[0]) {
        bail!("{kind} 目标必须是单个显式 record id");
    }
    Ok(())
}

fn require_bounded_target(kind: &str, values: &[Expr], has_where: bool) -> anyhow::Result<()> {
    if values.iter().all(is_bounded_target)
        || (has_where && values.iter().all(|value| matches!(value, Expr::Table(_))))
    {
        return Ok(());
    }
    bail!("{kind} 目标必须是显式 record id，或带 WHERE 的单表目标")
}

fn is_bounded_target(value: &Expr) -> bool {
    is_explicit_record(value)
        || matches!(
            value,
            Expr::Literal(Literal::RecordId(lit))
                if lit.table.as_str() == "pe_owner" && is_owner_scoped_range(lit)
        )
        || is_bounded_edge_lookup(value)
}

fn is_bounded_edge_lookup(value: &Expr) -> bool {
    let Expr::Idiom(idiom) = value else {
        return false;
    };
    let Some(first) = idiom.0.first() else {
        return false;
    };
    let explicit_start = match first {
        Part::Start(expr) => matches!(
            expr,
            Expr::Literal(Literal::RecordId(lit))
                if !matches!(&lit.key, RecordIdKeyLit::Generate(_) | RecordIdKeyLit::Range(_))
        ),
        _ => false,
    };
    explicit_start
        && idiom
            .0
            .iter()
            .skip(1)
            .any(|part| matches!(part, Part::Lookup(lookup) if !lookup.what.is_empty()))
}

/// 限制数组范围的两端指向同一个显式 owner，避免无上界或跨 owner 删除。
fn is_owner_scoped_range(lit: &RecordIdLit) -> bool {
    let RecordIdKeyLit::Range(range) = &lit.key else {
        return false;
    };
    let (Some(beg), Some(end)) = (array_bound(&range.start), array_bound(&range.end)) else {
        return false;
    };
    matches!(
        (beg.first(), end.first()),
        (
            Some(Expr::Literal(Literal::RecordId(low))),
            Some(Expr::Literal(Literal::RecordId(high)))
        ) if low == high
            && !matches!(&low.key, RecordIdKeyLit::Generate(_) | RecordIdKeyLit::Range(_))
    )
}

/// 取一个范围端点的数组形制；`Bound::Unbounded` 与非数组端点一律不认。
fn array_bound(bound: &Bound<RecordIdKeyLit>) -> Option<&[Expr]> {
    match bound {
        Bound::Included(RecordIdKeyLit::Array(array))
        | Bound::Excluded(RecordIdKeyLit::Array(array)) => Some(array.as_slice()),
        _ => None,
    }
}

fn is_explicit_record(value: &Expr) -> bool {
    match value {
        Expr::Literal(Literal::RecordId(lit)) => !matches!(
            &lit.key,
            RecordIdKeyLit::Generate(_) | RecordIdKeyLit::Range(_)
        ),
        Expr::Param(_) => true,
        Expr::FunctionCall(call) => matches!(
            &call.receiver,
            Function::Normal(name) if name == "type::record"
        ),
        _ => false,
    }
}

fn require_insert_ids(data: &Data) -> anyhow::Result<()> {
    let has_id = |fields: &Vec<(surrealdb_expr::expr::Idiom, Expr)>| {
        fields.iter().any(|(field, _)| field.to_sql() == "id")
    };
    let obj_has_id = |entries: &[surrealdb_expr::expr::literal::ObjectEntry]| {
        entries.iter().any(|entry| entry.key.as_str() == "id")
    };
    let valid = match data {
        Data::ValuesExpression(rows) => !rows.is_empty() && rows.iter().all(has_id),
        Data::SingleExpression(Expr::Literal(Literal::Object(entries))) => obj_has_id(entries),
        Data::SingleExpression(Expr::Literal(Literal::Array(array))) => {
            !array.is_empty()
                && array.iter().all(|value| {
                    matches!(value, Expr::Literal(Literal::Object(entries)) if obj_has_id(entries))
                })
        }
        _ => false,
    };
    if !valid {
        bail!("INSERT 每行载荷都必须带显式 id 键");
    }
    Ok(())
}

fn reject_nondeterministic_expr(expr: &Expr) -> anyhow::Result<()> {
    struct Determinism;
    impl Visitor for Determinism {
        type Error = anyhow::Error;

        fn visit_function(&mut self, function: &Function) -> anyhow::Result<()> {
            let (Function::Normal(name) | Function::Custom(name)) = function else {
                bail!("journal 不接受脚本或匿名函数");
            };
            if name == "time::now" || name == "rand" || name.starts_with("rand::") {
                bail!("journal 依赖非确定函数 `{name}`");
            }
            Ok(())
        }

        fn visit_record_id_key(&mut self, key: &RecordIdKeyLit) -> anyhow::Result<()> {
            if matches!(key, RecordIdKeyLit::Generate(_)) {
                bail!("journal 不接受自动生成的 record id");
            }
            key.visit(self)
        }
    }
    Determinism.visit_expr(expr)
}

#[cfg(test)]
mod tests {
    use super::{is_replay_unsafe, validate_statement};

    #[test]
    fn a_rejection_is_recognizable_through_context_layers() {
        use anyhow::Context;
        let rejection = validate_statement("CREATE pe SET noun = 'PIPE'")
            .context("save instance data")
            .context("生成根 24384/25728 写入失败")
            .expect_err("裸表 CREATE 必须被拒");
        assert!(is_replay_unsafe(&rejection), "{rejection:#}");
        assert!(
            format!("{rejection:#}").contains("确定性失败"),
            "{rejection:#}"
        );
        let transient = anyhow::anyhow!("ws 连接中断").context("save instance data");
        assert!(!is_replay_unsafe(&transient));
        let flattened = anyhow::anyhow!(
            "{}",
            format!(
                "{:#}",
                validate_statement("CREATE pe SET x = 1").expect_err("裸表 CREATE 必须被拒")
            )
        );
        assert!(
            !is_replay_unsafe(&flattened),
            "字符串化的错误认不出类型是预期行为"
        );
    }

    #[test]
    fn accepts_the_persist_path_statement_shapes() {
        for sql in [
            "UPSERT pe:⟨4000000001_10⟩ CONTENT { noun: 'PIPE', dbnum: 7997 }",
            "UPSERT type::record('pe', $refno) SET noun = 'PIPE'",
            "DELETE inst_relate WHERE dbnum = 7997",
            "DELETE pe_owner:[pe:a, NONE]..=[pe:a, ..]",
            "DELETE pe:⟨1_2⟩->ref_rev",
            "UPDATE pe:a SET deleted = true",
            "INSERT RELATION INTO pe_owner [{ id: pe_owner:[pe:a, 0], in: pe:a, out: pe:b }]",
            "LET $pe = pe:⟨1_2⟩; UPDATE type::record('datacenter_version', $pe) SET status = 'Delete'",
            "INSERT IGNORE INTO datacenter_delete { id: datacenter_delete:7997_3, refno: pe:7997_3, \
             name: '/A-OLD', type: 'BRAN', zone_refno: pe:7997_5, dbnum: 7997, sesno: 12, \
             sesno_time: '2026-09-22T10:00:00+08:00', reason: 'renamed' };",
            "INSERT IGNORE INTO datacenter_delete { id: datacenter_delete:7997_21, refno: pe:7997_21, \
             name: '/E\\'Q\\\\1', type: 'EQUI', zone_refno: NONE, dbnum: 7997, sesno: 30, \
             sesno_time: NONE, reason: 'deleted' };",
        ] {
            validate_statement(sql).unwrap_or_else(|e| panic!("应接受：{sql}\n{e}"));
        }
    }

    #[test]
    fn checks_nested_calls_and_duplicate_updates_before_replay() {
        for sql in [
            "UPSERT pe:a CONTENT { nested: [{ v: rand::uuid() }] }",
            "LET $x = (SELECT VALUE time::now() FROM pe:a)",
            "UPSERT pe:a SET v = (IF true THEN rand() ELSE 0 END)",
            "INSERT INTO pe { id: pe:rand() }",
            "INSERT INTO pe { id: pe:a, n: 0 } ON DUPLICATE KEY UPDATE n += 1",
        ] {
            surrealdb_expr::parser::parse(sql).expect("合法的 SurrealQL");
            assert!(validate_statement(sql).is_err(), "必须拒绝：{sql}");
        }
        validate_statement("UPSERT pe:a SET text = 'rand::uuid()'").expect("保留文本");
    }

    #[test]
    fn rejects_random_values() {
        for sql in [
            "CREATE pe:a SET token = rand()",
            "UPSERT pe:a SET u = rand::uuid()",
            "UPSERT type::record('t', rand::string(8)) SET x = 1",
        ] {
            assert!(validate_statement(sql).is_err(), "应拒绝：{sql}");
        }
        validate_statement("UPSERT pe:a SET brand = 'acme', operand = 2").expect("不应误伤");
    }

    #[test]
    fn rejects_bare_table_targets_and_id_less_inserts() {
        for sql in [
            "CREATE pe SET noun = 'PIPE'",
            "UPSERT inst_relate SET dirty = true",
            "INSERT INTO plain_t { v: 1 }",
            "INSERT RELATION INTO rel_t [{ in: pe:a, out: pe:b }]",
            "DELETE item:[a, NONE]..=[a, ..]",
            "RELATE pe:a->room_relate->pe:b SET room_num = 'R101'",
        ] {
            assert!(validate_statement(sql).is_err(), "应拒绝：{sql}");
        }
    }

    #[test]
    fn rejects_targets_selected_by_runtime_queries() {
        assert!(
            validate_statement(
                "UPDATE (SELECT VALUE id FROM pe WHERE noun = 'PIPE') SET deleted = true"
            )
            .is_err()
        );
        validate_statement("LET $target = pe:a; UPDATE $target SET deleted = true")
            .expect("fixed-value variables remain ReplaySafe");
    }

    #[test]
    fn accepts_only_owner_scoped_pe_owner_ranges() {
        validate_statement("DELETE pe_owner:[pe:a, NONE]..=[pe:a, ..]").expect("单 owner 前缀范围");
        for sql in [
            "DELETE pe_owner:[pe:a, NONE]..",
            "DELETE pe_owner:[pe:a, NONE]..=[pe:z, ..]",
            "DELETE pe_owner:0..=999",
        ] {
            assert!(validate_statement(sql).is_err(), "应拒绝：{sql}");
        }
    }

    #[tokio::test]
    async fn a_scoped_range_keeps_the_neighboring_owner() -> anyhow::Result<()> {
        let db = surrealdb::engine::any::connect("mem://").await?;
        db.use_ns("journal").use_db("owner_range").await?;
        db.query(
            "CREATE pe_owner:[pe:a,1] SET slot=1;
             CREATE pe_owner:[pe:a,2] SET slot=2;
             CREATE pe_owner:[pe:b,3] SET slot=3;",
        )
        .await?
        .check()?;
        let delete = "DELETE pe_owner:[pe:a, NONE]..=[pe:a, ..]";
        validate_statement(delete)?;
        db.query(delete).await?.check()?;
        let slots: Vec<i64> = db
            .query("SELECT VALUE slot FROM pe_owner;")
            .await?
            .check()?
            .take(0)?;
        assert_eq!(slots, vec![3]);
        Ok(())
    }

    #[test]
    fn rejects_clock_anywhere_in_journal() {
        for sql in [
            "DELETE ses WHERE date < time::now()",
            "UPSERT type::record('t', time::now()) SET x = 1",
            "UPSERT log:x CONTENT { at: time::now(), msg: 'ok' }",
        ] {
            assert!(validate_statement(sql).is_err(), "应拒绝：{sql}");
        }
    }

    #[test]
    fn rejects_relative_updates() {
        assert!(validate_statement("UPDATE pe:a SET n += 1").is_err());
        assert!(validate_statement("UPDATE pe:a SET n -= 1").is_err());
        assert!(
            validate_statement("UPDATE pe:a SET msg = '--', n += 1").is_err(),
            "字符串里的注释符不能截断后续 AST"
        );
        validate_statement("UPSERT pe:a SET msg = 'a;b -- literal'")
            .expect("字符串里的分号和注释符必须由 parser 正确处理");
    }

    #[test]
    fn multi_statement_scripts_report_the_offending_segment() {
        let error = validate_statement(
            "UPSERT pe:a SET x = 1;\nCREATE pe SET y = 2;\nUPSERT pe:b SET z = 3",
        )
        .expect_err("中段违规应被拒绝");
        assert!(error.to_string().contains("第 2 段"), "{error}");
    }

    #[test]
    fn accepts_only_complete_outer_transactions() {
        validate_statement(
            "BEGIN TRANSACTION; DELETE pe:a->ref_rev; UPSERT pe:a SET noun = 'PIPE'; COMMIT TRANSACTION;",
        )
        .expect("完整外层事务可作为一个原子 journal 单元");
        assert!(validate_statement("BEGIN TRANSACTION; UPSERT pe:a SET x = 1").is_err());
        assert!(validate_statement("BEGIN; UPSERT pe:a SET x = 1; CANCEL; COMMIT").is_err());
    }
}
