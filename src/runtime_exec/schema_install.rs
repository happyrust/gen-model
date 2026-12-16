//! 生产 schema 的安装口：在给定的 SurrealDB 实例上装启动序列同一套 DEFINE。探针与测试载体（`table_parity`）共用这一个函数。

use surrealdb::Surreal;
use surrealdb::engine::any::Any;

/// 在给定实例上装**生产启动序列同一套** DEFINE（`run_cli` 的 schema 段）。
/// mem 与独立 SurrealKV 的一致性测试和诊断探针共用该入口。
/// F1（`idx_inst_relate_zone_refno` 的 `TYPE BTREE` 语法非法 + 吞错）已修，且该索引已随
/// P3 退役——生产与这里共用 `INST_RELATE_INDEX_SQL`（含摘除它的迁移语句），错误显式上抛。
/// schema 不安装数据库事件（旧的统计事件 `update_dbnum_event` 已随 Ref0 统计退役）。
pub async fn init_schema_on(db: &Surreal<Any>) -> anyhow::Result<()> {
    // 统一由 aios_core 完成 SurrealQL 函数集、架构版本号与变更日志初始化及核验。
    aios_core::function::define_common_functions_on(db).await?;
    crate::store_ops::embedded_surql::define_local_tables_on(db).await?;
    aios_core::create_geom_index_on(db).await?;
    aios_core::define_room_index_on(db).await?;
    aios_core::define_owner_index_on(db).await?;
    // 不装 `aios_core::define_fullname_index_on`（pe.name 上的 BM25 HIGHLIGHTS 全文索引）：
    // 全仓没有一条 `@@` / `search::*` 查询读它（Plant UI 的名字搜索是本地 tantivy），
    // 而在已有数据的库上现场建它，2.1.4 服务端内存线性涨到 17 GB 以上直到 0xc0000409 退出
    // （AMS 66 万行 pe 实测；同一份库上 define_pe_index_on 的七条普通索引各 <1 GB、~30 s）。
    aios_core::define_pe_index_on(db).await?;
    aios_core::define_ses_index_on(db).await?;
    // gen-model 侧唯一的启动期 DEFINE（init_inst_relate_indices）——与生产同一组
    // 语句（F1 已修 + anc/dbnum 索引，见常量文档）。
    db.query(crate::model::inst_relate::INST_RELATE_INDEX_SQL).await?.check()?;
    Ok(())
}
