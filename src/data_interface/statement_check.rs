//! 写语句的校验和估行。原来是 `staging/replay_safe.rs`，暂存窗口退役后搬到这里，内容没改。
//! 生产代码里还在用它的：`pe_batch` 用 [`estimate_write_rows`] 估行，`manifold_bool` 用
//! [`validate_statement`] 校验。下面是它在暂存时期的原说明。
//!
//! ReplaySafe 语句规范 + journal validator（ADR-017 §4 / 开发方案 T0.5）。
//!
//! 语句日志不是 redo log：写回是把**语句文本**按原序对持久层重放，且写回失败后
//! 会拿同一份 journal 整体重试。要让「重放 = 直写」且「重试收敛」，进日志的语句
//! 必须满足下列规范（机械可判的部分由 [`validate_statement`] 在 `execute()` 入口
//! 强制；「不以执行时刻的全库查询结果选择写入目标」的完整判定属于 T2.5 的读写集
//! 分类审计，不在文本层）：
//!
//! - **R1 目标显式固定**：`CREATE` / `UPSERT` 的直接目标必须是显式 record id
//!   （`table:id`、`type::record(..)`、或提前算好的 `$变量`）；`INSERT` /
//!   `INSERT RELATION` 的载荷必须带显式 `id` 键。裸表目标要么随机发号（重放产
//!   生新行）、要么全表写（目标由执行时刻的表内容决定），一律拒绝。
//! - **R2 不依赖随机值**：禁止 `rand` 族（含 `rand::uuid` 等）。
//! - **R3 不依赖时钟**：journal 禁止 `time::now()`；信息性时间戳只属于不重放的
//!   commit tail。这样不需要猜测函数位于赋值还是目标表达式。
//! - **R4 禁止相对更新**：`+=` / `-=` 重试重放不收敛（chunk 部分提交后整份
//!   journal 重试会二次累加）。写绝对终态。
//!
//! 与 F2（`docs/2026-08-05_fork-surreal-compat-findings.md`）呼应：本仓历史上
//! `define_common_functions` 静默吞语句错误，validator 与执行器不得继承——凡进
//! 暂存或进日志的语句必须 `check()`。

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
use surrealdb_expr::expr::{
    Data, Expr, Function, FunctionCall, Literal, Part, RecordIdKeyLit, RecordIdLit,
};
use surrealdb_expr::parser::TopLevelExpr;

/// journal 准入拒绝：**确定性失败**——同一条语句重放多少次都会再次被拒，
/// 与瞬时故障（断连、锁冲突）本质不同，重试没有意义。
///
/// 生成路径捕获到链上有它时直接判死（attempts 置顶、立即阻断），不再烧
/// 昂贵的生成重试（2026-08-11 现场：删除清理被拒 → 5 次生成全跑完才阻断）。
/// 依赖错误**链**传递：中途把错误 `format!` 成字符串会弄丢类型，包装一律用
/// `.context()`。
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

/// 错误链上是否有 journal 准入拒绝（确定性失败）。
pub fn is_replay_unsafe(error: &anyhow::Error) -> bool {
    error
        .chain()
        .any(|cause| cause.downcast_ref::<ReplayUnsafeRejection>().is_some())
}

fn reject(detail: String) -> anyhow::Error {
    anyhow::Error::new(ReplayUnsafeRejection { detail })
}

/// 校验一段将进入语句日志的 SQL（可含多条语句）。
///
/// 拒绝即整段拒绝：不合规语句不进暂存、不进日志。解析、注释和字符串边界全部
/// 交给与执行端相同的 SurrealQL parser，validator 不再维护第二套 lexer。
/// 拒绝错误带 [`ReplayUnsafeRejection`] 类型标记，调用链用 [`is_replay_unsafe`]
/// 区分「确定性拒绝」与瞬时失败。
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

pub(crate) fn is_explicit_transaction(sql: &str) -> bool {
    surrealdb_expr::parser::parse(sql).is_ok_and(|query| {
        matches!(query.expressions.first(), Some(TopLevelExpr::Begin(_)))
            && matches!(query.expressions.last(), Some(TopLevelExpr::Commit))
    })
}

