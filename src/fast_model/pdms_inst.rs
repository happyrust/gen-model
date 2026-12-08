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
    DEFINE INDEX IF NOT EXISTS idx_inst_relate_anc ON TABLE inst_relate COLUMNS anc;\n\
    DEFINE INDEX IF NOT EXISTS idx_inst_relate_dbnum ON TABLE inst_relate COLUMNS dbnum;\n\
    DEFINE INDEX IF NOT EXISTS idx_inst_relate_in ON TABLE inst_relate COLUMNS in;\n\
    DEFINE INDEX IF NOT EXISTS idx_geo_relate_in ON TABLE geo_relate COLUMNS in;\n\
    DEFINE INDEX IF NOT EXISTS idx_tubi_relate_anc ON TABLE tubi_relate COLUMNS anc;\n\
    DEFINE INDEX IF NOT EXISTS idx_tubi_relate_dbnum ON TABLE tubi_relate COLUMNS dbnum;
    DEFINE INDEX IF NOT EXISTS idx_tubi_relate_in ON TABLE tubi_relate COLUMNS in;\n\
    DEFINE TABLE IF NOT EXISTS datacenter_delete SCHEMALESS;\n\
    DEFINE INDEX IF NOT EXISTS idx_datacenter_delete_zone ON TABLE datacenter_delete COLUMNS zone_refno;";

/// 存量 `inst_relate` / `tubi_relate` 行的 `anc` + `dbnum` 回填（幂等，自愈式）。
/// 每轮圈 `anc = NONE` 的一批行、按 `in` 端 pe 的活 owner 链重算，直到无行可补。
/// 返回 (inst_relate 补行数, tubi_relate 补行数)。
/// P3 之后这里不再顺手补 `zone_refno`（该列已退役，读侧无消费者）——每行一次的
/// `fn::find_ancestor_type`（9 跳 owner 上溯）从回填成本里整个消失。
pub async fn backfill_inst_relate_anc() -> anyhow::Result<(usize, usize)> {
    /// `RefU64` 把 ref0 放高 32 位，而 Surreal 数值是 i64——ref0 超过 `i32::MAX`
    /// 的行（live 夹具的魔术 dbnum 残留是唯一已知来源）在 `fn::anc_u64` 里必然
    /// 乘法溢出，且一行就能炸掉整批 UPDATE 事务（2026-08-13 testbed 实测）。
    const PACKABLE_REF0_MAX: u32 = i32::MAX as u32;

    async fn drain_table(table: &str) -> anyhow::Result<usize> {
        const BATCH: usize = 2000;
        println!("正在回填 {table} 的存量 anc/dbnum（老库首次启动需全表回填）...");
        let started = std::time::Instant::now();

        let skip_sql = format!(
            "RETURN array::len(SELECT VALUE id FROM {table} WHERE anc = NONE \
             AND type::number(string::split(record::id(id), '_')[0]) > {PACKABLE_REF0_MAX});"
        );
        let mut response = SUL_DB.query(skip_sql).await?.check()?;
        let skipped: Option<usize> = response.take(0)?;
        let skipped = skipped.unwrap_or(0);
        if skipped > 0 {
            let msg = format!(
                "{table}: {skipped} 行 ref0 超出 u64 打包上限（fixture 魔术 dbnum 残留？），\
                 anc 回填跳过它们"
            );
            log::warn!("{msg}");
            eprintln!("{msg}");
        }

        let mut total = 0usize;
        loop {
            let sql = format!(
                "LET $rows = SELECT VALUE id FROM {table} WHERE anc = NONE \
                 AND type::number(string::split(record::id(id), '_')[0]) <= {PACKABLE_REF0_MAX} \
                 LIMIT {BATCH};\n\
                 UPDATE $rows SET anc = fn::anc_u64(in), dbnum = in.dbnum RETURN NONE;\n\
                 RETURN array::len($rows);"
            );
            let mut response = SUL_DB.query(sql).await?.check()?;
            let filled: Option<usize> = response.take(2)?;
            let filled = filled.unwrap_or(0);
            total += filled;
            if filled < BATCH {
                return Ok(total);
            }
            // 还有下一批才报进度：已收敛的常态启动只有开始/完成两行。
            println!(
                "  anc/dbnum 回填中（{table}）：累计 {total} 行，耗时 {}",
                crate::fmt_elapsed(started.elapsed())
            );
        }
    }
    let started = std::time::Instant::now();
    let inst = drain_table("inst_relate").await?;
    let tubi = drain_table("tubi_relate").await?;
    println!(
        "anc/dbnum 回填完成：inst_relate {inst} 行，tubi_relate {tubi} 行，耗时 {}",
        crate::fmt_elapsed(started.elapsed())
    );
    Ok((inst, tubi))
}

