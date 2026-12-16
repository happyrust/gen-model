//! 房间归属的库侧版本号：凡是改了 `room_relate` 边、或改了成员 `pe` 行（`deleted` / `noun`）的已提交写入，
//! 都在同一事务内把它 +1。与 `spatial_epoch:current` 分开：后者是空间树快照的指纹，成员边与 pe 行
//! 变化不改树应有内容，混用会让每次元素落库都作废树快照、触发不必要的重建。

use aios_surreal_compat::TakeSerde;
pub(crate) use crate::store_ops::member_epoch::render_room_member_epoch_bump;
use crate::store_ops::member_epoch::ROOM_MEMBER_EPOCH_ID;

#[derive(serde::Deserialize)]
struct EpochRow {
    #[serde(default)]
    value: u64,
    #[serde(default)]
    updated_at: Option<String>,
}

/// `(值, updated_at)`；记录不存在时是 `(0, "")`。
pub(crate) async fn read_room_member_epoch_stamp() -> anyhow::Result<(u64, String)> {
    read_epoch_on(&aios_core::SUL_DB).await
}

pub(crate) async fn read_epoch_on(db: &surrealdb::Surreal<surrealdb::engine::any::Any>) -> anyhow::Result<(u64, String)> {
    let mut response = match db
        // `value` 是 SurrealQL 保留字，必须加反引号。
        .query(format!(
            "SELECT `value`, <string> updated_at AS updated_at FROM {ROOM_MEMBER_EPOCH_ID};"
        ))
        .await.and_then(|response| response.check())
    {
        Ok(response) => response,
        Err(error) if aios_surreal_compat::is_missing_table_error(&error) => return Ok((0, String::new())),
        Err(error) => return Err(anyhow::anyhow!("读取房间归属版本号失败: {error}")),
    };
    Ok(response
        .take_serde::<Vec<EpochRow>>(0)?
        .into_iter()
        .next()
        .map(|row| (row.value, row.updated_at.unwrap_or_default()))
        .unwrap_or((0, String::new())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fresh_database_has_zero_epoch_until_first_bump() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("member_epoch").await.unwrap();
        assert_eq!(read_epoch_on(&db).await.unwrap(), (0, String::new()));
        db.query(render_room_member_epoch_bump()).await.unwrap().check().unwrap();
        let (value, time) = read_epoch_on(&db).await.unwrap();
        assert_eq!(value, 1);
        assert!(!time.is_empty());
    }

    fn body_of<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
        let from = source.find(start).unwrap_or_else(|| panic!("找不到 {start}"));
        let rest = &source[from..];
        &rest[..rest.find(end).unwrap_or(rest.len())]
    }

    #[test]
    fn bump_targets_its_own_singleton_record() {
        let sql = render_room_member_epoch_bump();
        assert!(sql.starts_with("UPSERT room_member_epoch:current SET"), "{sql}");
        assert!(!sql.contains("spatial_epoch"), "不得碰空间树指纹: {sql}");
    }

    #[test]
    fn every_publication_transaction_carries_the_member_bump() {
        let pieces = vec![(1usize, "A;\n".to_string()), (1usize, "B;\n".to_string())];
        for geometry in [false, true] {
            let transactions =
                crate::model::db_adapter::pack_publication_transactions("", &pieces, "C;\n", geometry);
            assert!(!transactions.is_empty());
            for tx in &transactions {
                assert!(tx.contains("room_member_epoch:current"), "geometry={geometry}: {tx}");
            }
        }
    }

    #[test]
    fn element_batch_rows_carry_the_member_bump_in_the_same_transaction() {
        let source = include_str!("../store_ops/element_batch.rs");
        let body = body_of(source, "fn render_items_with_edge_cap(", "\nconst OWNER_EDGE_INSERT_HEAD");
        assert!(!body.contains("render_room_member_epoch_bump()"), "正文不逐块带 bump，由事务级统一追加");
        let tx = body_of(source, "pub fn render_item_transactions_with_limits(", "\nfn render_unbumped_transactions(");
        let bump_at = tx
            .find("render_room_member_epoch_bump()")
            .expect("元素批的每笔事务必须带房间归属版本号 +1（pe.deleted / pe.noun 变化影响归属计数）");
        assert!(bump_at < tx.find("with_member_epoch_bump(tx, &bump)").expect("逐笔追加"), "{tx}");
    }

    #[test]
    fn non_transactional_member_writes_bump_after_they_finish_even_on_failure() {
        for (name, source, start, end, write, settle) in [
            (
                "delete_helper 删房间归属（写道并发 / execute_model_write）",
                include_str!("../runtime_exec/delete_helper.rs"),
                "async fn delete_room_membership(",
                "\nasync fn delete_room_membership_unbumped(",
                "let outcome = delete_room_membership_unbumped(refnos, chunk_size).await;",
                "outcome?;",
            ),
            (
                "fast_delete 整库清库",
                include_str!("../runtime_exec/fast_delete.rs"),
                "pub(crate) async fn wipe_dbnum_rows_on(",
                "let mut verify = db",
                "execute_transactional_phase(db, \"delete dbnum metadata\", &metadata).await\n",
                "phases?;",
            ),
        ] {
            let body = body_of(source, start, end);
            let at = |needle: &str| body.find(needle).unwrap_or_else(|| panic!("{name}: 找不到 {needle}"));
            let (write_at, bump_at, settle_at) =
                (at(write), at("render_room_member_epoch_bump()"), at(settle));
            assert!(write_at < bump_at, "{name}: bump 必须在写入全部结束之后");
            assert!(bump_at < settle_at, "{name}: 写入失败也要先 bump 再上抛");
        }
    }

    #[test]
    fn committed_room_edge_rewrites_carry_the_member_bump() {
        for (name, source, start, end) in [
            (
                "delete_helper 带空间 epoch 的删边事务",
                include_str!("../runtime_exec/delete_helper.rs"),
                "fn render_room_membership_delete_transaction(",
                "\n}\n",
            ),
            (
                "window_repair 尾事务",
                include_str!("../runtime_exec/window_repair.rs"),
                "let tail = format!(",
                "execute_surreal_checked(&tail",
            ),
            (
                "room_rebuild 清三张房间表",
                include_str!("../runtime_exec/room_rebuild.rs"),
                "pub async fn clear_room_rebuild_edges_on(",
                "let mut response",
            ),
            (
                "fast_delete 回退控制段",
                include_str!("../runtime_exec/fast_delete.rs"),
                "let control = vec![",
                "RollbackRender { deletes, control }",
            ),
        ] {
            assert!(
                body_of(source, start, end).contains("render_room_member_epoch_bump()"),
                "{name} 改了 room_relate，必须带房间归属版本号 +1"
            );
        }
    }
}