/// 已审计的生成级联删除形态：完整事务，顶层只含 LET、DELETE 与条件删除块。
/// 拒绝同样带 [`ReplayUnsafeRejection`] 标记。
pub(crate) fn validate_scoped_delete_transaction(sql: &str) -> anyhow::Result<()> {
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
    Ok(query
        .expressions
        .iter()
        .filter_map(|top| match top {
            TopLevelExpr::Expr(expr) => Some(expr),
            _ => None,
        })
        .map(|expr| match expr {
            Expr::Create(write) => write.what.len() as u64,
            Expr::Upsert(write) => write.what.len() as u64,
            Expr::Update(write) => write.what.len().max(1) as u64,
            Expr::Delete(write) => write.what.len().max(1) as u64,
            Expr::Insert(write) => match &write.data {
                Data::ValuesExpression(rows) => rows.len() as u64,
                Data::SingleExpression(Expr::Literal(Literal::Array(rows))) => rows.len() as u64,
                _ => 1,
            },
            // ponytail: WHERE 集合写按 1 行代理；若实测资源门禁低报，再接执行响应计数。
            _ => 0,
        })
        .sum())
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
            validate_data(Some(&write.data))?;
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

/// `pe_owner:[<owner>, <槽位区间>]`：两侧边界都是数组，且第 0 位是**同一个**显式
/// record。这样的范围恰好圈住一个 owner 的全部槽位，界与显式 id 一样硬。
///
/// 只认表名是不够的，两种写法都能过表名那关却圈到别人头上，而且都不报错：
///
/// - `pe_owner:[owner, NONE]..`——上界漏写。它从该 owner 起一路删到表尾，
///   相邻 owner 的成员块一起没（fork 2.1.4 实测，`status = OK`）。这不是假想
///   威胁：2026-08-07 的一次编辑真的把它写到过工作区里，靠渲染器的字面量断言
///   才拦下——那条断言只护得住这一个调用方。
/// - `pe_owner:[owner_a, NONE]..=[owner_z, ..]`——跨 owner。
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
        Expr::Literal(Literal::RecordId(lit)) => {
            !matches!(&lit.key, RecordIdKeyLit::Generate(_) | RecordIdKeyLit::Range(_))
        }
        Expr::Param(_) => true,
        Expr::FunctionCall(call) => matches!(
            &call.receiver,
            Function::Normal(name) if name == "type::record" || name == "type::thing"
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

fn check_function_call(call: &FunctionCall) -> anyhow::Result<()> {
    match &call.receiver {
        Function::Normal(name) | Function::Custom(name) => {
            if name == "time::now" || name == "rand" || name.starts_with("rand::") {
                bail!("journal 依赖非确定函数 `{name}`");
            }
        }
        _ => bail!("journal 不接受脚本或匿名函数"),
    }
    for arg in &call.arguments {
        reject_nondeterministic_expr(arg)?;
    }
    Ok(())
}

fn reject_nondeterministic_expr(expr: &Expr) -> anyhow::Result<()> {
    match expr {
        Expr::FunctionCall(call) => check_function_call(call),
        Expr::Literal(lit) => reject_nondeterministic_literal(lit),
        Expr::Block(block) => block.0.iter().try_for_each(reject_nondeterministic_expr),
        Expr::Prefix { expr, .. } => reject_nondeterministic_expr(expr),
        Expr::Postfix { expr, op } => {
            reject_nondeterministic_expr(expr)?;
            match op {
                surrealdb_expr::expr::operator::PostfixOperator::MethodCall(_, args)
                | surrealdb_expr::expr::operator::PostfixOperator::Call(args) => {
                    args.iter().try_for_each(reject_nondeterministic_expr)
                }
                _ => Ok(()),
            }
        }
        Expr::Binary { left, right, .. } => {
            reject_nondeterministic_expr(left)?;
            reject_nondeterministic_expr(right)
        }
        Expr::Idiom(idiom) => idiom.0.iter().try_for_each(reject_nondeterministic_part),
        Expr::Closure(closure) => reject_nondeterministic_expr(&closure.body),
        Expr::Return(out) => reject_nondeterministic_expr(&out.what),
        Expr::Throw(inner) => reject_nondeterministic_expr(inner),
        Expr::IfElse(stmt) => {
            for (cond, body) in &stmt.exprs {
                reject_nondeterministic_expr(cond)?;
                reject_nondeterministic_expr(body)?;
            }
            if let Some(close) = &stmt.close {
                reject_nondeterministic_expr(close)?;
            }
            Ok(())
        }
        Expr::Create(w) => {
            w.what.iter().try_for_each(reject_nondeterministic_expr)?;
            w.data.as_ref().map_or(Ok(()), reject_nondeterministic_data)
        }
        Expr::Upsert(w) => {
            w.what.iter().try_for_each(reject_nondeterministic_expr)?;
            w.data.as_ref().map_or(Ok(()), reject_nondeterministic_data)?;
            if let Some(c) = &w.cond {
                reject_nondeterministic_expr(&c.0)?;
            }
            Ok(())
        }
        Expr::Update(w) => {
            w.what.iter().try_for_each(reject_nondeterministic_expr)?;
            w.data.as_ref().map_or(Ok(()), reject_nondeterministic_data)?;
            if let Some(c) = &w.cond {
                reject_nondeterministic_expr(&c.0)?;
            }
            Ok(())
        }
        Expr::Delete(w) => {
            w.what.iter().try_for_each(reject_nondeterministic_expr)?;
            if let Some(c) = &w.cond {
                reject_nondeterministic_expr(&c.0)?;
            }
            Ok(())
        }
        Expr::Insert(w) => {
            if let Some(into) = &w.into {
                reject_nondeterministic_expr(into)?;
            }
            reject_nondeterministic_data(&w.data)?;
            w.update.as_ref().map_or(Ok(()), reject_nondeterministic_data)
        }
        Expr::Let(w) => reject_nondeterministic_expr(&w.what),
        Expr::Relate(w) => {
            reject_nondeterministic_expr(&w.from)?;
            reject_nondeterministic_expr(&w.through)?;
            reject_nondeterministic_expr(&w.to)?;
            w.data.as_ref().map_or(Ok(()), reject_nondeterministic_data)
        }
        Expr::Select(s) => {
            s.what.iter().try_for_each(reject_nondeterministic_expr)?;
            if let Some(c) = &s.cond {
                reject_nondeterministic_expr(&c.0)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn reject_nondeterministic_literal(lit: &Literal) -> anyhow::Result<()> {
    match lit {
        Literal::Array(items) | Literal::Set(items) => {
            items.iter().try_for_each(reject_nondeterministic_expr)
        }
        Literal::Object(entries) => entries
            .iter()
            .try_for_each(|e| reject_nondeterministic_expr(&e.value)),
        Literal::RecordId(rec) => reject_nondeterministic_record_key(&rec.key),
        _ => Ok(()),
    }
}

fn reject_nondeterministic_record_key(key: &RecordIdKeyLit) -> anyhow::Result<()> {
    match key {
        RecordIdKeyLit::Array(items) => items.iter().try_for_each(reject_nondeterministic_expr),
        RecordIdKeyLit::Object(entries) => entries
            .iter()
            .try_for_each(|e| reject_nondeterministic_expr(&e.value)),
        RecordIdKeyLit::Range(range) => {
            match &range.start {
                Bound::Included(k) | Bound::Excluded(k) => reject_nondeterministic_record_key(k)?,
                Bound::Unbounded => {}
            }
            match &range.end {
                Bound::Included(k) | Bound::Excluded(k) => reject_nondeterministic_record_key(k)?,
                Bound::Unbounded => {}
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn reject_nondeterministic_part(part: &Part) -> anyhow::Result<()> {
    match part {
        Part::Where(e) | Part::Value(e) | Part::Start(e) => reject_nondeterministic_expr(e),
        Part::Method(_, args) => args.iter().try_for_each(reject_nondeterministic_expr),
        Part::Lookup(lookup) => {
            if let Some(c) = &lookup.cond {
                reject_nondeterministic_expr(&c.0)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn reject_nondeterministic_data(data: &Data) -> anyhow::Result<()> {
    match data {
        Data::SetExpression(items) | Data::UpdateExpression(items) => items
            .iter()
            .try_for_each(|a| reject_nondeterministic_expr(&a.value)),
        Data::PatchExpression(e)
        | Data::MergeExpression(e)
        | Data::ReplaceExpression(e)
        | Data::ContentExpression(e)
        | Data::SingleExpression(e) => reject_nondeterministic_expr(e),
        Data::ValuesExpression(rows) => rows
            .iter()
            .try_for_each(|row| row.iter().try_for_each(|(_, e)| reject_nondeterministic_expr(e))),
        Data::EmptyExpression | Data::UnsetExpression(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::{is_replay_unsafe, validate_statement};

    /// 准入拒绝必须能沿错误链被认出来（生成路径据此判死而不是烧重试）。
    /// 特意穿过两层 `.context()`：中途任何一层把错误 format 成字符串都会让
    /// 这条测试变红——那正是要防的链断。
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

        // 拍平成字符串会弄丢类型——钉住「不能这么包」这件事本身。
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
        // 解析窗口 / 生成产物的常规形态：显式 id 的 UPSERT / DELETE / INSERT RELATION。
        for sql in [
            "UPSERT pe:⟨4000000001_10⟩ CONTENT { noun: 'PIPE', dbnum: 7997 }",
            "UPSERT type::record('pe', $refno) SET noun = 'PIPE'",
            "DELETE inst_relate WHERE dbnum = 7997",
            "DELETE pe_owner:[pe:a, NONE]..=[pe:a, ..]",
            "DELETE pe:⟨1_2⟩->ref_rev",
            "UPDATE pe:a SET deleted = true",
            "INSERT RELATION INTO pe_owner [{ id: pe_owner:[pe:a, 0], in: pe:a, out: pe:b }]",
            "LET $pe = pe:⟨1_2⟩; UPDATE type::record('datacenter_version', $pe) SET status = 'Delete'",
            // 交付删除事件：ID 只取 refno 值，INSERT IGNORE 让首次事件赢。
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
    fn rejects_random_values() {
        for sql in [
            "CREATE pe:a SET token = rand()",
            "UPSERT pe:a SET u = rand::uuid()",
            "UPSERT type::record('t', rand::string(8)) SET x = 1",
        ] {
            assert!(validate_statement(sql).is_err(), "应拒绝：{sql}");
        }
        // 普通词里含 rand 不误伤。
        validate_statement("UPSERT pe:a SET brand = 'acme', operand = 2").expect("不应误伤");
    }

    #[test]
    fn rejects_bare_table_targets_and_id_less_inserts() {
        for sql in [
            "CREATE pe SET noun = 'PIPE'",         // 随机发号
            "UPSERT inst_relate SET dirty = true", // 全表写
            "INSERT INTO plain_t { v: 1 }",        // 载荷无 id
            "INSERT RELATION INTO rel_t [{ in: pe:a, out: pe:b }]",
            "DELETE item:[a, NONE]..=[a, ..]", // record range 只为 pe_owner 审计放行
            // RELATE 的边 id 无法显式指定，重放必然造新边。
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

    /// `pe_owner` 的范围放行卡的是**形状**，不是表名。
    ///
    /// 只比表名的话，两种越界写法都能进 journal，而且执行时都不报错——写回照样
    /// 提交，相邻 owner 的成员块凭空消失，没有任何东西会喊。第一条是 2026-08-07
    /// 真实漏进工作区的那一发，留作回归。
    #[test]
    fn accepts_only_owner_scoped_pe_owner_ranges() {
        validate_statement("DELETE pe_owner:[pe:a, NONE]..=[pe:a, ..]").expect("单 owner 前缀范围");

        for sql in [
            "DELETE pe_owner:[pe:a, NONE]..", // 上界漏写：一路删到表尾
            "DELETE pe_owner:[pe:a, NONE]..=[pe:z, ..]", // 跨 owner
            "DELETE pe_owner:0..=999",        // 非数组端点
        ] {
            assert!(validate_statement(sql).is_err(), "应拒绝：{sql}");
        }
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
