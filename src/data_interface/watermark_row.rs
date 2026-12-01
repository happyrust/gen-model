//! 水位行（`dbnum_watermark`）的唯一业务写者与镜像作废凭据（增量架构 W2a，#453）。
//!
//! 每个写 `dbnum_watermark` 的渲染函数返回 [`RowWrite`]：里面绑着一条 SQL 语句和一张
//! [`MirrorDue`] 作废单。调用方照旧把它拼进自己的事务（事务边界不变）；事务确认提交后调
//! [`MirrorDue::committed`]，未提交或离线工具不需要动进程内镜像时显式调
//! [`MirrorDue::abandoned`]。
//!
//! 漏掉结算由三层挡住：
//! 1. 编译期：`#[must_use]` 配调用处的 `#[deny(unused_must_use)]`（crate 根带 `#![allow(warnings)]`，
//!    单靠 `warn` 级不会出声，见第 4 版计划第 2 节第 3 条）。
//! 2. 运行期：`MirrorDue::drop` 见到未结算的凭据会按范围兜底作废镜像、打一行 `log::error!`，
//!    不 panic（多作废一次只会多读一次库，不会放出陈旧缓存）。
//! 3. 观测与测试：[`unsettled_drop_count`] 对未结算丢弃计数，行为测试断言它未增长。

#![deny(
    unused_must_use,
    clippy::unwrap_used,
    clippy::panic_in_result_fn,
    clippy::fn_params_excessive_bools,
    clippy::struct_excessive_bools,
    clippy::await_holding_lock,
    clippy::let_underscore_lock
)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

use aios_core::SUL_DB;
use surrealdb::{Surreal, engine::any::Any};

use super::dbnum_state::{DbnumState, WATERMARK_TABLE, escape_surql_str};
use super::task_end::{RoomGenerationStamp, TaskEnd};

static UNSETTLED_DROP_COUNT: AtomicU64 = AtomicU64::new(0);

/// 提交成功以后要作废的镜像范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MirrorScope {
    Dbnum(u32),
    WholeTable,
}

impl MirrorScope {
    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Dbnum(a), Self::Dbnum(b)) if a == b => Self::Dbnum(a),
            _ => Self::WholeTable,
        }
    }

    fn invalidate_on(self, db: &Surreal<Any>) {
        match self {
            Self::Dbnum(dbnum) => DbnumState::invalidate_mirrored_on(db, dbnum),
            Self::WholeTable => {
                if std::ptr::eq(db, &*SUL_DB) {
                    DbnumState::invalidate_mirror();
                }
            }
        }
    }

    fn invalidate_unconditionally(self) {
        match self {
            Self::Dbnum(dbnum) => DbnumState::invalidate_mirrored(dbnum),
            Self::WholeTable => DbnumState::invalidate_mirror(),
        }
    }
}

/// 写水位行的一段语句，和它提交以后该作废的镜像范围。
#[must_use = "语句进了事务以后，要拿 into_parts 取出作废单并结算"]
#[derive(Debug)]
pub(crate) struct RowWrite {
    sql: String,
    due: MirrorDue,
}

impl RowWrite {
    pub(crate) fn new(sql: String, scope: MirrorScope) -> Self {
        Self {
            sql,
            due: MirrorDue::new(scope),
        }
    }

    pub(crate) fn sql(&self) -> &str {
        &self.sql
    }

    pub(crate) fn into_parts(self) -> (String, MirrorDue) {
        (self.sql, self.due)
    }
}

/// 提交成功以后要作废哪一格镜像。必须显式结算：[`Self::committed`] 或 [`Self::abandoned`]。
#[must_use = "事务确认成功后调 committed，没提交或离线工具调 abandoned"]
#[derive(Debug)]
pub(crate) struct MirrorDue {
    scope: MirrorScope,
    settled: bool,
}

impl MirrorDue {
    pub(crate) fn new(scope: MirrorScope) -> Self {
        Self {
            scope,
            settled: false,
        }
    }

    /// 同一笔事务里拼进多条水位语句时，把它们的作废单合并成一张。
    pub(crate) fn merge(mut self, mut other: Self) -> Self {
        self.settled = true;
        other.settled = true;
        Self::new(self.scope.merge(other.scope))
    }

    /// 事务已在 `db` 上确认提交：与 [`DbnumState::invalidate_mirrored_on`] 同一条规矩，
    /// 仅当 `db` 指向生产全局句柄 `SUL_DB` 时作废对应镜像范围。
    pub(crate) fn committed(mut self, db: &Surreal<Any>) {
        self.settled = true;
        self.scope.invalidate_on(db);
    }

    /// 多组批处理复用同一条水位语句时，每有一组提交成功即立刻作废镜像并记为已结算，
    /// 避免后续组还在跑时读侧看到旧镜像。整批若无任何一组成功，退出前仍须调
    /// [`Self::finish_batch`] 显式放弃。
    pub(crate) fn note_committed_in_batch(&mut self, db: &Surreal<Any>) {
        self.settled = true;
        self.scope.invalidate_on(db);
    }

    /// 配合 [`Self::note_committed_in_batch`] 收尾：若整批没有任何一组提交过，显式放弃；
    /// 已在某一组提交时结算过的，直接静默释放。
    pub(crate) fn finish_batch(mut self) {
        self.settled = true;
    }

    /// 事务未提交、只读测试渲染、或离线修复工具不作废进程镜像时显式调用。
    pub(crate) fn abandoned(mut self) {
        self.settled = true;
    }
}

