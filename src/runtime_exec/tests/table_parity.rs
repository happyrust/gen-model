//! 持久层逐表对拍与「一个 SurrealDB 实例 + 生产 schema」的中性载体。
//! 从 `staging/parity.rs`（kv-mem 暂存黄金等价 harness）抽出来的那一半**与暂存无关**：
//! 任何「两个引擎 / 两条路径 / 两次执行的终态是否逐表相等」的对拍都用它——
//! 直写版崩溃重放对拍（`direct_window_replay_parity`，spec 035 T171）、fork↔mem 一致性
//! 套件、以及 P3 之后把 `mem://` 当载体的单测。暂存目录随 ADR-056 P3 整体删除时，
//! - 快照是 `INFO FOR DB` 枚举表名 + 逐表 `SELECT * ORDER BY id` 的 serde 序列化文本：

use std::collections::{BTreeMap, BTreeSet};

use surrealdb::Surreal;
use surrealdb::engine::any::{Any, connect};

/// 中途 diff 时排除的控制面表（I1 豁免面）。
/// 房间归属版本按提交次数递增，重放和回退时单独检查失效，业务终态不比较次数和时间。
pub const CONTROL_PLANE_TABLES: [&str; 5] = [
    "room_member_epoch",
    "dbnum_watermark",
    "dbnum_write_state",
    "queue_control",
    aios_core::model_storage::STORAGE_VERSION_TABLE,
];

/// 起一个全新的 `mem://` 实例并切到 `ns`/`db`。**不装 schema**——要生产 schema
/// 再调 [`init_schema_on`]，两步分开是为了让「无 schema 的裸实例」也能当对照组。
pub async fn fresh_mem_db(ns: &str, db: &str) -> anyhow::Result<Surreal<Any>> {
    let handle = connect("mem://")
        .await
        .map_err(|error| anyhow::anyhow!("mem:// 实例启动失败: {error}"))?;
    handle
        .use_ns(ns)
        .use_db(db)
        .await
        .map_err(|error| anyhow::anyhow!("切换 {ns}/{db} 失败: {error}"))?;
    Ok(handle)
}

pub use crate::runtime_exec::schema_install::init_schema_on;

/// 按顺序逐条执行并 `check()`；失败时把那条 SQL 原样带在错误里。
pub async fn apply_all(db: &Surreal<Any>, statements: &[String]) -> anyhow::Result<()> {
    for sql in statements {
        db.query(sql)
            .await
            .map_err(|error| anyhow::anyhow!("执行失败（传输）: {sql}\n{error}"))?
            .check()
            .map_err(|error| anyhow::anyhow!("执行失败（语句）: {sql}\n{error}"))?;
    }
    Ok(())
}

/// `INFO FOR DB` 里的全部表名，升序。
pub async fn table_names(db: &Surreal<Any>) -> anyhow::Result<Vec<String>> {
    let mut response = db
        .query("INFO FOR DB")
        .await
        .map_err(|error| anyhow::anyhow!("INFO FOR DB 失败: {error}"))?;
    let info: surrealdb::Value = response
        .take(0)
        .map_err(|error| anyhow::anyhow!("读取 INFO FOR DB 结果失败: {error}"))?;
    let info_json = serde_json::to_value(&info)?;
    let mut tables: Vec<String> = info_json
        .pointer("/Object/tables/Object")
        .and_then(|value| value.as_object())
        .map(|map| map.keys().cloned().collect())
        .unwrap_or_default();
    tables.sort();
    Ok(tables)
}

async fn rows_text(db: &Surreal<Any>, table: &str) -> anyhow::Result<String> {
    let mut response = db
        .query(format!("SELECT * FROM `{table}` ORDER BY id"))
        .await
        .map_err(|error| anyhow::anyhow!("读取表 {table} 失败: {error}"))?;
    let rows: surrealdb::Value = response
        .take(0)
        .map_err(|error| anyhow::anyhow!("取表 {table} 行失败: {error}"))?;
    Ok(serde_json::to_string(&rows)?)
}