/// P4 写时物化的脏位：本进程生成/刷新过 inst_relate 之后置位，worker 空闲轮
/// 据此决定要不要跑一轮 [`sweep_inst_relate_flat`]（避免每个空闲轮白扫整表）。
static INSTS_FLAT_DIRTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn mark_insts_flat_dirty() {
    INSTS_FLAT_DIRTY.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// 「这一行有没有可用的布尔成品」的唯一判据（SurrealQL 片段）。
/// 回填段的分支条件与修复段的 `WHERE` 必须引用这同一份：两处曾经各写各的——回填只判
/// `booled_id != NONE`，而空串不是 NONE，于是 `booled_id = ''` 的行被回填成
/// 实参一律 `?? ''` 兜底：生产 8009 服务器对 NONE 实参直接报错（AND/OR 不短路，
/// 另一臂照样求值），mem/fork 2.1.4 反而容忍——三引擎的真实分叉，2026-08-20 实测钉死。
/// 房间判定的 Live 视图第二轮读烘焙件的点（`room_model::query_baked_geom_pts`，审核 F-D）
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

/// 限定域生效时，缓存维护这几段必须**自己出声**。
/// `watch_scope::mode_notice` 那句说的是增量摄入的收窄，而这里收窄的是整表自愈：
fn scoped_maintenance_notice(
    dbnums: &[u32],
    origin: aios_increment::scope::Origin,
) -> Option<String> {
    (!dbnums.is_empty()).then(|| {
        format!(
            "本轮 inst_relate 缓存维护按 {} {} 收窄（来自{}），走 idx_inst_relate_dbnum：\
             限定域外的行、以及 dbnum 为 NONE 的历史行这一轮都不维护，它们的 insts_flat \
             保持原样、读侧走 slim 兜底（慢，不错）。全库收敛要在不带限定域的进程里\
             跑一次启动序列。",
            aios_increment::scope::WATCH_CONFIG_KEY,
            dbnums
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(","),
            origin.describe()
        )
    })
}

/// 存量 `inst_relate` 行的平表副本清扫（P4 写时物化；幂等，自愈式）。
/// 圈 `insts_flat = NONE` 且对读者可见（`aabb.d != none`）的行，服务端一次性
/// 物化三件：`insts_flat`（读投影 insts 子查询的派生缓存）、`aabb_d`、
/// `world_trans_d`。**持久层非 journal 路径**（与 [`backfill_inst_relate_anc`]
/// `booled_id` 不同步平表，而首轮全量回填按正体原语落了 `insts_flat`——
/// 才敢说「不足一批」，而 `aabb.d` 是记录链接，每一条 `insts_flat = NONE` 的行还
/// 见的，钱全花在这上面）。448 个 dbnum 的现场库上这一步能把整个启动序列压住。
/// 所以本进程声明了 `watch_dbnums` 时，这几段一律带上 [`render_watch_scope_filter`]
/// 的前缀走 `idx_inst_relate_dbnum`：**限定域只收窄、不放宽**，域外的行保持原样、
pub async fn sweep_inst_relate_flat(
    increment: &dyn crate::fast_model::batch_queue::BatchQueue,
) -> anyhow::Result<usize> {
    const BATCH: usize = 500;
    let (scope, origin) = increment.watch_policy_snapshot().resolved();
    let scoped = render_watch_scope_filter(&scope);
    println!("正在清扫 inst_relate 平表副本（insts_flat 物化；pre-P4 存量库首轮为全表）...");
    if let Some(notice) = scoped_maintenance_notice(&scope, origin) {
        println!("  {notice}");
    }
    let started = std::time::Instant::now();
    let mut total = 0usize;
    loop {
        let sql = format!(
            "LET $rows = SELECT VALUE id FROM inst_relate WHERE {scoped}insts_flat = NONE AND aabb.d != none LIMIT {BATCH};\n\
             UPDATE $rows SET insts_flat = IF {VALID_BOOLED} THEN \
             [{{ geo_hash: booled_id }}] ELSE (SELECT (transform ?? trans.d) AS transform, record::id(out) AS geo_hash \
             FROM out->geo_relate WHERE visible && out.meshed && (transform ?? trans.d) != none && geo_type='Pos') END, \
             aabb_d = aabb.d, world_trans_d = world_trans.d RETURN NONE;\n\
             RETURN array::len($rows);"
        );
        let mut response = SUL_DB.query(sql).await?.check()?;
        let filled: Option<usize> = response.take(2)?;
        let filled = filled.unwrap_or(0);
        total += filled;
        if filled < BATCH {
            break;
        }
        // 还有下一批才报进度：已收敛的常态启动只有开始/完成两行。
        println!(
            "  inst_relate 平表清扫中：累计 {total} 行，耗时 {}",
            crate::fmt_elapsed(started.elapsed())
        );
    }
    // 修复段（Spec 019 → Spec 025 FR-9 改制）：一次性 migration，判据是库上的
    let repaired = run_booled_flat_repair_migration_on(&SUL_DB, &scope).await?;
    // 脏值可见性（FR-006）：不修、不藏，有就喊一声留给人裁决。
    // 只探有无、不数个数。这段谓词在 `inst_relate` 上不可索引（该表只有 anc / dbnum
    let mut response = SUL_DB
        .query(format!(
            "RETURN array::len((SELECT VALUE id FROM inst_relate \
             WHERE {scoped}(booled_id = '' OR string::lowercase(booled_id ?? '') = 'none') LIMIT 1)) > 0;"
        ))
        .await?
        .check()?;
    let junk: Option<bool> = response.take(0)?;
    if junk.unwrap_or(false) {
        println!(
            "  警告：存在 booled_id 为空串/字面 'none' 的脏值行，按无成品处理，平表未改写\
             （只探有无：该谓词不可索引，精确计数走人工诊断入口）"
        );
    }
    println!(
        "inst_relate 平表副本清扫完成：补 {total} 行、修复布尔存量 {repaired} 行，耗时 {}",
        crate::fmt_elapsed(started.elapsed())
    );
    Ok(total + repaired)
}

/// 空闲轮入口：脏位置位过才真的扫；失败把脏位放回去，下一轮重试。
pub async fn sweep_inst_relate_flat_if_dirty(
    increment: &dyn crate::fast_model::batch_queue::BatchQueue,
) -> anyhow::Result<usize> {
    if !INSTS_FLAT_DIRTY.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return Ok(0);
    }
    match sweep_inst_relate_flat(increment).await {
        Ok(total) => Ok(total),
        Err(error) => {
            mark_insts_flat_dirty();
            Err(error)
        }
    }
}

/// RM13 存量修复的迁移标记（Spec 025 FR-9 / T06）：修复在此库上**完整跑完且复核
/// 标记（`queue_control:watermark_seed`）同表不同行。
const BOOLED_FLAT_REPAIR_MARKER: &str = "queue_control:booled_flat_repair_migration";

/// 「这一行的 `insts_flat` 与布尔成品不符」的唯一判据（SurrealQL 片段，恒与
/// [`VALID_BOOLED`] 联用）：平表缺失，或首元素 `geo_hash` 不等于 `booled_id`。
/// 同一条纪律）。`array::first` 实参 `?? []` 兜底：生产 8009 对 NONE 实参直接报错。
const BOOLED_FLAT_MISMATCH: &str =
    "insts_flat = NONE OR array::first(insts_flat ?? []).geo_hash != booled_id";