impl Drop for MirrorDue {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        UNSETTLED_DROP_COUNT.fetch_add(1, Ordering::Relaxed);
        self.scope.invalidate_unconditionally();
        log::error!(
            "[watermark_row] MirrorDue 未经 committed/abandoned 即被丢弃（scope={:?}），已兜底作废镜像",
            self.scope
        );
    }
}

/// 进程内未经结算就被丢弃的 [`MirrorDue`] 累计次数，供观测与行为测试断言。
pub(crate) fn unsettled_drop_count() -> u64 {
    UNSETTLED_DROP_COUNT.load(Ordering::Relaxed)
}

/// 测试期协调全局 [`UNSETTLED_DROP_COUNT`] 观测的读写锁：
/// 断言计数不变的测试拿读锁（可并行），唯一故意触发漏结算丢弃的测试拿写锁，避免并发测试互串计数。
#[cfg(test)]
pub(crate) static UNSETTLED_DROP_TEST_LOCK: std::sync::LazyLock<tokio::sync::RwLock<()>> =
    std::sync::LazyLock::new(|| tokio::sync::RwLock::new(()));

/// 单个 `dbnum` 的单调应用水位推进语句（原 `increment_tail::render_watermark_advance`）。
///
/// 窗口尾事务、基线收口、任务初始化收尾与 `DbnumState::advance_applied` 共用这一处，
/// 避免两套渲染漂移。`applied_sesno_time` 与 `applied_source_hash` 的单调条件子句必须
/// 排在 `applied_sesno` 赋值之前（SurrealDB `SET` 按顺序求值）。
pub(crate) fn render_watermark_advance(
    dbnum: u32,
    end_sesno: i32,
    end_sesno_time: Option<&str>,
) -> RowWrite {
    let time_clause = end_sesno_time
        .map(|time| {
            format!(
                "applied_sesno_time = IF {end_sesno} >= (applied_sesno ?: 0) \
                 THEN '{}' ELSE applied_sesno_time END, ",
                escape_surql_str(time)
            )
        })
        .unwrap_or_default();
    let source_hash = crate::data_interface::batch_worker::active_frozen_source()
        .ok()
        .flatten()
        .filter(|source| {
            source.dbnum() as u32 == dbnum && source.target_sesno() as i32 == end_sesno
        })
        .and_then(|source| source.commit_token_json().ok())
        .map(|token| crate::data_interface::digest::digest(token.as_bytes()));
    let source_clause = source_hash
        .map(|hash| {
            format!(
                "applied_source_hash = IF {end_sesno} >= (applied_sesno ?: 0) THEN '{hash}' ELSE applied_source_hash END, "
            )
        })
        .unwrap_or_else(|| {
            format!(
                "applied_source_hash = IF {end_sesno} > (applied_sesno ?: 0) THEN NONE ELSE applied_source_hash END, "
            )
        });
    let sql = format!(
        "UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, \
         {time_clause}{source_clause}\
         applied_sesno = math::max([applied_sesno?:0, {end_sesno}]), \
         sesno = math::max([sesno?:0, {end_sesno}]), \
         state_revision = (state_revision ?? 0) + 1, \
         applied_at = time::now(), updated_at = time::now();"
    );
    RowWrite::new(sql, MirrorScope::Dbnum(dbnum))
}

/// 记录窗口规划时观察到的懒生成根数（原 `increment_tail::render_model_root_observation`）。
/// 它是观察值，不是承诺，也不参与两条链放行。
pub(crate) fn render_model_root_observation(
    dbnum: u32,
    lazy_roots: u32,
    observed_at: i32,
) -> RowWrite {
    let sql = format!(
        "UPDATE dbnum_watermark:{dbnum} SET model_lazy_roots = {lazy_roots}, \
         model_roots_observed_at = {observed_at}, updated_at = time::now();"
    );
    RowWrite::new(sql, MirrorScope::Dbnum(dbnum))
}

/// 空基线凭据语句（ADR-021，原 `increment_tail::render_confirmed_empty_baseline`）：
/// 合法空库把 `confirmed_empty_baseline_sesno` 钉在这一版，非空基线清掉它。
pub(crate) fn render_confirmed_empty_baseline(
    dbnum: u32,
    end_sesno: i32,
    confirmed_empty: bool,
) -> RowWrite {
    let sql = if confirmed_empty {
        format!("UPDATE dbnum_watermark:{dbnum} SET confirmed_empty_baseline_sesno = {end_sesno};")
    } else {
        format!("UPDATE dbnum_watermark:{dbnum} SET confirmed_empty_baseline_sesno = NONE;")
    };
    RowWrite::new(sql, MirrorScope::Dbnum(dbnum))
}