/// 数据面逐表快照：排除 [`CONTROL_PLANE_TABLES`] 后，表名 → 该表全部行的序列化文本。
pub async fn snapshot_data_tables(db: &Surreal<Any>) -> anyhow::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for table in table_names(db).await? {
        if CONTROL_PLANE_TABLES.contains(&table.as_str()) {
            continue;
        }
        let rows = rows_text(db, &table).await?;
        out.insert(table, rows);
    }
    Ok(out)
}

/// 读取当前测试实例的房间归属版本，检查库内只有一条有效记录。
pub async fn member_epoch(db: &Surreal<Any>) -> u64 {
    #[derive(serde::Deserialize)]
    struct Stamp {
        singleton: bool,
        value: u64,
        updated_at: String,
    }
    let stamps: Vec<Stamp> = db
        .query("SELECT id = room_member_epoch:current AS singleton, `value`, <string> updated_at AS updated_at FROM room_member_epoch")
        .await
        .expect("query member epoch")
        .check()
        .expect("member epoch statement")
        .take(0)
        .expect("decode member epoch");
    assert_eq!(stamps.len(), 1, "房间归属版本必须只有一条记录");
    let stamp = &stamps[0];
    assert!(stamp.singleton && stamp.value > 0);
    chrono::DateTime::parse_from_rfc3339(&stamp.updated_at).expect("valid member epoch timestamp");
    stamp.value
}

/// 全部表（含控制面）的逐表快照，拼成一段可直接 `assert_eq!` 的文本。
pub async fn snapshot_tables(db: &Surreal<Any>) -> anyhow::Result<String> {
    let mut out = String::new();
    for table in table_names(db).await? {
        let rows = rows_text(db, &table).await?;
        out.push_str(&format!("== {table} ==\n{rows}\n"));
    }
    Ok(out)
}

/// 两份数据面快照里内容不同（或只在一边存在）的表名集合。
pub fn changed_data_tables(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> BTreeSet<String> {
    before
        .iter()
        .filter(|(table, rows)| after.get(*table) != Some(*rows))
        .map(|(table, _)| table.clone())
        .chain(
            after
                .keys()
                .filter(|table| !before.contains_key(*table))
                .cloned(),
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_tables_report_both_sides() {
        let before = BTreeMap::from([
            ("pe".to_string(), "[a]".to_string()),
            ("only_before".to_string(), "[x]".to_string()),
            ("same".to_string(), "[s]".to_string()),
        ]);
        let after = BTreeMap::from([
            ("pe".to_string(), "[b]".to_string()),
            ("only_after".to_string(), "[y]".to_string()),
            ("same".to_string(), "[s]".to_string()),
        ]);
        assert_eq!(
            changed_data_tables(&before, &after),
            BTreeSet::from(["only_after".to_string(), "only_before".to_string(), "pe".to_string(),])
        );
        assert!(changed_data_tables(&before, &before).is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn control_plane_is_excluded_from_data_snapshots_but_present_in_full_ones() {
        let db = fresh_mem_db("table_parity", "control_plane").await.expect("mem boots");
        apply_all(
            &db,
            &[
                "UPSERT pe:p1 CONTENT { noun: 'BOX', deleted: false };".into(),
                crate::store_ops::member_epoch::render_room_member_epoch_bump(),
                "UPSERT dbnum_watermark:7997 SET dbnum = 7997, applied_sesno = 41;".into(),
            ],
        )
        .await.expect("fixture");
        let data = snapshot_data_tables(&db).await.expect("data snapshot");
        assert!(data.contains_key("pe"));
        assert!(!data.contains_key("room_member_epoch"));
        assert_eq!(member_epoch(&db).await, 1);
        assert!(!data.contains_key("dbnum_watermark"), "控制面表不进数据面快照: {data:?}");
        let full = snapshot_tables(&db).await.expect("full snapshot");
        assert!(full.contains("== dbnum_watermark ==") && full.contains("applied_sesno"));
        assert!(full.contains("== pe =="));
        assert!(full.contains("== room_member_epoch =="));
    }
}