/// 修复段（Spec 019 FR-001/FR-003，Spec 025 FR-9 改制为一次性 migration）：
/// 收「`booled_id` 有值而 `insts_flat` 与成品不符」的历史错行，改写为单位变换
/// `scope` 是监听限定域（[`render_watch_scope_filter`]，空表 = 全库）。收窄时修复
pub(crate) async fn run_booled_flat_repair_migration_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    scope: &[u32],
) -> anyhow::Result<usize> {
    const BATCH: usize = 500;
    let scoped = render_watch_scope_filter(scope);
    // 1) 标记点查（record id 寻址，非全表谓词；布尔在引擎侧算好，客户端不碰
    let mut response = db
        .query(format!(
            "RETURN array::len((SELECT VALUE id FROM {BOOLED_FLAT_REPAIR_MARKER})) > 0;"
        ))
        .await?
        .check()?;
    let marker_present: Option<bool> = response.take(0)?;
    if marker_present.unwrap_or(false) {
        return Ok(0);
    }

    // 2) 修复到收敛。
    println!("RM13 布尔平表存量修复 migration：库上无完成标记，开始收敛...");
    let started = std::time::Instant::now();
    let mut repaired = 0usize;
    loop {
        let sql = format!(
            "LET $rows = SELECT VALUE id FROM inst_relate \
             WHERE {scoped}{VALID_BOOLED} \
             AND ({BOOLED_FLAT_MISMATCH}) LIMIT {BATCH};\n\
             UPDATE $rows SET insts_flat = [{{ geo_hash: booled_id }}] RETURN NONE;\n\
             RETURN array::len($rows);"
        );
        let mut response = db.query(sql).await?.check()?;
        let fixed: Option<usize> = response.take(2)?;
        let fixed = fixed.unwrap_or(0);
        repaired += fixed;
        if fixed < BATCH {
            break;
        }
        println!(
            "  inst_relate 布尔平表修复中：累计 {repaired} 行，耗时 {}",
            crate::fmt_elapsed(started.elapsed())
        );
    }

    // 3) 复核无残留（同一份谓词，只探有无）。
    let mut response = db
        .query(format!(
            "RETURN array::len((SELECT VALUE id FROM inst_relate \
             WHERE {scoped}{VALID_BOOLED} \
             AND ({BOOLED_FLAT_MISMATCH}) \
             LIMIT 1)) > 0;"
        ))
        .await?
        .check()?;
    let residue: Option<bool> = response.take(0)?;
    if residue.unwrap_or(true) {
        println!(
            "  警告：RM13 修复收敛后复核仍有残留（修复 {repaired} 行），\
             **不落标记**，下一次清扫从头重跑"
        );
        return Ok(repaired);
    }

    // 3.5) 收窄跑过的这一轮担保不了「这一库全表收敛过」，所以不落标记。
    if !scope.is_empty() {
        println!(
            "  RM13 修复本轮按监听限定域收窄，只覆盖了域内的库（修复 {repaired} 行）：\
             **不落标记**——标记的含义是全表收敛过，域内干净担保不了它。下一次启动\
             照常重跑（域内已收敛时是一次点查加一轮空转）；要落标记就在不带限定域的\
             进程里跑一次启动序列。"
        );
        return Ok(repaired);
    }

    // 4) 落标记（复核干净才写；spec 名过 escape 是纪律，不是这里真有特殊字符）。
    let spec_name = crate::store_ops::dbnum_state::escape_surql_str(
        "specs/019-booled-flat-backfill-closure + specs/025 FR-9",
    );
    db.query(format!(
        "UPSERT {BOOLED_FLAT_REPAIR_MARKER} SET spec = '{spec_name}', \
         repaired = {repaired}, completed_at = time::now();"
    ))
    .await?
    .check()?;
    println!(
        "RM13 布尔平表存量修复 migration 完成：修复 {repaired} 行并落下完成标记，耗时 {}",
        crate::fmt_elapsed(started.elapsed())
    );
    Ok(repaired)
}

/// 启动序列专用的「老格式再现」探针（Spec 025 FR-9 的盲区补口）。
/// 操作员删掉 [`BOOLED_FLAT_REPAIR_MARKER`] 标记行即可强制下一次清扫重跑收敛。
/// 只挂启动序列（FR-1：`inst_relate` 全表谓词只允许启动序列与人工诊断入口，
/// 返回：`None` = 标记未落（未探）；`Some(true)` = 探到老格式再现，已告警；
pub async fn probe_booled_flat_regression_after_migration(
    increment: &dyn crate::fast_model::batch_queue::BatchQueue,
) -> anyhow::Result<Option<bool>> {
    probe_booled_flat_regression_after_migration_on(
        &SUL_DB,
        &increment.watch_policy_snapshot().dbnums(),
    )
    .await
}

pub(crate) async fn probe_booled_flat_regression_after_migration_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    scope: &[u32],
) -> anyhow::Result<Option<bool>> {
    let scoped = render_watch_scope_filter(scope);
    let mut response = db
        .query(format!(
            "RETURN array::len((SELECT VALUE id FROM {BOOLED_FLAT_REPAIR_MARKER})) > 0;"
        ))
        .await?
        .check()?;
    let marker_present: Option<bool> = response.take(0)?;
    if !marker_present.unwrap_or(false) {
        return Ok(None);
    }
    let mut response = db
        .query(format!(
            "RETURN array::len((SELECT VALUE id FROM inst_relate \
             WHERE {scoped}{VALID_BOOLED} \
             AND ({BOOLED_FLAT_MISMATCH}) \
             LIMIT 1)) > 0;"
        ))
        .await?
        .check()?;
    let mismatch: Option<bool> = response.take(0)?;
    // 读不出按有事算：探针的产出只有一行告警，宁多喊不漏喊。
    let mismatch = mismatch.unwrap_or(true);
    if mismatch {
        let msg = format!(
            "迁移标记已落的库上再次出现布尔平表老格式行（booled_id 有值而 insts_flat \
             与之不符）——多半是旧 writer 混跑（滚动部署窗口）。migration 按标记跳过、\
             清扫两段也够不着这批行，读侧会把错误正体端给查看者；删除 \
             {BOOLED_FLAT_REPAIR_MARKER} 标记行可强制下一次清扫重跑修复"
        );
        log::warn!("{msg}");
        eprintln!("{msg}");
    }
    Ok(Some(mismatch))
}

/// 一个生成行（inst_relate / tubi_relate）的渲染期元数据（W4，决议 D6）。
/// 这些值从前以 `fn::find_ancestor_type` / `fn::anc_u64` / `{pe}.dbnum` /
/// `fn::ses_date` 的形态**内联在 journal 字面量里**：窗口内对暂存求值一遍、
/// 写回重放时对持久层**再求值一遍**——重放硬依赖持久层灌了这些函数（与
/// `dt`（`fn::ses_date(pe)` 那一列）2026-09-14 随行一起退役：读侧全链路无人消费
/// （内存投影那条路本来就给 `date: None`），而为了写它，每批行都要多问一趟
/// `ses:[dbnum, sesno].date`（暂存一趟、回落持久层再一趟）。要日期就现查 `fn::ses_date`。
#[derive(Debug, Clone, Default)]
pub(crate) struct ResolvedInstMeta {
    /// 自身 → 顶的祖先链 RefU64 打包值（含自身）——与 `fn::anc_u64(pe)` 同义，
    /// 但走 Rust 链不吃函数展开层数的静默截断。
    /// （最近 ZONE 从前是独立的 `zone_refno` 字段，P3 已随该列退役——语义上
    pub anc: Vec<u64>,
    /// `pe.dbnum`。
    pub dbnum: Option<i64>,
}

impl ResolvedInstMeta {
    pub(crate) fn anc_literal(&self) -> String {
        format!(
            "[{}]",
            self.anc
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",")
        )
    }

    pub(crate) fn dbnum_literal(&self) -> String {
        self.dbnum
            .map(|dbnum| dbnum.to_string())
            .unwrap_or_else(|| "NONE".into())
    }
}

/// 生产入口：经读路由解析（暂存窗口内查暂存——W1 已保证生成根的子树与祖先都在；
pub(crate) async fn resolve_inst_meta(
    refnos: &[RefnoEnum],
) -> anyhow::Result<HashMap<RefU64, ResolvedInstMeta>> {
    resolve_inst_meta_on(&aios_core::SUL_DB, refnos).await
}