/// `model_catalogue_sessions` 的合并表达式（不含 `field = ` 前缀）：连续性闸（ADR-092 D2）
/// 把它包进 `IF` 时需要右值本身，[`render_catalogue_stamp_merge`] 则是整句。
fn catalogue_stamp_merge_expr(stamps: &BTreeMap<u32, u32>) -> String {
    let dbnums = stamps
        .keys()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    let entries = stamps
        .iter()
        .map(|(dbnum, session)| format!("{{ dbnum: {dbnum}, session: {session} }}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "array::concat(\
         (model_catalogue_sessions ?? []).filter(|$stamp| $stamp.dbnum NOT IN [{dbnums}]), \
         [{entries}])"
    )
}

/// 库级目录落款那一句（ADR-079）：`model_catalogue_sessions` 是 `[{ dbnum, session }, …]`，
/// 合并写——先把点名的目录从旧数组里摘掉，再把新落款并进去；没点名的目录原样保留。
#[allow(dead_code)]
pub(crate) fn render_catalogue_stamp_merge(stamps: &BTreeMap<u32, u32>) -> String {
    format!(
        "model_catalogue_sessions = {}",
        catalogue_stamp_merge_expr(stamps)
    )
}

/// 任务收尾的水位更新语句（原 `task_end::render_watermark_update`），含 ADR-092 D1/D2 连续性闸
/// 与数据水位闸 `WHERE (applied_sesno ?: 0) >= T`。模型水位不用盖时只剩 `state_revision` 前进，
/// 不带数据水位闸。
pub(crate) fn render_task_end_watermark_update(end: &TaskEnd) -> RowWrite {
    let TaskEnd {
        dbnum,
        target_sesno,
        ..
    } = *end;
    let mut sets: Vec<String> = Vec::new();
    let mut stamps = false;

    if let Some(model) = &end.model {
        if end.model_stamps() {
            stamps = true;
            // ADR-092 D1/D2 连续性闸：本任务模型左端越过库上当前模型水位时拒盖
            // （`model_base_sesno <= (model_sesno ?: 0)`，NONE 视为 0）。≤0 与没带
            // 左端的旧路径恒真，渲染出的 SQL 与从前逐位相同。判据落在 SET 表达式里
            // ——同一笔事务内读判改写，不是「读后写两笔」。
            let base = end.model_base_sesno.unwrap_or(0).max(0);
            let gate = |field: &str, expr: String| -> String {
                if base > 0 {
                    format!(
                        "{field} = IF {base} <= (model_sesno ?: 0) THEN {expr} ELSE {field} END"
                    )
                } else {
                    format!("{field} = {expr}")
                }
            };
            if let Some(time) = end.target_time.as_deref() {
                sets.push(gate(
                    "model_sesno_time",
                    format!(
                        "IF {target_sesno} >= (model_sesno ?: 0) \
                         THEN '{}' ELSE model_sesno_time END",
                        escape_surql_str(time)
                    ),
                ));
            }
            sets.push(gate(
                "model_sesno",
                format!("math::max([model_sesno ?: 0, {target_sesno}])"),
            ));
            sets.push(gate("model_settled_at", "time::now()".to_owned()));
            sets.push(gate(
                "model_generator",
                format!(
                    "'{}'",
                    escape_surql_str(
                        crate::fast_model::generator_identity::generator_fingerprint()
                    )
                ),
            ));
            if let Some(catalogue_stamps) = model
                .catalogue_sessions
                .as_ref()
                .filter(|stamps| !stamps.is_empty())
            {
                sets.push(gate(
                    "model_catalogue_sessions",
                    catalogue_stamp_merge_expr(catalogue_stamps),
                ));
            }
            match &model.room_generation {
                RoomGenerationStamp::Untouched => {}
                RoomGenerationStamp::Cleared => {
                    sets.push(gate("model_room_generation", "NONE".to_owned()));
                    sets.push(gate("model_room_stray_generations", "[]".to_owned()));
                }
                RoomGenerationStamp::Aligned(generation) => {
                    sets.push(gate(
                        "model_room_generation",
                        format!("'{}'", escape_surql_str(generation)),
                    ));
                    sets.push(gate("model_room_stray_generations", "[]".to_owned()));
                }
            }
        }
        sets.push(format!("model_dead_roots = {}", model.dead_roots));
        sets.push(format!("model_roots_observed_at = {target_sesno}"));
    }

    sets.push("state_revision = (state_revision ?? 0) + 1".to_owned());
    sets.push("updated_at = time::now()".to_owned());

    let guard = if stamps {
        format!(" WHERE (applied_sesno ?: 0) >= {target_sesno}")
    } else {
        String::new()
    };
    let sql = format!(
        "UPDATE {WATERMARK_TABLE}:{dbnum} SET {}{guard} RETURN id, model_sesno;",
        sets.join(", ")
    );
    RowWrite::new(sql, MirrorScope::Dbnum(dbnum))
}

/// 整库 / 定向房间重算完成后的对齐代号盖章语句（原 `room_recompute::stamp_dbnum_room_generation`）。
///
/// 必须用 `UPSERT` 并同时写行内 `dbnum` 列（issue #57 副案）：期望集里的库可能尚未落过水位行，
/// `UPDATE` 会静默空转；缺 `dbnum` 列的稀疏行会被登记表过滤掉。
pub(crate) fn render_room_generation_stamp(dbnum: u32, generation: &str) -> RowWrite {
    let sql = format!(
        "UPSERT dbnum_watermark:{dbnum} SET dbnum = {dbnum}, model_room_generation = '{}', model_room_stray_generations = [];",
        escape_surql_str(generation)
    );
    RowWrite::new(sql, MirrorScope::Dbnum(dbnum))
}

/// 记录房间归属按另一代写过根的游离代号语句（原 `model_db_adapter::stray_room_generation_statement`）。
///
/// 末尾保留 `\n`，与 `pack_publication_transactions` 原 epilogue 逐字一致；
/// `array::union` 是为兼容这一版 SurrealDB 不支持数组 `+` 的限制。
pub(crate) fn render_stray_room_generation(dbnum: u32, generation: &str) -> RowWrite {
    let sql = format!(
        "UPDATE dbnum_watermark:{dbnum} SET model_room_stray_generations = \
         array::union(model_room_stray_generations ?? [], ['{}']);\n",
        escape_surql_str(generation)
    );
    RowWrite::new(sql, MirrorScope::Dbnum(dbnum))
}

/// 整表清空房间对齐代号与游离代号语句（原 `web_service::handlers::clear_room_rebuild_edges_on`）。
///
/// 整表改写，提交成功后必须作废整张水位镜像（[`MirrorScope::WholeTable`]）。
pub(crate) fn render_clear_all_room_generations() -> RowWrite {
    RowWrite::new(
        "UPDATE dbnum_watermark SET model_room_generation = NONE, model_room_stray_generations = [];"
            .to_owned(),
        MirrorScope::WholeTable,
    )
}

/// 离线窗口纠正尾事务里的水位原值写回语句（原 `window_repair::repair_committed_window`）。
///
/// 纠正只按原值重申、不推进水位，调用方按第 3 版 4.8 第 2 条显式走 [`MirrorDue::abandoned`]，
/// 保持「写完不作废进程镜像」的既有行为。
pub(crate) fn render_repair_watermark_reassert(dbnum: u32, expect_watermark: i32) -> RowWrite {
    RowWrite::new(
        format!(
            "UPDATE dbnum_watermark:{dbnum} SET applied_sesno = {expect_watermark}, sesno = {expect_watermark};"
        ),
        MirrorScope::Dbnum(dbnum),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_interface::dbnum_state::mirror_test_support::MirrorTestScope;

    #[tokio::test]
    async fn committed_invalidates_only_the_production_handle_and_keeps_other_dbs_untouched() {
        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.read().await;
        let mem_db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        mem_db
            .use_ns("watermark_row")
            .use_db("committed")
            .await
            .expect("use db");

        let scope = MirrorTestScope::enable("watermark-row-committed");
        scope.seed(8000, 10, Some("g1"));
        scope.seed(8001, 20, Some("g1"));
        let drops_before = unsettled_drop_count();

        // 非生产库（mem://）提交：不得碰生产进程镜像。
        let write = RowWrite::new(
            "UPDATE dbnum_watermark:8000 SET applied_sesno = 11;".to_owned(),
            MirrorScope::Dbnum(8000),
        );
        assert_eq!(
            write.sql(),
            "UPDATE dbnum_watermark:8000 SET applied_sesno = 11;"
        );
        let (_, due) = write.into_parts();
        due.committed(&mem_db);
        assert!(scope.is_cached(8000), "mem:// 提交不得作废生产镜像格");
        assert!(scope.is_cached(8001), "无关库更不能动");

        // 生产全局句柄（SUL_DB）提交：精确作废那一格，不动相邻库。
        let (_, due) = RowWrite::new(
            "UPDATE dbnum_watermark:8000 SET applied_sesno = 12;".to_owned(),
            MirrorScope::Dbnum(8000),
        )
        .into_parts();
        due.committed(&SUL_DB);
        assert!(!scope.is_cached(8000), "生产库提交必须作废 8000 这一格");
        assert!(scope.is_cached(8001), "单库作废不得波及 8001");

        // 整表范围在 mem:// 上不动，在 SUL_DB 上清掉全部缓存格。
        scope.seed(8000, 12, Some("g1"));
        let (_, due_mem) = RowWrite::new(
            "UPDATE dbnum_watermark SET model_room_generation = NONE;".to_owned(),
            MirrorScope::WholeTable,
        )
        .into_parts();
        due_mem.committed(&mem_db);
        assert!(scope.is_cached(8000) && scope.is_cached(8001));

        let (_, due_prod) = RowWrite::new(
            "UPDATE dbnum_watermark SET model_room_generation = NONE;".to_owned(),
            MirrorScope::WholeTable,
        )
        .into_parts();
        due_prod.committed(&SUL_DB);
        assert!(
            !scope.is_cached(8000) && !scope.is_cached(8001),
            "WholeTable 在生产库提交必须整表作废"
        );
        assert_eq!(
            unsettled_drop_count(),
            drops_before,
            "全部显式结算不得增加漏结算计数"
        );
    }

    #[test]
    fn abandoned_leaves_mirror_and_drop_counter_untouched() {
        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.blocking_read();
        let scope = MirrorTestScope::enable("watermark-row-abandoned");
        scope.seed(8002, 5, None);
        let drops_before = unsettled_drop_count();

        let (_, due) = RowWrite::new(
            "UPDATE dbnum_watermark:8002 SET applied_sesno = 5;".to_owned(),
            MirrorScope::Dbnum(8002),
        )
        .into_parts();
        due.abandoned();

        assert!(scope.is_cached(8002), "abandoned 不得作废镜像");
        assert_eq!(unsettled_drop_count(), drops_before);
    }

    #[test]
    fn merge_combines_scopes_without_counting_consumed_dues_as_unsettled() {
        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.blocking_read();
        let scope = MirrorTestScope::enable("watermark-row-merge");
        scope.seed(8010, 1, None);
        scope.seed(8011, 1, None);
        let drops_before = unsettled_drop_count();

        let merged_same = MirrorDue::new(MirrorScope::Dbnum(8010))
            .merge(MirrorDue::new(MirrorScope::Dbnum(8010)));
        merged_same.committed(&SUL_DB);
        assert!(!scope.is_cached(8010));
        assert!(scope.is_cached(8011), "同 dbnum 合并仍只作废那一格");

        scope.seed(8010, 2, None);
        let merged_diff = MirrorDue::new(MirrorScope::Dbnum(8010))
            .merge(MirrorDue::new(MirrorScope::Dbnum(8011)));
        merged_diff.committed(&SUL_DB);
        assert!(
            !scope.is_cached(8010) && !scope.is_cached(8011),
            "不同 dbnum 合并升格为整表作废"
        );
        assert_eq!(unsettled_drop_count(), drops_before);
    }

    #[test]
    fn unsettled_drop_invalidates_mirror_as_safety_net_and_increments_counter() {
        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.blocking_write();
        let scope = MirrorTestScope::enable("watermark-row-unsettled-drop");
        scope.seed(8020, 7, None);
        scope.seed(8021, 8, None);
        let drops_before = unsettled_drop_count();

        // 模拟调用方绑到变量上却忘了调 committed / abandoned。
        let forgotten = RowWrite::new(
            "UPDATE dbnum_watermark:8020 SET applied_sesno = 9;".to_owned(),
            MirrorScope::Dbnum(8020),
        );
        drop(forgotten);

        assert!(
            !scope.is_cached(8020),
            "漏结算丢弃必须兜底作废对应 dbnum 镜像"
        );
        assert!(scope.is_cached(8021), "单格漏结算兜底不得误清其它库");
        assert_eq!(unsettled_drop_count(), drops_before + 1);

        let forgotten_whole = MirrorDue::new(MirrorScope::WholeTable);
        drop(forgotten_whole);
        assert!(!scope.is_cached(8021), "整表凭据漏结算丢弃必须兜底整表作废");
        assert_eq!(unsettled_drop_count(), drops_before + 2);
    }

    #[test]
    fn increment_tail_renderers_match_legacy_sql_verbatim() {
        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.blocking_read();
        let drops_before = unsettled_drop_count();

        let (sql_with_time, due) =
            render_watermark_advance(7997, 42, Some("2026-11-07T10:00:00+08:00")).into_parts();
        due.abandoned();
        assert_eq!(
            sql_with_time,
            "UPSERT dbnum_watermark:7997 SET dbnum = 7997, \
             applied_sesno_time = IF 42 >= (applied_sesno ?: 0) THEN '2026-11-07T10:00:00+08:00' ELSE applied_sesno_time END, \
             applied_source_hash = IF 42 > (applied_sesno ?: 0) THEN NONE ELSE applied_source_hash END, \
             applied_sesno = math::max([applied_sesno?:0, 42]), \
             sesno = math::max([sesno?:0, 42]), \
             state_revision = (state_revision ?? 0) + 1, \
             applied_at = time::now(), updated_at = time::now();"
        );

        let (sql_no_time, due) = render_watermark_advance(7997, 42, None).into_parts();
        due.abandoned();
        assert_eq!(
            sql_no_time,
            "UPSERT dbnum_watermark:7997 SET dbnum = 7997, \
             applied_source_hash = IF 42 > (applied_sesno ?: 0) THEN NONE ELSE applied_source_hash END, \
             applied_sesno = math::max([applied_sesno?:0, 42]), \
             sesno = math::max([sesno?:0, 42]), \
             state_revision = (state_revision ?? 0) + 1, \
             applied_at = time::now(), updated_at = time::now();"
        );

        let (sql_obs, due) = render_model_root_observation(8000, 17, 55).into_parts();
        due.abandoned();
        assert_eq!(
            sql_obs,
            "UPDATE dbnum_watermark:8000 SET model_lazy_roots = 17, \
             model_roots_observed_at = 55, updated_at = time::now();"
        );

        let (sql_empty_true, due) = render_confirmed_empty_baseline(8001, 12, true).into_parts();
        due.abandoned();
        assert_eq!(
            sql_empty_true,
            "UPDATE dbnum_watermark:8001 SET confirmed_empty_baseline_sesno = 12;"
        );

        let (sql_empty_false, due) = render_confirmed_empty_baseline(8001, 12, false).into_parts();
        due.abandoned();
        assert_eq!(
            sql_empty_false,
            "UPDATE dbnum_watermark:8001 SET confirmed_empty_baseline_sesno = NONE;"
        );

        assert_eq!(unsettled_drop_count(), drops_before);
    }

    #[test]
    fn task_end_watermark_update_matches_legacy_sql_and_continuity_gate_verbatim() {
        use crate::data_interface::task_end::TaskModelOutcome;

        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.blocking_read();
        let drops_before = unsettled_drop_count();
        let fp = escape_surql_str(crate::fast_model::generator_identity::generator_fingerprint());

        let mut catalogues = BTreeMap::new();
        catalogues.insert(7000, 274);
        let gated_end = TaskEnd {
            dbnum: 8000,
            target_sesno: 26,
            data: None,
            target_time: Some("2026-09-10T09:00:00+08:00".to_owned()),
            model: Some(TaskModelOutcome {
                all_roots_ok: true,
                dead_roots: 0,
                catalogue_sessions: Some(catalogues),
                room_generation: RoomGenerationStamp::Aligned("g1".to_owned()),
            }),
            model_base_sesno: Some(20),
        };
        let (sql, due) = render_task_end_watermark_update(&gated_end).into_parts();
        due.abandoned();
        let expected = format!(
            "UPDATE dbnum_watermark:8000 SET \
             model_sesno_time = IF 20 <= (model_sesno ?: 0) THEN IF 26 >= (model_sesno ?: 0) THEN '2026-09-10T09:00:00+08:00' ELSE model_sesno_time END ELSE model_sesno_time END, \
             model_sesno = IF 20 <= (model_sesno ?: 0) THEN math::max([model_sesno ?: 0, 26]) ELSE model_sesno END, \
             model_settled_at = IF 20 <= (model_sesno ?: 0) THEN time::now() ELSE model_settled_at END, \
             model_generator = IF 20 <= (model_sesno ?: 0) THEN '{fp}' ELSE model_generator END, \
             model_catalogue_sessions = IF 20 <= (model_sesno ?: 0) THEN array::concat((model_catalogue_sessions ?? []).filter(|$stamp| $stamp.dbnum NOT IN [7000]), [{{ dbnum: 7000, session: 274 }}]) ELSE model_catalogue_sessions END, \
             model_room_generation = IF 20 <= (model_sesno ?: 0) THEN 'g1' ELSE model_room_generation END, \
             model_room_stray_generations = IF 20 <= (model_sesno ?: 0) THEN [] ELSE model_room_stray_generations END, \
             model_dead_roots = 0, \
             model_roots_observed_at = 26, \
             state_revision = (state_revision ?? 0) + 1, \
             updated_at = time::now() \
             WHERE (applied_sesno ?: 0) >= 26 RETURN id, model_sesno;"
        );
        assert_eq!(sql, expected);

        let failed_end = TaskEnd {
            dbnum: 8000,
            target_sesno: 26,
            data: None,
            target_time: None,
            model: Some(TaskModelOutcome {
                all_roots_ok: false,
                dead_roots: 3,
                catalogue_sessions: None,
                room_generation: RoomGenerationStamp::Cleared,
            }),
            model_base_sesno: Some(20),
        };
        let (failed_sql, due) = render_task_end_watermark_update(&failed_end).into_parts();
        due.abandoned();
        assert_eq!(
            failed_sql,
            "UPDATE dbnum_watermark:8000 SET \
             model_dead_roots = 3, \
             model_roots_observed_at = 26, \
             state_revision = (state_revision ?? 0) + 1, \
             updated_at = time::now() RETURN id, model_sesno;"
        );

        assert_eq!(unsettled_drop_count(), drops_before);
    }

    #[test]
    fn room_generation_stamp_matches_legacy_sql_verbatim() {
        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.blocking_read();
        let drops_before = unsettled_drop_count();
        let (sql, due) = render_room_generation_stamp(7000, "g'1").into_parts();
        due.abandoned();
        assert_eq!(
            sql,
            "UPSERT dbnum_watermark:7000 SET dbnum = 7000, model_room_generation = 'g\\'1', model_room_stray_generations = [];"
        );
        assert_eq!(unsettled_drop_count(), drops_before);
    }

    #[test]
    fn stray_room_generation_matches_legacy_sql_verbatim() {
        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.blocking_read();
        let drops_before = unsettled_drop_count();
        let (sql, due) = render_stray_room_generation(8000, "g'2").into_parts();
        due.abandoned();
        assert_eq!(
            sql,
            "UPDATE dbnum_watermark:8000 SET model_room_stray_generations = array::union(model_room_stray_generations ?? [], ['g\\'2']);\n"
        );
        assert_eq!(unsettled_drop_count(), drops_before);
    }

    #[test]
    fn clear_all_room_generations_matches_legacy_sql_verbatim() {
        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.blocking_read();
        let drops_before = unsettled_drop_count();
        let (sql, due) = render_clear_all_room_generations().into_parts();
        due.abandoned();
        assert_eq!(
            sql,
            "UPDATE dbnum_watermark SET model_room_generation = NONE, model_room_stray_generations = [];"
        );
        assert_eq!(unsettled_drop_count(), drops_before);
    }

    #[test]
    fn repair_watermark_reassert_matches_legacy_sql_verbatim() {
        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.blocking_read();
        let drops_before = unsettled_drop_count();
        let (sql, due) = render_repair_watermark_reassert(7997, 42).into_parts();
        due.abandoned();
        assert_eq!(
            sql,
            "UPDATE dbnum_watermark:7997 SET applied_sesno = 42, sesno = 42;"
        );
        assert_eq!(unsettled_drop_count(), drops_before);
    }

    /// W2a.8 行为验收：每一种水位行事实在 `mem://` 库上真实写一次，凭据结算后旧镜像作废，
    /// 再读库行与回填后的镜像两边逐字段一致；离线纠正走 `abandoned()` 保持镜像不动。
    #[tokio::test]
    async fn every_watermark_fact_writes_row_and_keeps_database_and_mirror_in_sync() {
        use crate::data_interface::dbnum_state::mirror_test_support::read_raw_row_on;
        use crate::data_interface::dbnum_state::{CatalogueStampRow, DbnumState};
        use crate::data_interface::task_end::TaskModelOutcome;

        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.read().await;
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("watermark_row")
            .use_db("all_facts_parity")
            .await
            .expect("use db");
        let drops_before = unsettled_drop_count();

        async fn exec_and_verify_mirror(
            db: &Surreal<Any>,
            dbnum: u32,
            write: RowWrite,
            tag: &str,
        ) -> DbnumState {
            let (sql, due) = write.into_parts();
            db.query(sql)
                .await
                .expect("write transport")
                .check()
                .expect("write statement");
            let from_db = DbnumState::read_on(db, dbnum)
                .await
                .expect("read_on")
                .expect("watermark row must exist");
            let raw_row = read_raw_row_on(db, dbnum).await.expect("read raw row");
            let from_mirror = {
                let scope = MirrorTestScope::enable(tag);
                scope.seed(dbnum, -1, Some("stale-gen"));
                due.committed(&SUL_DB);
                assert!(
                    !scope.is_cached(dbnum),
                    "提交凭据必须先作废旧镜像（tag={tag}）"
                );
                scope
                    .reload_from_db_row_and_read(dbnum, raw_row)
                    .expect("mirror row after reload")
            };
            assert_eq!(from_mirror.dbnum, from_db.dbnum);
            assert_eq!(from_mirror.applied_sesno, from_db.applied_sesno);
            assert_eq!(from_mirror.applied_sesno_time, from_db.applied_sesno_time);
            assert_eq!(
                from_mirror.confirmed_empty_baseline_sesno,
                from_db.confirmed_empty_baseline_sesno
            );
            assert_eq!(from_mirror.model_sesno, from_db.model_sesno);
            assert_eq!(from_mirror.model_lazy_roots, from_db.model_lazy_roots);
            assert_eq!(from_mirror.model_dead_roots, from_db.model_dead_roots);
            assert_eq!(
                from_mirror.model_roots_observed_at,
                from_db.model_roots_observed_at
            );
            assert_eq!(
                from_mirror.model_catalogue_sessions,
                from_db.model_catalogue_sessions
            );
            assert_eq!(
                from_mirror.model_room_generation,
                from_db.model_room_generation
            );
            assert_eq!(
                from_mirror.model_room_stray_generations,
                from_db.model_room_stray_generations
            );
            assert_eq!(from_mirror.state_revision, from_db.state_revision);
            from_db
        }

        // 1. 应用水位推进
        let s1 = exec_and_verify_mirror(
            &db,
            8100,
            render_watermark_advance(8100, 30, Some("2026-12-01T10:00:00+08:00")),
            "w2a8-advance",
        )
        .await;
        assert_eq!(s1.applied_sesno, 30);
        assert_eq!(
            s1.applied_sesno_time.as_deref(),
            Some("2026-12-01T10:00:00+08:00")
        );

        // 2. 懒生成根观察
        let s2 = exec_and_verify_mirror(
            &db,
            8100,
            render_model_root_observation(8100, 12, 30),
            "w2a8-lazy-obs",
        )
        .await;
        assert_eq!(s2.model_lazy_roots, Some(12));
        assert_eq!(s2.model_roots_observed_at, Some(30));

        // 3. 空基线凭据（置位 + 清空）
        let s3 = exec_and_verify_mirror(
            &db,
            8100,
            render_confirmed_empty_baseline(8100, 30, true),
            "w2a8-empty-true",
        )
        .await;
        assert_eq!(s3.confirmed_empty_baseline_sesno, Some(30));
        let s3_clear = exec_and_verify_mirror(
            &db,
            8100,
            render_confirmed_empty_baseline(8100, 30, false),
            "w2a8-empty-false",
        )
        .await;
        assert_eq!(s3_clear.confirmed_empty_baseline_sesno, None);

        // 4. 任务收尾（模型水位 + 目录落款 + 房间代号）
        let mut catalogues = BTreeMap::new();
        catalogues.insert(7000, 274);
        let s4 = exec_and_verify_mirror(
            &db,
            8100,
            render_task_end_watermark_update(&TaskEnd {
                dbnum: 8100,
                target_sesno: 30,
                data: None,
                target_time: Some("2026-12-01T10:00:00+08:00".to_owned()),
                model: Some(TaskModelOutcome {
                    all_roots_ok: true,
                    dead_roots: 0,
                    catalogue_sessions: Some(catalogues),
                    room_generation: RoomGenerationStamp::Aligned("g-init".to_owned()),
                }),
                model_base_sesno: None,
            }),
            "w2a8-task-end",
        )
        .await;
        assert_eq!(s4.model_sesno, 30);
        assert_eq!(
            s4.model_catalogue_sessions,
            vec![CatalogueStampRow {
                dbnum: 7000,
                session: 274
            }]
        );
        assert_eq!(s4.model_room_generation.as_deref(), Some("g-init"));
        assert!(s4.model_room_stray_generations.is_empty());

        // 5. 游离房间代号追加
        let s5 = exec_and_verify_mirror(
            &db,
            8100,
            render_stray_room_generation(8100, "g-stray-1"),
            "w2a8-stray",
        )
        .await;
        assert_eq!(
            s5.model_room_stray_generations,
            vec!["g-stray-1".to_owned()]
        );

        // 6. 房间代号独立盖章（同时清空游离代号）
        let s6 = exec_and_verify_mirror(
            &db,
            8100,
            render_room_generation_stamp(8100, "g-recomputed"),
            "w2a8-room-stamp",
        )
        .await;
        assert_eq!(s6.model_room_generation.as_deref(), Some("g-recomputed"));
        assert!(s6.model_room_stray_generations.is_empty());

        // 7. 整表清房间代号（WholeTable 凭据）
        let s7 = exec_and_verify_mirror(
            &db,
            8100,
            render_clear_all_room_generations(),
            "w2a8-clear-all",
        )
        .await;
        assert_eq!(s7.model_room_generation, None);
        assert!(s7.model_room_stray_generations.is_empty());

        // 8. 离线纠正原值写回：凭据走 abandoned，不作废镜像，库上水位原值保留
        let (repair_sql, repair_due) = render_repair_watermark_reassert(8100, 30).into_parts();
        db.query(repair_sql)
            .await
            .expect("repair transport")
            .check()
            .expect("repair statement");
        {
            let scope = MirrorTestScope::enable("w2a8-repair-abandoned");
            scope.seed(8100, 30, None);
            repair_due.abandoned();
            assert!(scope.is_cached(8100), "离线纠正走 abandoned 不得作废镜像");
        }
        let s8 = DbnumState::read_on(&db, 8100)
            .await
            .expect("read after repair")
            .expect("row remains");
        assert_eq!(s8.applied_sesno, 30);

        assert_eq!(unsettled_drop_count(), drops_before);
    }

    /// W2a.8 行为验收：连续性闸放行（`model_base_sesno <= 库上 model_sesno`），
    /// 模型水位、目录落款、房间代号与生成器落款一并盖上，镜像作废后与库行一致。
    #[tokio::test]
    async fn continuity_gate_allows_contiguous_stamp_and_syncs_mirror() {
        use crate::data_interface::dbnum_state::mirror_test_support::read_raw_row_on;
        use crate::data_interface::dbnum_state::{CatalogueStampRow, DbnumState};
        use crate::data_interface::task_end::TaskModelOutcome;

        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.read().await;
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("watermark_row")
            .use_db("continuity_allow")
            .await
            .expect("use db");
        db.query(
            "CREATE dbnum_watermark:8200 SET dbnum = 8200, applied_sesno = 26, model_sesno = 20, \
             state_revision = 4, model_room_generation = 'g0', model_room_stray_generations = ['g-old'];",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seed statement");

        let drops_before = unsettled_drop_count();
        let mut catalogues = BTreeMap::new();
        catalogues.insert(7000, 274);
        let (sql, due) = render_task_end_watermark_update(&TaskEnd {
            dbnum: 8200,
            target_sesno: 26,
            data: None,
            target_time: Some("2026-12-01T11:00:00+08:00".to_owned()),
            model: Some(TaskModelOutcome {
                all_roots_ok: true,
                dead_roots: 0,
                catalogue_sessions: Some(catalogues),
                room_generation: RoomGenerationStamp::Aligned("g1".to_owned()),
            }),
            model_base_sesno: Some(20),
        })
        .into_parts();

        db.query(sql)
            .await
            .expect("update transport")
            .check()
            .expect("update statement");

        let from_db = DbnumState::read_on(&db, 8200)
            .await
            .expect("read_on")
            .expect("row");
        let raw_row = read_raw_row_on(&db, 8200).await.expect("raw row");
        let from_mirror = {
            let scope = MirrorTestScope::enable("w2a8-continuity-allow");
            scope.seed(8200, 26, Some("g0"));
            due.committed(&SUL_DB);
            assert!(!scope.is_cached(8200));
            scope
                .reload_from_db_row_and_read(8200, raw_row)
                .expect("reloaded mirror")
        };

        assert_eq!(from_db.model_sesno, 26);
        assert_eq!(from_db.model_room_generation.as_deref(), Some("g1"));
        assert!(from_db.model_room_stray_generations.is_empty());
        assert_eq!(
            from_db.model_catalogue_sessions,
            vec![CatalogueStampRow {
                dbnum: 7000,
                session: 274
            }]
        );
        assert_eq!(from_db.state_revision, 5);
        assert_eq!(from_mirror.model_sesno, from_db.model_sesno);
        assert_eq!(
            from_mirror.model_room_generation,
            from_db.model_room_generation
        );
        assert_eq!(
            from_mirror.model_catalogue_sessions,
            from_db.model_catalogue_sessions
        );
        assert_eq!(unsettled_drop_count(), drops_before);
    }

    /// W2a.8 行为验收：连续性闸挡下（`model_base_sesno > 库上 model_sesno`），
    /// 模型水位、目录落款、房间代号均保持旧值不被覆盖，修订号与根观测照常更新。
    #[tokio::test]
    async fn continuity_gate_blocks_skip_stamp_while_preserving_prior_stamps() {
        use crate::data_interface::dbnum_state::mirror_test_support::read_raw_row_on;
        use crate::data_interface::dbnum_state::{CatalogueStampRow, DbnumState};
        use crate::data_interface::task_end::TaskModelOutcome;

        let _drop_lock = UNSETTLED_DROP_TEST_LOCK.read().await;
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem boots");
        db.use_ns("watermark_row")
            .use_db("continuity_block")
            .await
            .expect("use db");
        db.query(
            "CREATE dbnum_watermark:8201 SET dbnum = 8201, applied_sesno = 26, model_sesno = 15, \
             state_revision = 4, model_room_generation = 'g0', \
             model_catalogue_sessions = [{ dbnum: 7000, session: 200 }];",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seed statement");

        let drops_before = unsettled_drop_count();
        let mut catalogues = BTreeMap::new();
        catalogues.insert(7000, 274);
        let (sql, due) = render_task_end_watermark_update(&TaskEnd {
            dbnum: 8201,
            target_sesno: 26,
            data: None,
            target_time: Some("2026-12-01T11:00:00+08:00".to_owned()),
            model: Some(TaskModelOutcome {
                all_roots_ok: true,
                dead_roots: 1,
                catalogue_sessions: Some(catalogues),
                room_generation: RoomGenerationStamp::Aligned("g1".to_owned()),
            }),
            model_base_sesno: Some(20),
        })
        .into_parts();

        db.query(sql)
            .await
            .expect("update transport")
            .check()
            .expect("update statement");

        let from_db = DbnumState::read_on(&db, 8201)
            .await
            .expect("read_on")
            .expect("row");
        let raw_row = read_raw_row_on(&db, 8201).await.expect("raw row");
        let from_mirror = {
            let scope = MirrorTestScope::enable("w2a8-continuity-block");
            scope.seed(8201, 26, Some("g0"));
            due.committed(&SUL_DB);
            assert!(!scope.is_cached(8201));
            scope
                .reload_from_db_row_and_read(8201, raw_row)
                .expect("reloaded mirror")
        };

        assert_eq!(from_db.model_sesno, 15, "跨洞不得前移模型水位");
        assert_eq!(
            from_db.model_room_generation.as_deref(),
            Some("g0"),
            "跨洞不得覆盖旧房间对齐代号"
        );
        assert_eq!(
            from_db.model_catalogue_sessions,
            vec![CatalogueStampRow {
                dbnum: 7000,
                session: 200
            }],
            "跨洞不得推进目录落款"
        );
        assert_eq!(from_db.model_dead_roots, Some(1));
        assert_eq!(from_db.model_roots_observed_at, Some(26));
        assert_eq!(from_db.state_revision, 5);
        assert_eq!(from_mirror.model_sesno, from_db.model_sesno);
        assert_eq!(
            from_mirror.model_room_generation,
            from_db.model_room_generation
        );
        assert_eq!(
            from_mirror.model_catalogue_sessions,
            from_db.model_catalogue_sessions
        );
        assert_eq!(unsettled_drop_count(), drops_before);
    }
}
