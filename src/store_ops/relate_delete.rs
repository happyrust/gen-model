//! 模型关系的删除语句：实例关系的级联删、房间归属的清理。这里只渲染语句并按批执行，删哪些由调用方定。

use aios_core::RefnoEnum;

use crate::surreal_retry::execute_surreal_checked;

/// 渲染单个 refno 的级联删除，模型关系与该 refno 的直管出边共一个事务。
/// 读的正是刚被删掉的那条 `inst_relate`。若边已删而 `if` 块没跑（语句报错、连接
/// **`geo_relate` 的 `out` 端（`inst_geo`）不删。** 它是内容寻址的——id 就是单位几何的
/// （`<-inst_relate`），数不到还有谁指着那块几何。跟着删的后果是**跨生成根的数据损坏**：
/// 一个根的清理把另一个根正在用的 `inst_geo` 抹掉，两边都不会报错。最极端的是隐含直管段
/// ——`TUBI_GEO_HASH` / `BOXI_GEO_HASH` 是全局常量，全项目所有管段共用那一个单位圆柱。
/// 把这片范围引用过的 `inst_geo` 行与 `.mesh` 一起清、靠重生成写回（不做跨范围引用计数，用户定）；
/// 单位几何 `1` / `2` / `3` 在那里硬排除。这条级联删本身照旧不碰 `inst_geo`。
/// 投影保留 `[..]` + `array::flatten` 的原形、只摘掉 `out`：`DELETE` 的入参形状不变，
pub(crate) fn render_cascade_delete(inst_relate_key: &str, pe_key: &str) -> String {
    format!(
        r#"BEGIN TRANSACTION;
let $old_inst = (select value out from {inst_relate_key})[0];
delete from {inst_relate_key};
delete {pe_key}->tubi_relate;
if $old_inst != none and array::len($old_inst<-inst_relate) = 0 {{
    delete array::flatten(select value [id] from $old_inst->geo_relate);
    delete $old_inst;
}};
COMMIT TRANSACTION;"#
    )
}

/// 级联删除 inst_relate 及其关联的 geo_relate / inst_info
/// 当 replace_mesh 开启时，需要删除之前生成的数据：
/// - inst_relate: 实例关系边（目标元素自己的那条）
/// - inst_info: 实例信息节点（仅在已无其他 inst_relate 引用时）
/// **不含 `inst_geo`**：它是内容寻址的共享节点，写入路径上不做单边回收，理由见
/// * `chunk_size` - 分批处理的大小
/// 1. inst_relate（仅删除目标元素的关系）
/// 2. 若 inst_info 已无其他 inst_relate 引用，再删除其 geo_relate 边与 inst_info 自身
/// SurrealDB 的乐观事务会让后提交的那个报「read or write conflict」。整段 SQL 幂等
pub async fn delete_inst_relate_cascade(
    refnos: &[RefnoEnum],
    chunk_size: usize,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        chunk_size > 0,
        "delete chunk_size must be greater than zero"
    );

    let started = std::time::Instant::now();
    let total_chunks = refnos.len().div_ceil(chunk_size);
    for (done, chunk) in refnos.chunks(chunk_size).enumerate() {
        let mut delete_sql_vec = vec![];

        for refno in chunk {
            delete_sql_vec.push(render_cascade_delete(
                &refno.to_inst_relate_key(),
                &refno.to_pe_key(),
            ));
        }
        if !delete_sql_vec.is_empty() {
            let _probe = crate::bench_probe::span("relate.cascade.batch");
            execute_surreal_checked(&delete_sql_vec.join("\n"), "delete model relations").await?;
        }
        // 每 10 批报一次进度。
        if (done + 1) % 10 == 0 {
            crate::bench_probe::note(|| {
                format!(
                    "cascade progress {}/{} batches elapsed_ms={}",
                    done + 1,
                    total_chunks,
                    started.elapsed().as_millis()
                )
            });
        }
    }

    Ok(())
}

