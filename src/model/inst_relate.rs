use std::collections::HashMap;

use aios_core::SUL_DB;
use aios_core::pdms_types::*;
use aios_core::types::*;

// use crate::fast_model::EXIST_MESH_GEOS;

/// 初始化数据库的 inst_relate / tubi_relate 表的索引。
/// F1（`docs/2026-08-05_fork-surreal-compat-findings.md`）：旧语法带 `TYPE BTREE`，
/// 在 fork 2.1.4 上是解析错误，又被 `let _ =` 吞掉——索引在生产从未建成。
/// P3（层级查询优化收尾）：`zone_refno` 已退役——读侧全部切到 `anc CONTAINS`，
pub async fn init_inst_relate_indices() -> anyhow::Result<()> {
    println!("正在初始化 inst_relate/tubi_relate 索引（首次构建需全表扫描，可能较久）...");
    let started = std::time::Instant::now();
    SUL_DB.query(INST_RELATE_INDEX_SQL).await?.check()?;
    println!(
        "inst_relate/tubi_relate 索引就绪，耗时 {}",
        crate::fmt_elapsed(started.elapsed())
    );
    Ok(())
}

/// 实例边表索引的唯一事实来源：生产启动（[`init_inst_relate_indices`]）与
/// 暂存库建库（`staging::lifecycle::init_staging_schema`）用同一组语句。
/// `anc`（RefU64 打包祖先链，数组列）与 `dbnum` 服务层级查询优化
/// （`docs/plans/2026-08-07-inst-relate-anc-u64-hierarchy-query-plan.md`）：
/// 任意根的子树实例 = `WHERE anc CONTAINS $root` 一条索引查询。
/// 2.1.4 上数组列普通索引 + CONTAINS 走索引已由双跑套件钉住（P0，Go）。
/// 前两行的 `REMOVE INDEX IF EXISTS` 是 P3 的一次性迁移：摘掉已退役的
/// zone_refno 索引的**两个历史名字**——`idx_inst_relate_zone_refno`（本仓
/// F1 修复后建的）与 `inst_relate_zone_refno_index`（plant-ui rs-core
/// `define_pe_index` 历史上建的，AMS 实库两者并存实测在案）。旧库有、
/// 全新库，2.1.4 双引擎语义由双跑套件钉住。
/// 末两行是**交付删除记录**表 `datacenter_delete`（plan
/// `docs/plans/2026-09-22-datacenter-delete-records-dev-plan.md` D1）：与 `datacenter_version`
/// 同样 SCHEMALESS，只给 rs-server 消费端按所选 ZONE 过滤的那一条 `zone_refno` 索引；
/// 写者只有增量随窗语句（`increment_pipeline::render_datacenter_delete_insert_ignore`）。
pub const INST_RELATE_INDEX_SQL: &str = "\
    REMOVE INDEX IF EXISTS idx_inst_relate_zone_refno ON TABLE inst_relate;\n\
    REMOVE INDEX IF EXISTS inst_relate_zone_refno_index ON TABLE inst_relate;\n\
    DEFINE INDEX IF NOT EXISTS idx_inst_relate_anc ON TABLE inst_relate COLUMNS anc[*];\n\
    DEFINE INDEX IF NOT EXISTS idx_inst_relate_dbnum ON TABLE inst_relate COLUMNS dbnum;\n\
    DEFINE INDEX IF NOT EXISTS idx_inst_relate_in ON TABLE inst_relate COLUMNS in;\n\
    DEFINE INDEX IF NOT EXISTS idx_geo_relate_in ON TABLE geo_relate COLUMNS in;\n\
    DEFINE INDEX IF NOT EXISTS idx_tubi_relate_anc ON TABLE tubi_relate COLUMNS anc[*];\n\
    DEFINE INDEX IF NOT EXISTS idx_tubi_relate_dbnum ON TABLE tubi_relate COLUMNS dbnum;
    DEFINE INDEX IF NOT EXISTS idx_tubi_relate_in ON TABLE tubi_relate COLUMNS in;\n\
    DEFINE TABLE IF NOT EXISTS datacenter_delete SCHEMALESS;\n\
    DEFINE INDEX IF NOT EXISTS idx_datacenter_delete_zone ON TABLE datacenter_delete COLUMNS zone_refno;";

/// 「这一行有没有可用的布尔成品」的唯一判据（SurrealQL 片段）。
/// 回填段的分支条件与修复段的 `WHERE` 必须引用这同一份：两处曾经各写各的——回填只判
/// `booled_id != NONE`，而空串不是 NONE，于是 `booled_id = ''` 的行被回填成
/// 实参一律 `?? ''` 兜底：生产 8009 服务器对 NONE 实参直接报错（AND/OR 不短路，
/// 另一臂照样求值），mem/fork 2.1.4 反而容忍——三引擎的真实分叉，2026-08-20 实测钉死。
/// 房间判定的 Live 视图第二轮读烘焙件的点（`room::model::query_baked_geom_pts`，审核 F-D）
/// 也引用这一份：脏值行按「无成品」处理 = 没有点可查，而不是拿空串去读 `.mesh` 把整块面板
pub(crate) const VALID_BOOLED: &str =
    "booled_id != NONE AND booled_id != '' AND string::lowercase(booled_id ?? '') != 'none'";

/// 监听限定域（`watch_dbnums` / `--watch-dbnum`）在 `inst_relate` 上的谓词**前缀**。
/// 空表 = 未限定 = 空串，判定与本前缀引入前逐位相同（`watch_scope` 的既有契约）。
/// **列名必须裸着出现。** 隔壁 [`crate::runtime_exec::model_update_pending`] 的
/// 同义片段写的是 `(dbnum?:0) IN […]`——那张表一个索引都没有，怎么写都是全表扫，
/// 缺值兜底不花钱。这里恰恰相反：`idx_inst_relate_dbnum`（见
/// [`INST_RELATE_INDEX_SQL`]）是本前缀存在的**全部理由**，把列包进 `?:` 表达式
/// 等于把它藏起来，planner 只能回落全表，那就白改了。代价是 `dbnum` 为 NONE 的
/// planner 都认的最朴素形态，不必赌 fork 2.1.4 对 `IN` 的索引联合支持。多成员那支
fn render_watch_scope_filter(dbnums: &[u32]) -> String {
    match dbnums {
        [] => String::new(),
        [only] => format!("dbnum = {only} AND "),
        many => {
            let members = many
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            format!("dbnum IN [{members}] AND ")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(dbnum?:0) IN […]`，那张表没有索引所以随便写；照抄到这里就把
    /// `idx_inst_relate_dbnum` 藏进了一个表达式里，planner 回落全表，改了等于没改，
    #[test]
    fn the_watch_scope_filter_keeps_the_indexed_column_bare() {
        assert_eq!(render_watch_scope_filter(&[]), "", "未限定时不得加谓词");
        assert_eq!(render_watch_scope_filter(&[30999]), "dbnum = 30999 AND ");
        assert_eq!(
            render_watch_scope_filter(&[7998, 8000]),
            "dbnum IN [7998, 8000] AND "
        );
        for rendered in [
            render_watch_scope_filter(&[30999]),
            render_watch_scope_filter(&[7998, 8000]),
        ] {
            assert!(
                !rendered.contains("?:") && !rendered.contains("dbnum?"),
                "限定域谓词不得把索引列包进缺值兜底表达式，那会让 planner 回落全表: {rendered}"
            );
            assert!(
                rendered.ends_with(" AND "),
                "前缀形态：拼在 WHERE 之后、真谓词之前: {rendered}"
            );
        }
    }

}