pub(crate) async fn resolve_inst_meta_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    refnos: &[RefnoEnum],
) -> anyhow::Result<HashMap<RefU64, ResolvedInstMeta>> {
    use crate::model_domain::cata_closure::is_valid_ref0;
    const CHUNK: usize = 200;
    /// 防御性走链上限（owner 环 / 数据损坏的最后一道闸）。
    const WALK_CAP: usize = 64;

    #[derive(serde::Deserialize)]
    struct PeMetaRow {
        id: RefnoEnum,
        #[serde(default)]
        owner: Option<RefnoEnum>,
        #[serde(default)]
        dbnum: Option<i64>,
    }
    /// (owner, dbnum)。
    type PeMeta = (Option<RefU64>, Option<i64>);

    let mut seeds: Vec<RefU64> = refnos
        .iter()
        .map(RefnoEnum::refno)
        .filter(|refno| is_valid_ref0(refno.get_0()))
        .collect();
    seeds.sort_unstable();
    seeds.dedup();
    if seeds.is_empty() {
        return Ok(HashMap::new());
    }

    // 1) 层级预取：seed 层 → owner 层 → …（`None` = 行不存在，问过了）。
    let mut cache: HashMap<RefU64, Option<PeMeta>> = HashMap::new();
    let mut frontier = seeds.clone();
    let mut level = 0usize;
    while !frontier.is_empty() {
        level += 1;
        anyhow::ensure!(
            level <= WALK_CAP,
            "生成行元数据解析：owner 链层级超过 {WALK_CAP}（疑似成环），拒绝继续"
        );
        let mut next = Vec::new();
        for chunk in frontier.chunks(CHUNK) {
            let keys = chunk
                .iter()
                .map(|refno| refno.to_pe_key())
                .collect::<Vec<_>>()
                .join(",");
            let mut response = db
                .query(format!(
                    "SELECT id, owner, dbnum FROM [{keys}] WHERE record::exists(id);"
                ))
                .await?
                .check()?;
            let rows: Vec<PeMetaRow> = response.take(0)?;
            let mut found = std::collections::HashSet::new();
            for row in rows {
                let refno = row.id.refno();
                found.insert(refno);
                let owner = row
                    .owner
                    .map(|owner| owner.refno())
                    .filter(|owner| is_valid_ref0(owner.get_0()));
                if let Some(owner) = owner
                    && !cache.contains_key(&owner)
                {
                    next.push(owner);
                }
                cache.insert(refno, Some((owner, row.dbnum)));
            }
            for refno in chunk {
                if !found.contains(refno) {
                    cache.entry(*refno).or_insert(None);
                }
            }
        }
        next.sort_unstable();
        next.dedup();
        next.retain(|refno| !cache.contains_key(refno));
        frontier = next;
    }

    // 2) 逐 seed 出链：anc / dbnum。
    let mut out: HashMap<RefU64, ResolvedInstMeta> = HashMap::new();
    for &seed in &seeds {
        let Some(Some(seed_meta)) = cache.get(&seed).cloned() else {
            // 行不在：与旧字面量对缺行的求值语义一致（fn:: 全 NONE / 空数组）。
            println!(
                "生成行元数据解析：{} 的 pe 行不在当前世界，anc/dbnum 按空态渲染",
                seed.to_pe_key()
            );
            out.insert(seed, ResolvedInstMeta::default());
            continue;
        };
        let mut chain = Vec::new();
        let mut cursor = seed;
        loop {
            let Some(Some(meta)) = cache.get(&cursor).cloned() else {
                // 全量入库刻意不保存 WORL 行（database.rs 的 ignore_world_refno），
                // 但元素的 owner 仍指向 ref1=0 的 WORL；旧 fn::ancestor 会把这个
                // record 链接保留在 anc 后自然到顶。这里保持同一语义。
                if cursor.get_1() == 0 {
                    chain.push(cursor.0);
                    break;
                }
                // owner 字段指向的行不存在：这不是「到顶」，是断链。W1 之后暂存
                anyhow::bail!(
                    "生成行元数据解析：{} 的祖先链在 {} 处断裂（owner 指向的行不存在）。\
                     暂存窗口内这意味着祖先预载被破坏，直写模式意味着持久层所有权数据损坏",
                    seed.to_pe_key(),
                    cursor.to_pe_key()
                );
            };
            anyhow::ensure!(
                cursor.0 <= i64::MAX as u64,
                "refno 打包值 {} 超出 SurrealDB int（i64）上限，拒绝静默截断",
                cursor.0
            );
            anyhow::ensure!(
                chain.len() <= WALK_CAP,
                "生成行元数据解析：{} 的祖先链超过 {WALK_CAP} 跳（疑似成环）",
                seed.to_pe_key()
            );
            chain.push(cursor.0);
            match meta.0 {
                Some(owner) => cursor = owner,
                None => break,
            }
        }
        out.insert(
            seed,
            ResolvedInstMeta {
                anc: chain,
                dbnum: seed_meta.1,
            },
        );
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_cache_prefers_booled_mesh_over_positive_primitives() {
        let source = include_str!("pdms_inst.rs");
        let body = source
            .split_once("pub async fn sweep_inst_relate_flat(")
            .expect("flat sweep exists")
            .1
            .split_once("pub async fn sweep_inst_relate_flat_if_dirty(")
            .expect("flat sweep boundary").0;
        assert!(body.contains("IF {VALID_BOOLED} THEN"), "{body}");
        assert!(body.contains("geo_hash: booled_id"), "{body}");
    }

    /// 两处曾经各写各的：回填只判 `booled_id != NONE`，而空串不是 NONE——于是
    /// `booled_id = ''` 的行被回填成 `insts_flat = [{ geo_hash: '' }]`，与同一函数
    #[test]
    fn both_sweep_segments_share_one_valid_booled_predicate() {
        assert!(VALID_BOOLED.contains("booled_id != NONE"), "{VALID_BOOLED}");
        assert!(VALID_BOOLED.contains("booled_id != ''"), "{VALID_BOOLED}");
        assert!(
            VALID_BOOLED.contains("string::lowercase(booled_id ?? '') != 'none'"),
            "{VALID_BOOLED}"
        );
        assert!(
            BOOLED_FLAT_MISMATCH.contains("insts_flat = NONE"),
            "{BOOLED_FLAT_MISMATCH}"
        );
        assert!(
            BOOLED_FLAT_MISMATCH.contains("array::first(insts_flat ?? []).geo_hash != booled_id"),
            "mismatch 判据必须圈「与成品不符」，且 array::first 实参必须 `?? []` 兜底\
             （生产服对 NONE 实参报错）：{BOOLED_FLAT_MISMATCH}"
        );

        let source = include_str!("pdms_inst.rs");
        let sweep_body = source
            .split_once("pub async fn sweep_inst_relate_flat(")
            .expect("flat sweep exists")
            .1
            .split_once("pub async fn sweep_inst_relate_flat_if_dirty(")
            .expect("flat sweep boundary").0;
        assert_eq!(
            sweep_body.matches("{VALID_BOOLED}").count(),
            1,
            "回填分支引用一次共享判据（修复段已迁去 migration，FR-9）: {sweep_body}"
        );
        let migration_body = source
            .split_once("pub(crate) async fn run_booled_flat_repair_migration_on(")
            .expect("repair migration exists")
            .1
            .split_once("pub async fn probe_booled_flat_regression_after_migration(")
            .expect("repair migration boundary").0;
        assert_eq!(
            migration_body.matches("{VALID_BOOLED}").count(),
            2,
            "修复循环与复核各引用一次共享判据，不得各写各的: {migration_body}"
        );
        assert_eq!(
            migration_body.matches("{BOOLED_FLAT_MISMATCH}").count(),
            2,
            "修复循环与复核各引用一次共享 mismatch 判据，不得各写各的: {migration_body}"
        );
        let probe_body = source
            .split_once("pub async fn probe_booled_flat_regression_after_migration(")
            .expect("startup probe exists")
            .1
            .split_once("pub(crate) struct ResolvedInstMeta")
            .expect("startup probe boundary").0;
        assert_eq!(
            probe_body.matches("{VALID_BOOLED}").count(),
            1,
            "启动探针引用一次共享判据: {probe_body}"
        );
        assert_eq!(
            probe_body.matches("{BOOLED_FLAT_MISMATCH}").count(),
            1,
            "启动探针引用一次共享 mismatch 判据: {probe_body}"
        );
        for body in [sweep_body, migration_body, probe_body] {
            assert!(
                !body.contains("IF booled_id != NONE THEN"),
                "不得退回「只判 NONE」的旧写法: {body}"
            );
        }
    }

    /// 这段谓词在 `inst_relate` 上不可索引，而它唯一的产出是一行警告。原写法把全表
    #[test]
    fn the_junk_probe_is_bounded() {
        let source = include_str!("pdms_inst.rs");
        let body = source
            .split_once("pub async fn sweep_inst_relate_flat(")
            .expect("flat sweep exists")
            .1
            .split_once("pub async fn sweep_inst_relate_flat_if_dirty(")
            .expect("flat sweep boundary").0;
        assert!(
            body.contains("= 'none') LIMIT 1))"),
            "脏值探测必须带 LIMIT: {body}"
        );
        // 这一段是本文件里唯一一个 `OR` 谓词。限定域前缀拼在 `WHERE` 之后，若不把
        assert!(
            body.contains("WHERE {scoped}(booled_id = ''"),
            "脏值探测的 OR 必须整体括起来，否则限定域前缀只收窄左边那一支: {body}"
        );
    }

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

    /// `inst_relate` 上每一条全表谓词都必须挂上限定域前缀。
    #[test]
    fn every_full_table_predicate_carries_the_watch_scope_filter() {
        let source = include_str!("pdms_inst.rs");
        let sweep_body = source
            .split_once("pub async fn sweep_inst_relate_flat(")
            .expect("flat sweep exists")
            .1
            .split_once("pub async fn sweep_inst_relate_flat_if_dirty(")
            .expect("flat sweep boundary").0;
        assert!(
            sweep_body.contains("WHERE {scoped}insts_flat = NONE"),
            "回填圈行必须带限定域前缀: {sweep_body}"
        );
        assert_eq!(
            sweep_body.matches("FROM inst_relate").count(),
            sweep_body.matches("{scoped}").count(),
            "清扫里每一条 inst_relate 谓词都要带前缀，一条都不能漏: {sweep_body}"
        );
        let migration_body = source
            .split_once("pub(crate) async fn run_booled_flat_repair_migration_on(")
            .expect("repair migration exists")
            .1
            .split_once("pub async fn probe_booled_flat_regression_after_migration(")
            .expect("repair migration boundary").0;
        assert_eq!(
            migration_body.matches("FROM inst_relate").count(),
            migration_body.matches("{scoped}").count(),
            "修复循环与复核都要带前缀: {migration_body}"
        );
        let probe_body = source
            .split_once("pub(crate) async fn probe_booled_flat_regression_after_migration_on(")
            .expect("startup probe exists")
            .1
            .split_once("pub(crate) struct ResolvedInstMeta")
            .expect("startup probe boundary").0;
        assert_eq!(
            probe_body.matches("FROM inst_relate").count(),
            probe_body.matches("{scoped}").count(),
            "启动探针也要带前缀: {probe_body}"
        );
    }

    /// 后写 booled_id」的行 `insts_flat` 是错值而非缺值，只圈 NONE 的清扫永远
    #[test]
    fn flat_sweep_repairs_stale_booled_rows() {
        let source = include_str!("pdms_inst.rs");
        let sweep_body = source
            .split_once("pub async fn sweep_inst_relate_flat(")
            .expect("flat sweep exists")
            .1
            .split_once("pub async fn sweep_inst_relate_flat_if_dirty(")
            .expect("flat sweep boundary").0;
        assert!(
            sweep_body.contains("run_booled_flat_repair_migration_on(&SUL_DB, &scope)"),
            "清扫必须仍然驱动修复 migration（改制不等于删除），且把本轮的监听限定域\
             原样传下去——两段各自解析一次限定域，就有了两个可能不一致的答案：{sweep_body}"
        );
        let body = source
            .split_once("pub(crate) async fn run_booled_flat_repair_migration_on(")
            .expect("repair migration exists")
            .1
            .split_once("pub async fn probe_booled_flat_regression_after_migration(")
            .expect("repair migration boundary").0;
        assert!(
            body.contains("AND ({BOOLED_FLAT_MISMATCH})"),
            "修复段必须圈「booled_id 有值而 insts_flat 与之不符」的行\
             （共享判据 BOOLED_FLAT_MISMATCH，内容由
             both_sweep_segments_share_one_valid_booled_predicate 钉住）：{body}"
        );
        assert!(
            body.contains("SET insts_flat = [{{ geo_hash: booled_id }}]"),
            "修复段必须把脏行改写为单位变换成品单实例：{body}"
        );
        // `both_sweep_segments_share_one_valid_booled_predicate` 单独钉住；这里只确认
        assert!(
            body.contains("WHERE {scoped}{VALID_BOOLED}"),
            "修复段必须引用共享判据，不得自己重写空串/'none' 的排除：{body}"
        );
    }

    #[test]
    fn booled_flat_repair_migration_marks_only_after_a_clean_recheck() {
        let source = include_str!("pdms_inst.rs");
        let body = source
            .split_once("pub(crate) async fn run_booled_flat_repair_migration_on(")
            .expect("repair migration exists")
            .1
            .split_once("pub async fn probe_booled_flat_regression_after_migration()")
            .expect("repair migration boundary").0;
        let marker_probe = body
            .find("SELECT VALUE id FROM {BOOLED_FLAT_REPAIR_MARKER}")
            .expect("第一步必须是标记点查");
        let repair = body
            .find("UPDATE $rows SET insts_flat = [{{ geo_hash: booled_id }}]")
            .expect("第二步必须是修复循环");
        let recheck = body
            .find("LIMIT 1)) > 0")
            .expect("第三步必须是复核无残留（只探有无）");
        let mark = body
            .find("UPSERT {BOOLED_FLAT_REPAIR_MARKER}")
            .expect("第四步必须是落标记");
        assert!(
            marker_probe < repair && repair < recheck && recheck < mark,
            "FR-9 流程顺序被打乱：probe={marker_probe} repair={repair} \
             recheck={recheck} mark={mark}"
        );
        assert!(
            body.contains("return Ok(repaired);"),
            "复核有残留时必须提前返回、不落标记：{body}"
        );
    }

    /// Spec 025 FR-9 的行为钉（mem，进 CI）：
    #[tokio::test(flavor = "multi_thread")]
    async fn booled_flat_repair_migration_marks_once_and_reruns_when_the_marker_vanishes() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("pdms_inst")
            .use_db("booled_repair_migration")
            .await
            .expect("use db");
        db.query(
            "CREATE pe:24379_300 SET noun='SITE', dbnum=7997; CREATE inst_info:zzmig; \
             INSERT RELATION INTO inst_relate [\
                { id: inst_relate:⟨24379_300⟩, in: pe:24379_300, out: inst_info:zzmig, dbnum: 7997, \
                  booled_id: 'b9', insts_flat: [{ geo_hash: 'pos1' }] }, \
                { id: inst_relate:⟨24379_301⟩, in: pe:24379_300, out: inst_info:zzmig, dbnum: 7997, \
                  booled_id: '', insts_flat: [{ geo_hash: 'pos2' }] }, \
                { id: inst_relate:⟨24379_302⟩, in: pe:24379_300, out: inst_info:zzmig, dbnum: 7997, \
                  booled_id: 'b6', insts_flat: [{ geo_hash: 'b6' }] }];",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seed dirty rows");
        let repaired = run_booled_flat_repair_migration_on(&db, &[])
            .await
            .expect("first migration run");
        assert_eq!(repaired, 1, "首轮应恰好修复 booled_id='b9' 那一行");
        let mut response = db
            .query(
                "RETURN [inst_relate:⟨24379_300⟩.insts_flat.geo_hash = ['b9'], \
                         inst_relate:⟨24379_301⟩.insts_flat.geo_hash = ['pos2'], \
                         array::len((SELECT completed_at FROM queue_control:booled_flat_repair_migration)) = 1];",
            )
            .await
            .expect("verify transport")
            .check()
            .expect("verify query");
        let flags: Vec<bool> = response.take(0).expect("take flags");
        assert_eq!(flags, vec![true, true, true], "修复后成品单实例、脏值行原样、标记在库");

        db.query(
            "INSERT RELATION INTO inst_relate [\
                { id: inst_relate:⟨24379_303⟩, in: pe:24379_300, out: inst_info:zzmig, dbnum: 7997, \
                  booled_id: 'b5', insts_flat: [] }];",
        )
        .await
        .expect("late row transport")
        .check()
        .expect("seed late dirty row");
        let repaired = run_booled_flat_repair_migration_on(&db, &[])
            .await
            .expect("second migration run");
        assert_eq!(repaired, 0, "标记在库时必须整段跳过");
        let mut response = db
            .query("RETURN inst_relate:⟨24379_303⟩.insts_flat = [];")
            .await
            .expect("skip verify transport")
            .check()
            .expect("skip verify query");
        let untouched: Option<bool> = response.take(0).expect("take untouched");
        assert_eq!(untouched, Some(true), "标记在库时新脏行不得被触碰");

        db.query("DELETE queue_control:booled_flat_repair_migration;")
            .await
            .expect("drop marker transport")
            .check()
            .expect("drop marker");
        let repaired = run_booled_flat_repair_migration_on(&db, &[])
            .await
            .expect("third migration run");
        assert_eq!(repaired, 1, "标记消失后必须从头重跑并修复迟到的脏行");
        let mut response = db
            .query("RETURN inst_relate:⟨24379_303⟩.insts_flat.geo_hash = ['b5'];")
            .await
            .expect("rerun verify transport")
            .check()
            .expect("rerun verify query");
        let fixed: Option<bool> = response.take(0).expect("take fixed");
        assert_eq!(fixed, Some(true), "重跑必须修复迟到的脏行");
    }

    /// 收窄跑过的 migration **不许落标记**（mem，进 CI）。
    #[tokio::test(flavor = "multi_thread")]
    async fn a_narrowed_repair_run_fixes_only_its_scope_and_refuses_the_marker() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("pdms_inst")
            .use_db("booled_repair_scoped")
            .await
            .expect("use db");
        db.query(
            "CREATE pe:24379_400 SET noun='SITE'; CREATE inst_info:zzscope; \
             INSERT RELATION INTO inst_relate [\
                { id: inst_relate:⟨24379_400⟩, in: pe:24379_400, out: inst_info:zzscope, dbnum: 7997, \
                  booled_id: 'in7997', insts_flat: [{ geo_hash: 'stale' }] }, \
                { id: inst_relate:⟨24379_401⟩, in: pe:24379_400, out: inst_info:zzscope, dbnum: 8000, \
                  booled_id: 'in8000', insts_flat: [{ geo_hash: 'stale' }] }];",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seed two dbnums");

        let repaired = run_booled_flat_repair_migration_on(&db, &[7997])
            .await
            .expect("scoped migration run");
        assert_eq!(repaired, 1, "收窄时只该修域内那一行");
        let mut response = db
            .query(
                "RETURN inst_relate:⟨24379_400⟩.insts_flat.geo_hash = ['in7997']; \
                 RETURN inst_relate:⟨24379_401⟩.insts_flat.geo_hash = ['stale']; \
                 RETURN array::len((SELECT VALUE id FROM queue_control:booled_flat_repair_migration));",
            )
            .await
            .expect("verify transport")
            .check()
            .expect("verify query");
        let in_scope_fixed: Option<bool> = response.take(0).expect("take in-scope");
        let out_of_scope_untouched: Option<bool> = response.take(1).expect("take out-of-scope");
        let marker_rows: Option<i64> = response.take(2).expect("take marker");
        assert_eq!(in_scope_fixed, Some(true), "域内的脏行必须被修好");
        assert_eq!(out_of_scope_untouched, Some(true), "域外的脏行不得被这一轮触碰");
        assert_eq!(marker_rows, Some(0), "收窄跑过的一轮不得落完成标记——落了，域外那批行就永远没人再看");
        let repaired = run_booled_flat_repair_migration_on(&db, &[])
            .await
            .expect("full migration run");
        assert_eq!(repaired, 1, "全库一轮补上域外那行");
        let mut response = db
            .query(
                "RETURN [inst_relate:⟨24379_401⟩.insts_flat.geo_hash = ['in8000'], \
                         array::len((SELECT VALUE id FROM queue_control:booled_flat_repair_migration)) = 1];",
            )
            .await
            .expect("full verify transport")
            .check()
            .expect("full verify query");
        let flags: Vec<bool> = response.take(0).expect("take flags");
        assert_eq!(flags, vec![true, true], "全库收敛之后域外行修好、标记才落下");
    }

    /// 1. 启动序列（lib.rs）必须在清扫**之后**调用探针——migration 先有机会落标记/
    /// 2. 空闲轮（batch_worker.rs）不得出现探针——谓词无索引，FR-1 全表扫只许
    #[test]
    fn the_stale_writer_probe_is_startup_only_and_checks_the_marker_first() {
        let startup = include_str!("../bootstrap.rs");
        let sweep_at = startup
            .find("sweep_inst_relate_flat(")
            .expect("启动序列必须调用清扫");
        let probe_at = startup
            .find("probe_booled_flat_regression_after_migration(")
            .expect("启动序列必须调用老格式再现探针（FR-9 盲区补口）");
        assert!(sweep_at < probe_at, "探针必须在清扫之后：sweep={sweep_at} probe={probe_at}");
        let idle = concat!(
            include_str!("../runtime_exec/task_context.rs"),
            "\n",
            include_str!("../../crates/aios-increment/src/failure.rs"),
            "\n",
            include_str!("../runtime_exec/batch_worker/runner.rs"),
            "\n",
            include_str!("../runtime_exec/batch_worker.rs"),
        );
        assert!(
            !idle.contains("probe_booled_flat_regression_after_migration"),
            "探针的谓词无索引，不得进空闲轮（FR-1）"
        );

        let source = include_str!("pdms_inst.rs");
        let probe_body = source
            .split_once("pub(crate) async fn probe_booled_flat_regression_after_migration_on(")
            .expect("startup probe exists")
            .1
            .split_once("pub(crate) struct ResolvedInstMeta")
            .expect("startup probe boundary").0;
        let marker_probe = probe_body
            .find("SELECT VALUE id FROM {BOOLED_FLAT_REPAIR_MARKER}")
            .expect("探针第一步必须是标记点查");
        let early_exit = probe_body
            .find("return Ok(None);")
            .expect("标记未落必须提前返回，不付全表谓词");
        let mismatch_probe = probe_body
            .find("{BOOLED_FLAT_MISMATCH}")
            .expect("探针必须引用共享 mismatch 判据");
        assert!(
            marker_probe < early_exit && early_exit < mismatch_probe,
            "探针顺序被打乱：marker={marker_probe} early_exit={early_exit} \
             mismatch={mismatch_probe}"
        );
    }

    /// 启动探针的行为钉（mem，进 CI）：
    #[tokio::test(flavor = "multi_thread")]
    async fn the_startup_probe_stays_silent_without_a_marker_and_shouts_on_regression() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("pdms_inst")
            .use_db("booled_repair_probe")
            .await
            .expect("use db");
        db.query(
            "CREATE pe:24379_400 SET noun='SITE', dbnum=7997; CREATE inst_info:zzprobe; \
             INSERT RELATION INTO inst_relate [\
                { id: inst_relate:⟨24379_400⟩, in: pe:24379_400, out: inst_info:zzprobe, \
                  dbnum: 7997, booled_id: 'b9', insts_flat: [{ geo_hash: 'pos1' }] }];",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seed stale-writer row");

        let probed = probe_booled_flat_regression_after_migration_on(&db, &[])
            .await
            .expect("probe without marker");
        assert_eq!(probed, None, "标记未落时探针必须不探直接返回");

        db.query(
            "UPSERT queue_control:booled_flat_repair_migration SET spec = 'test', \
             repaired = 0, completed_at = time::now();",
        )
        .await
        .expect("marker transport")
        .check()
        .expect("land marker");
        let probed = probe_booled_flat_regression_after_migration_on(&db, &[])
            .await
            .expect("probe with marker");
        assert_eq!(probed, Some(true), "标记已落而老格式行在库，探针必须报告再现");

        db.query("UPDATE inst_relate:⟨24379_400⟩ SET insts_flat = [{ geo_hash: 'b9' }];")
            .await
            .expect("fix transport")
            .check()
            .expect("fix row");
        let probed = probe_booled_flat_regression_after_migration_on(&db, &[])
            .await
            .expect("probe clean");
        assert_eq!(probed, Some(false), "库干净时探针必须回 Some(false)");
    }
}

/// W4（D6）：生成行元数据的渲染期解析——journal 纯数据化。
#[cfg(test)]
mod inst_meta_tests {
    use super::*;
    use aios_core::RefnoEnum;
    use surrealdb::engine::any::connect;

    /// 注意**不能**用 4000000001 保留段：ref0 超过 2^31，RefU64 打包值越过
    /// pe/ses，不碰进程级 GLOBAL_AABB_TREE。
    fn refu(n: u64) -> RefU64 {
        RefU64((24379u64 << 32) | n)
    }

    /// WORL(786001) ← SITE(786002) ← ZONE(786003) ← EQUI(786004, dbnum/sesno 带全)。
    async fn seeded_db(name: &str) -> surrealdb::Surreal<surrealdb::engine::any::Any> {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("inst_meta").use_db(name).await.expect("use db");
        crate::runtime_exec::table_parity::init_schema_on(&db)
            .await
            .expect("schema + fn definitions");
        db.query(
            "UPSERT pe:24379_786001 CONTENT { noun: 'WORL' };\
             UPSERT pe:24379_786002 CONTENT { noun: 'SITE', owner: pe:24379_786001 };\
             UPSERT pe:24379_786003 CONTENT { noun: 'ZONE', owner: pe:24379_786002 };\
             UPSERT pe:24379_786004 CONTENT { noun: 'EQUI', owner: pe:24379_786003, dbnum: 7997, sesno: 43 };\
             UPSERT ses:[7997, 43] CONTENT { date: d'2026-08-07T00:00:00Z' };",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seeded");
        db
    }

    /// R3 的核心钉：渲染期解出的固定字面量与被退役的 `fn::` 在**同一个世界**上
    #[tokio::test(flavor = "multi_thread")]
    async fn resolved_literals_equal_the_retired_fn_evaluations() {
        let db = seeded_db("fn_parity").await;
        let equi = RefnoEnum::from(refu(786004));
        let metas = resolve_inst_meta_on(&db, &[equi]).await.expect("resolve");
        let meta = metas.get(&refu(786004)).expect("meta for equi");

        let pe = equi.to_pe_key();
        let mut response = db
            .query(format!(
                "RETURN {} == fn::anc_u64({pe});\
                 RETURN {} == {pe}.dbnum;",
                meta.anc_literal(),
                meta.dbnum_literal(),
            ))
            .await
            .expect("parity transport")
            .check()
            .expect("parity query");
        for (index, field) in ["anc", "dbnum"].iter().enumerate() {
            let equal: Option<bool> = response.take(index).expect("take flag");
            assert_eq!(
                equal,
                Some(true),
                "{field} 的已解值必须与被退役的 fn:: 求值逐值相等: {meta:?}"
            );
        }
        assert_eq!(meta.anc, vec![refu(786004).0, refu(786003).0, refu(786002).0, refu(786001).0], "anc = 自身 → 顶（含自身）");
    }

    /// P3 读侧便捷层：`fn::zone_u64` / `fn::site_u64` 从 anc 尾部定位，判据与
    /// 搭建：WORL 行不入库（database.rs 的 ignore_world_refno），SITE.owner
    /// fn::anc_u64）必须产出同一条含 WORL 的链，helpers 在其上取出 ZONE/SITE；
    #[tokio::test(flavor = "multi_thread")]
    async fn zone_and_site_helpers_locate_from_the_anc_tail() {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("inst_meta")
            .use_db("anc_tail_helpers")
            .await
            .expect("use db");
        crate::runtime_exec::table_parity::init_schema_on(&db)
            .await
            .expect("schema + fn definitions");
        db.query(
            "UPSERT pe:24379_786021 CONTENT { noun: 'SITE', owner: pe:24379_0 };\
             UPSERT pe:24379_786022 CONTENT { noun: 'ZONE', owner: pe:24379_786021 };\
             UPSERT pe:24379_786023 CONTENT { noun: 'EQUI', owner: pe:24379_786022, dbnum: 7997, sesno: 43 };",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seeded");
        let worl = 24379u64 << 32;
        let site = refu(786021).0;
        let zone = refu(786022).0;
        let equi = refu(786023).0;
        let metas = resolve_inst_meta_on(&db, &[RefnoEnum::from(refu(786023))])
            .await
            .expect("resolve");
        let meta = metas.get(&refu(786023)).expect("meta for equi");
        assert_eq!(meta.anc, vec![equi, zone, site, worl], "生产形制的链尾必须收着 ref1=0 的 WORL");

        let mut response = db
            .query(format!(
                "RETURN fn::anc_u64(pe:24379_786023) == {};\
                 RETURN fn::zone_u64(fn::anc_u64(pe:24379_786023));\
                 RETURN fn::site_u64(fn::anc_u64(pe:24379_786023));\
                 RETURN fn::zone_u64({});\
                 RETURN fn::zone_u64(fn::anc_u64(pe:24379_786022));\
                 RETURN fn::site_u64(fn::anc_u64(pe:24379_786021));\
                 RETURN fn::zone_u64(fn::anc_u64(pe:24379_786021));\
                 RETURN fn::zone_u64([]);\
                 RETURN fn::site_u64([]);",
                meta.anc_literal(),
                meta.anc_literal(),
            ))
            .await
            .expect("helper transport")
            .check()
            .expect("helper queries");
        let agree: Option<bool> = response.take(0).expect("take parity");
        assert_eq!(
            agree,
            Some(true),
            "fn::anc_u64 必须与 Rust 解析器产出同一条链"
        );
        let checks: [(usize, Option<u64>, &str); 8] = [
            (1, Some(zone), "zone = 倒数第 3（链尾 WORL 偏移 1）"),
            (2, Some(site), "site = 倒数第 2（链尾 WORL 偏移 1）"),
            (3, Some(zone), "字面量入参与函数值入参同一取位"),
            (4, Some(zone), "ZONE 自身按「含自身」语义返回自己"),
            (5, Some(site), "SITE 自身按「含自身」语义返回自己"),
            (6, None, "SITE 之上没有 ZONE → NONE"),
            (7, None, "空链 zone → NONE 不误报"),
            (8, None, "空链 site → NONE 不误报"),
        ];
        for (index, expected, why) in checks {
            let got: Option<i64> = response.take(index).expect("take helper value");
            assert_eq!(got, expected.map(|v| v as i64), "{why}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn resolving_meta_never_touches_the_session_table() {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("inst_meta")
            .use_db("no_ses_reads")
            .await
            .expect("use db");
        db.query(
            "UPSERT pe:24379_786011 CONTENT { noun: 'ZONE' };\
             UPSERT pe:24379_786012 CONTENT { noun: 'EQUI', owner: pe:24379_786011, dbnum: 7997, sesno: 7 };",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seeded");

        // `ses` 行一条都不播：旧解析器会在这里点查 `ses:[7997, 7].date`。
        let metas = resolve_inst_meta_on(&db, &[RefnoEnum::from(refu(786012))])
            .await
            .expect("没有 ses 行也必须解得出来");
        let meta = metas.get(&refu(786012)).expect("meta");
        assert_eq!(meta.dbnum_literal(), "7997");
        assert_eq!(meta.anc, vec![refu(786012).0, refu(786011).0]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_broken_owner_chain_fails_loudly() {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("inst_meta")
            .use_db("broken_chain")
            .await
            .expect("use db");
        db.query(
            "UPSERT pe:24379_786022 CONTENT { noun: 'EQUI', owner: pe:24379_786021, dbnum: 7997, sesno: 1 };",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seeded");
        let error = resolve_inst_meta_on(&db, &[RefnoEnum::from(refu(786022))])
            .await
            .expect_err("断链必须失败");
        assert!(error.to_string().contains("断裂"), "{error:#}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_omitted_world_row_still_terminates_the_chain() {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("inst_meta")
            .use_db("omitted_world")
            .await
            .expect("use db");
        db.query(
            "UPSERT pe:24384_23823 CONTENT { noun: 'BEND', owner: pe:16192_0, dbnum: 8000, sesno: 73 };",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seeded");

        let bend = RefnoEnum::from(RefU64((24384u64 << 32) | 23823));
        let meta = resolve_inst_meta_on(&db, &[bend])
            .await
            .expect("省略的 WORL 行必须按全量入库契约到顶").remove(&bend.refno()).expect("meta");
        assert_eq!(meta.anc, vec![bend.refno().0, RefU64(16192u64 << 32).0]);
    }

    /// 与旧 fn:: 对缺行的语义一致：seed 自己的行不在 → 空态渲染
    /// （anc [] / dbnum NONE），不报错。
    #[tokio::test(flavor = "multi_thread")]
    async fn a_missing_seed_renders_the_empty_shapes_the_fns_produced() {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("inst_meta")
            .use_db("missing_seed")
            .await
            .expect("use db");
        let metas = resolve_inst_meta_on(&db, &[RefnoEnum::from(refu(786031))])
            .await
            .expect("resolve");
        let meta = metas.get(&refu(786031)).expect("meta");
        assert_eq!(meta.anc_literal(), "[]");
        assert_eq!(meta.dbnum_literal(), "NONE");
    }

    /// `fn::find_ancestor_type(` / `fn::ses_date(` / `fn::anc_u64(` 内联求值。
    /// （启动自愈回填 `backfill_inst_relate_anc` 是直打持久层的非 journal 路径，
    /// 允许继续用 fn::，不在本钉范围。）
    #[test]
    fn generation_literals_are_pure_data_with_no_inline_fn_calls() {
        // `include_str!` preserves the checkout's line endings. Normalize them so this
        let inst_source = include_str!("shape_save.rs").replace("\r\n", "\n");
        let inst_body = inst_source
            .split_once("fn build_canonical_save_plan(")
            .expect("build_canonical_save_plan 必须存在")
            .1
            .split_once("\n#[cfg(test)]\nmod tests")
            .map(|(head, _)| head)
            .expect("生产保存路径到测试模块为止");
        let cata_source = include_str!("cata_model.rs");
        let cata_body = cata_source
            .split_once("pub async fn gen_cata_geos(")
            .expect("gen_cata_geos 必须存在").1;

        for marker in ["fn::find_ancestor_type(", "fn::ses_date(", "fn::anc_u64("] {
            assert!(!inst_body.contains(marker), "instance 保存计划的字面量必须是已解值（D6 回退即红）: {marker}");
            assert!(!cata_body.contains(marker), "gen_cata_geos 的字面量必须是已解值（D6 回退即红）: {marker}");
        }
    }
}