/// 渲染一批被删元素的房间归属清理。
/// **两个方向都要删。** 作为成员，元素有 `room_relate` 入边；如果它本身是一块 PANE，
/// 它还是某间房的面板，另有 `room_relate` 出边与 `room_panel_relate` 入边。这里不按
/// noun 分情况：`pe.noun` 此刻可能已随软删一起不可靠，而对非面板元素那两条子句本来
/// 走图遍历，**不要**写成 `WHERE in IN [..] OR out IN [..]`：那个 `OR` 会让
/// 558.8ms，图遍历 2.1ms（`room_relate` 现有 6.6 万条边，全扫成本还随边数线性涨）。
/// 图遍历要写成 DELETE 的**边目标**（`{pe_key}<->{table}`），不能塞进目标表达式
/// （`DELETE array::flatten(SELECT ... FROM [..])`）：后者的目标由执行时刻的查询结果
pub(crate) fn render_room_membership_delete(pe_keys: &[String]) -> String {
    let targets = |table: &str| {
        pe_keys
            .iter()
            .map(|key| format!("{key}<->{table}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    format!(
        "DELETE {};\nDELETE {};",
        targets("room_relate"),
        targets("room_panel_relate")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cascade_delete_keeps_the_edge_delete_and_refcount_gc_in_one_transaction() {
        let sql = render_cascade_delete("inst_relate:7997_1", "pe:7997_1");

        aios_increment::statement_check::validate_scoped_delete_transaction(&sql)
            .expect("级联删除必须能进入暂存 journal");

        assert!(sql.starts_with("BEGIN TRANSACTION;"), "{sql}");
        assert!(sql.ends_with("COMMIT TRANSACTION;"), "{sql}");
        assert!(
            sql.contains("delete pe:7997_1->tubi_relate;"),
            "BRAN cleanup must remove its straight-run edges: {sql}"
        );
        // The GC condition reads the edge this block just deleted, so a commit
        let delete_at = sql
            .find("delete from inst_relate:7997_1")
            .expect("edge delete");
        let gc_at = sql
            .find("array::len($old_inst<-inst_relate)")
            .expect("gc guard");
        assert!(delete_at < gc_at, "{sql}");
        assert!(
            sql.find("let $old_inst").expect("binding") < delete_at,
            "{sql}"
        );
    }

    #[test]
    fn cascade_delete_reclaims_inst_info_even_without_geo_relate_edges() {
        let sql = render_cascade_delete("inst_relate:7997_1", "pe:7997_1");

        let explicit_gc_at = sql
            .find("delete $old_inst;")
            .expect("inst_info must be deleted explicitly, not via geo_relate rows");
        let guard_at = sql
            .find("array::len($old_inst<-inst_relate)")
            .expect("gc guard");
        let geo_rows_at = sql
            .find("from $old_inst->geo_relate")
            .expect("geo triple cleanup");
        assert!(guard_at < explicit_gc_at, "{sql}");
        assert!(geo_rows_at < explicit_gc_at, "{sql}");
        assert!(
            !sql.contains("[out, id, in]"),
            "inst_info must not ride the geo_relate triple delete: {sql}"
        );
    }

    /// 共享的 `inst_geo` 不许跟着 `inst_info` 一起删。
    /// 守卫只数 `inst_info` 自己的引用（`<-inst_relate`），数不到谁还指着那块几何。
    /// `TUBI_GEO_HASH` / `BOXI_GEO_HASH` 是全局常量，全项目所有管段共用一个单位圆柱。
    #[test]
    fn cascade_delete_never_reclaims_shared_content_addressed_geometry() {
        let sql = render_cascade_delete("inst_relate:7997_1", "pe:7997_1");

        assert!(
            sql.contains("from $old_inst->geo_relate"),
            "边本身仍要清: {sql}"
        );
        assert!(
            !sql.contains("[out, id]"),
            "geo_relate 的 out 端是共享的 inst_geo，不得随边一起删: {sql}"
        );
        assert!(
            sql.contains("delete $old_inst;"),
            "inst_info 仍按引用计数回收，它的引用集就是 <-inst_relate: {sql}"
        );
    }

    /// `room_relate` 入边，作为面板还有出边和 `room_panel_relate`。少清一个方向，
    /// 房间归属就会留下指向已删元素的悬空边，而 `fn::room_relate_of` 照样会把它取出来。
    #[test]
    fn deleting_an_element_clears_room_membership_in_both_directions() {
        let sql =
            render_room_membership_delete(&["pe:7997_1".to_string(), "pe:7997_2".to_string()]);

        for table in ["room_relate", "room_panel_relate"] {
            for key in ["pe:7997_1", "pe:7997_2"] {
                assert!(sql.contains(&format!("{key}<->{table}")), "{table} 的两个方向都要取到: {sql}");
            }
        }
        assert!(!sql.contains(" OR out IN ["), "{sql}");
        aios_increment::statement_check::validate_statement(&sql)
            .unwrap_or_else(|error| panic!("房间归属清理必须能进 journal：{error}\n{sql}"));
    }
}
