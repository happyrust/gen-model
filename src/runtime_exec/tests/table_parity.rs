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
/// Ref0 统计的两张表（`dbnum_info_table` / `dbnum_stats_state`）随 ADR-071 D6 退役，都不再列在
pub const CONTROL_PLANE_TABLES: [&str; 5] = [
    "dbnum_watermark",
    "dbnum_write_state",
    "queue_control",
    // 成员版本按提交递增，拆批、重试和回滚会改变次数与时间。业务行仍逐表对拍。
    "room_member_epoch",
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

pub async fn member_epoch(db: &Surreal<Any>) -> u64 {
    let mut response = db.query("SELECT VALUE `value` FROM room_member_epoch:current")
        .await.unwrap().check().unwrap();
    let rows: Vec<u64> = response.take(0).unwrap();
    rows.first().copied().unwrap_or(0)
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

/// 比较本身仍使用完整快照。只在失败时反序列化差异表，报告首个不一致的键。
pub fn first_changed_key(
    changed: &BTreeSet<String>,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> String {
    let Some(table) = changed.first() else { return "无差异".into() };
    let parse = |snapshot: &BTreeMap<String, String>| {
        snapshot.get(table).and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
    };
    let (a, b) = (parse(before), parse(after));
    let rows = |value: &Option<serde_json::Value>| {
        value.as_ref().and_then(|value| value["Array"].as_array()).map_or(0, Vec::len)
    };
    for index in 0..rows(&a).max(rows(&b)) {
        let left = a.as_ref().and_then(|v| v["Array"].get(index));
        let right = b.as_ref().and_then(|v| v["Array"].get(index));
        if left != right {
            let key = |row: Option<&serde_json::Value>| {
                row.and_then(|v| v.pointer("/Object/id"))
                    .map(ToString::to_string).unwrap_or_else(|| "缺行或无键".into())
            };
            return format!("{table} 第 {} 行，期望 {}，实际 {}", index + 1, key(left), key(right));
        }
    }
    format!("{table} 表结构或存在性不同")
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
                "UPSERT dbnum_watermark:7997 SET dbnum = 7997, applied_sesno = 41;".into(),
            ],
        )
        .await.expect("fixture");
        let data = snapshot_data_tables(&db).await.expect("data snapshot");
        assert!(data.contains_key("pe"));
        apply_all(&db, &["UPDATE pe:p1 SET deleted = true;".into()]).await.unwrap();
        let changed = snapshot_data_tables(&db).await.unwrap();
        let key = first_changed_key(&changed_data_tables(&data, &changed), &data, &changed);
        assert!(key.contains("pe 第 1 行") && key.contains("p1"), "{key}");
        assert!(!data.contains_key("dbnum_watermark"), "控制面表不进数据面快照: {data:?}");
        let full = snapshot_tables(&db).await.expect("full snapshot");
        assert!(full.contains("== dbnum_watermark ==") && full.contains("applied_sesno"));
        assert!(full.contains("== pe =="));
    }

    #[tokio::test]
    async fn member_epoch_tracks_commits_separately_from_room_edges() {
        let db = fresh_mem_db("table_parity", "member_epoch").await.unwrap();
        let bump = crate::store_ops::member_epoch::render_room_member_epoch_bump();
        apply_all(&db, std::slice::from_ref(&bump)).await.unwrap();
        assert_eq!(member_epoch(&db).await, 1);
        let before = snapshot_data_tables(&db).await.unwrap();
        db.query(format!("BEGIN TRANSACTION; {bump} CANCEL TRANSACTION;")).await.unwrap();
        assert_eq!(member_epoch(&db).await, 1, "取消的事务不能改变版本");
        apply_all(&db, &[bump]).await.unwrap();
        assert_eq!(member_epoch(&db).await, 2);
        assert_eq!(snapshot_data_tables(&db).await.unwrap(), before);
        assert!(snapshot_tables(&db).await.unwrap().contains("== room_member_epoch =="));
        apply_all(&db, &["RELATE pe:panel->room_relate->pe:child SET room_num = 'R301';".into()])
            .await.unwrap();
        let with_edge = snapshot_data_tables(&db).await.unwrap();
        let changed = changed_data_tables(&before, &with_edge);
        assert!(changed.contains("room_relate"));
        assert!(first_changed_key(&changed, &before, &with_edge).contains("room_relate 第 1 行"));
    }
}
