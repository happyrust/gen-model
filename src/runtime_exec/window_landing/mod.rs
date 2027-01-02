//! 数据窗口结构行的**同步**落库入口（ADR-071 D1 / D11）：`IncrementPipeline::apply_one` 把本窗
//! 的 pe / ATT_ / CATA 依赖行 / `ref_rev` / 随窗语句以零拷贝 [`WindowLanding`] 借用视图传入，
//! 随即在这里落成 SurrealDB 里的结构行，然后才走尾事务前移水位——行先落、水位最后。
//! 写的是 Plant UI 与料表读的那几张表：`pe` / `<NOUN>` / `ATT_*` / `pe_owner`、CATA 依赖行、
//! `ref_rev`、`datacenter_version` 状态。渲染器与基线 / 老直写路**同一份**
//! 顺序：CATA 依赖 → pe / ATT_（Replace，先删后插）→ `ref_rev` → 随窗语句 → 按产物名单失效缓存。
//! 回执 warnings（UDA 键缺失、墓碑退化、CATA 闭包缺失）随 [`LandingReport`] 回给任务，进任务回执。

use std::collections::{BTreeSet, HashSet};

use aios_core::{RefnoEnum, clear_all_caches_batch};
use aios_core::options::DbOption;
use anyhow::Context;
use serde::Serialize;
use surrealdb::{Surreal, engine::any::Any};

use crate::model_domain::cata_dependency::CataDependencyRows;
use crate::e3d_direct::e3d_collector::RetiredTypeRow;
use crate::e3d_direct::ele_ops::{PersistElementChange, PersistElementState, UdaKeyMap};
use crate::e3d_direct::primitives::wrap_in_transaction;

/// 直写窗口每块事务的语句数。
/// 原实现把整窗口拼成「单个事务」，大型系统库（如 amssys 冷启动 168 会话 ~4000+ 元素）
/// 会撑爆 SurrealDB ws 通道上限，报「receiving from an empty and closed channel」而整体
/// 失败。改为按本常量分块、每块自身原子提交：配合幂等 UPSERT 与「失败不推进水位、按
pub(crate) const PERSIST_TX_CHUNK: usize = 500;

/// 把窗口语句按 `chunk` 条一块包成独立事务，语句顺序不变——跨块引用与单事务同样是
/// （`direct_window_replay_parity`）共用这一份分块，对拍里的「中途 kill」就是在这些块的
pub(crate) fn persist_transaction_batches(statements: &[String], chunk: usize) -> Vec<String> {
    statements
        .chunks(chunk.max(1))
        .filter_map(wrap_in_transaction)
        .collect()
}

/// 整窗口的事务 SQL（含前置块与 pe 统计观测）与账——渲染在 `element_batch`。
pub(crate) fn terminal_persist_batches(
    changes: &[PersistElementChange],
    retired: &[RetiredTypeRow],
    dbnum: i32,
    uda_keys: &UdaKeyMap,
) -> anyhow::Result<(
    Vec<String>,
    crate::store_ops::element_batch::ElementBatchReport,
)> {
    crate::store_ops::element_batch::render_transactions(
        changes,
        retired,
        dbnum,
        uda_keys,
        crate::store_ops::element_batch::WriteMode::Replace,
    )
}

/// Clear database-backed aios-core caches before any post-persist consumer
/// (model refresh, transform update, preview, etc.) can read stale values.
pub(crate) async fn invalidate_caches(refnos: impl IntoIterator<Item = &RefnoEnum>) -> usize {
    let refnos: Vec<RefnoEnum> = refnos.into_iter().copied().collect();
    if refnos.is_empty() {
        return 0;
    }
    clear_all_caches_batch(&refnos).await;
    refnos.len()
}

#[derive(Clone, Copy)]
pub struct WindowLanding<'a> {
    pub project: &'a str,
    pub dbnum: u32,
    pub db_type: &'a str,
    pub from_sesno: u32,
    pub target_sesno: u32,
    pub changes: &'a [PersistElementChange],
    pub retired: &'a [RetiredTypeRow],
    pub cata: Option<&'a CataDependencyRows>,
    pub reverse_index_statements: &'a [String],
    pub window_statements: &'a [String],
    pub cache_targets: &'a HashSet<RefnoEnum>,
}

impl<'a> WindowLanding<'a> {
    pub fn cata_rows(&self) -> Option<&'a CataDependencyRows> {
        self.cata
            .filter(|rows| rows.elements() > 0 || rows.manifest.missing > 0)
    }

    pub fn cache_refnos(&self) -> BTreeSet<RefnoEnum> {
        let mut refnos: BTreeSet<RefnoEnum> = self.cache_targets.iter().copied().collect();
        for change in self.changes {
            refnos.insert(RefnoEnum::from(change.refno));
            let element = match &change.state {
                PersistElementState::Add(element) | PersistElementState::Modified(element) => {
                    Some(element)
                }
                PersistElementState::Deleted { base } => base.as_ref(),
            };
            if let Some(element) = element.filter(|element| element.owner.0 != 0) {
                refnos.insert(RefnoEnum::from(element.owner));
            }
        }
        refnos
    }
}

/// 一条数据窗口落库的账（任务回执 / 日志）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LandingReport {
    pub sequence: u64,
    pub dbnum: u32,
    pub from_sesno: u32,
    pub target_sesno: u32,
    pub elements: usize,
    pub element_transactions: usize,
    pub cata_elements: usize,
    pub cata_transactions: usize,
    pub reverse_index_statements: usize,
    pub window_statements: usize,
    /// 落库后失效的进程内缓存键数（Task 名单 ∪ 本窗元素与属主）。
    pub cache_invalidations: usize,
    /// 层级索引随这一窗维护好了（ADR-114 D9）：尾事务凭它把索引的状态行写回到新水位。`None` = 这一窗没有随手维护
    /// （开工时索引没对齐、不是设计库、遇到维护不了的情形），索引留给任务收尾后的后台对账。
    pub tree_idx: Option<crate::store_ops::tree_idx::UpkeepReport>,
    pub warnings: Vec<String>,
}

/// 把一个数据窗口的内存产物落进 `db`。幂等：同一份产物重放收敛到同一终态。
/// `sequence` 只进回执（任务用目标会话号填），不参与任何判定。`option` 只在 CATA 依赖行触发前移
pub async fn land_increment_window(
    db: &Surreal<Any>,
    option: &DbOption,
    sequence: u64,
    window: &WindowLanding<'_>,
    watch_policy: &aios_increment::WatchPolicy,
) -> anyhow::Result<LandingReport> {
    let mut report = LandingReport {
        sequence,
        dbnum: window.dbnum,
        from_sesno: window.from_sesno,
        target_sesno: window.target_sesno,
        ..Default::default()
    };

    // 1. CATA 依赖块先于 DESI 块（plan 2026-09-06 §3 D6 (a)，与 `apply_one` 同序）。
    if let Some(rows) = window.cata_rows() {
        let cata = crate::model_domain::cata_dependency::persist_resolved_rows_on(
            db,
            option,
            window.project,
            rows,
            watch_policy,
        )
        .await
        .with_context(|| format!("land CATA dependency rows of dbnum {}", window.dbnum))?;
        report.cata_elements = cata.elements;
        report.cata_transactions = cata.transactions;
        report.warnings.extend(cata.warning(window.dbnum));
    }

    // 2. pe / ATT_ 主数据：与 `IncrementPipeline::persist_latest_main_data` 同一份渲染、同一个执行口。
    let changes = window.changes;
    let retired = window.retired;
    // 层级索引随窗口维护：第一笔 pe 落库之前记下变更元素此刻的行。开工时索引没对齐的窗口这里拿到 `None`。
    let index_upkeep = crate::store_ops::tree_idx::begin_window_on(
        db,
        window.dbnum,
        changes.iter().map(|change| change.refno),
    )
    .await;
    if !changes.is_empty() || !retired.is_empty() {
        let uda_keys = UdaKeyMap::load_on(db).await?;
        let (batches, elements) = terminal_persist_batches(
            changes,
            retired,
            window.dbnum as i32,
            &uda_keys,
        )?;
        for sql in &batches {
            crate::e3d_direct::pe_batch::execute_on(db, sql)
                .await
                .with_context(|| format!("land pe batch of dbnum {}", window.dbnum))?;
        }
        report.elements = elements.elements;
        report.element_transactions = elements.transactions;
        if let Some(notice) = elements.split_notice(window.dbnum) {
            println!("{notice}");
        }
        report
            .warnings
            .extend(uda_keys.misses_warning(window.dbnum));
        report.warnings.extend(elements.warning(window.dbnum));
    }
    // pe 行落定：按窗口前后的差别只改受影响的索引行。不成就不带回执，尾事务不写回索引的状态行。
    if let Some(upkeep) = index_upkeep {
        report.tree_idx = upkeep.finish_on(db).await;
    }

    // 3. `ref_rev`：与 `maintain_reverse_index` 同一个分块口径。
    for chunk in window.reverse_index_statements.chunks(500) {
        let sql = chunk.join("\n");
        db.query(&sql)
            .await
            .map_err(|error| {
                anyhow::anyhow!("land reverse index of dbnum {}: {error}", window.dbnum)
            })?
            .check()
            .map_err(|error| {
                anyhow::anyhow!(
                    "land reverse index statement of dbnum {}: {error}",
                    window.dbnum
                )
            })?;
    }
    report.reverse_index_statements = window.reverse_index_statements.len();

    // 4. 随窗语句（`datacenter_version` 状态 + anc 修复）：固定目标 UPDATE，按块包成事务。
    for (index, batch) in persist_transaction_batches(&window.window_statements, PERSIST_TX_CHUNK)
        .iter()
        .enumerate()
    {
        let mut response = db.query(batch).await.map_err(|error| {
            anyhow::anyhow!(
                "land window batch {index} of dbnum {}: {error}",
                window.dbnum
            )
        })?;
        // 不用 `.check()`：回滚掉的事务给出错语句之外的每一条都报一句笼统的「事务失败」，
        // `.check()` 只回下标最小的那一条，真正的原话（THROW / 类型错）就看不到了。
        let mut errors = response.take_errors().into_iter().collect::<Vec<_>>();
        if !errors.is_empty() {
            errors.sort_by_key(|(statement, _)| *statement);
            anyhow::bail!(
                "land window batch {index} of dbnum {} failed: {}",
                window.dbnum,
                errors
                    .into_iter()
                    .map(|(statement, error)| format!("statement {statement}: {error}"))
                    .collect::<Vec<_>>()
                    .join("; ")
            );
        }
    }
    report.window_statements = window.window_statements.len();

    // 5. 结构行落定之后再失效一遍进程内缓存。Task 在装产物之前已经失效过一次；落库期间读者
    report.cache_invalidations = invalidate_caches(&window.cache_refnos()).await;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::e3d_direct::e3d_collector::RetiredTypeRow;
    use aios_e3d_record::ele_data::EleData;
    use crate::e3d_direct::ele_ops::{PersistElementChange, PersistElementState};
    use crate::runtime_exec::table_parity::{
        apply_all, changed_data_tables, fresh_mem_db, init_schema_on, snapshot_data_tables,
    };
    use aios_core::{NamedAttrValue, RefU64, RefU64Vec, RefnoEnum};

    const DBNUM: u32 = 7982;
    const BASE_SESNO: u32 = 41;
    const END_SESNO: u32 = 43;

    fn refu(n: u64) -> RefU64 {
        RefU64((4000000002u64 << 32) | n)
    }

    fn pe(refno: RefU64) -> String {
        RefnoEnum::from(refno).to_pe_key()
    }

    fn element(refno: RefU64, owner: RefU64, noun: &str, name: &str) -> EleData {
        let mut ele = EleData::default();
        ele.refno = refno;
        ele.owner = owner;
        ele.noun = aios_core::tool::db_tool::db1_hash(noun);
        ele.name = name.into();
        let map = &mut ele.whole_attmap.attmap.map;
        map.insert("REFNO".into(), NamedAttrValue::RefU64Type(refno));
        map.insert("OWNER".into(), NamedAttrValue::RefU64Type(owner));
        map.insert("TYPE".into(), NamedAttrValue::StringType(noun.into()));
        map.insert("NAME".into(), NamedAttrValue::StringType(name.into()));
        map.insert("DBNUM".into(), NamedAttrValue::IntegerType(DBNUM as i32));
        map.insert(
            "POS".into(),
            NamedAttrValue::Vec3Type(glam::Vec3::new(1.0, 2.5, -3.0)),
        );
        ele
    }

    /// 窗口前的世界：SITE 下一个 EQUI，EQUI 下一个将被删的 BOX 与一个将复用 refno 的 NOZZ。
    fn base_statements() -> Vec<String> {
        let (site, equi, gone, reused) = (refu(1), refu(2), refu(3), refu(4));
        vec![
            format!(
                "UPSERT {} CONTENT {{ noun: 'SITE', deleted: false, refno: SITE:⟨{site}⟩, dbnum: {DBNUM} }};",
                pe(site)
            ),
            format!("UPSERT SITE:⟨{site}⟩ CONTENT {{ TYPE: 'SITE', NAME: '/SD-SITE' }};"),
            format!(
                "UPSERT {} CONTENT {{ noun: 'EQUI', deleted: false, owner: {}, refno: EQUI:⟨{equi}⟩, dbnum: {DBNUM} }};",
                pe(equi),
                pe(site)
            ),
            format!("UPSERT EQUI:⟨{equi}⟩ CONTENT {{ TYPE: 'EQUI', NAME: '/SD-EQUI' }};"),
            format!(
                "UPSERT {} CONTENT {{ noun: 'BOX', deleted: false, owner: {}, refno: BOX:⟨{gone}⟩, dbnum: {DBNUM} }};",
                pe(gone),
                pe(equi)
            ),
            format!("UPSERT BOX:⟨{gone}⟩ CONTENT {{ TYPE: 'BOX', NAME: '/SD-GONE' }};"),
            format!(
                "UPSERT {} CONTENT {{ noun: 'NOZZ', deleted: false, owner: {}, refno: NOZZ:⟨{reused}⟩, dbnum: {DBNUM} }};",
                pe(reused),
                pe(equi)
            ),
            format!("UPSERT NOZZ:⟨{reused}⟩ CONTENT {{ TYPE: 'NOZZ', NAME: '/SD-OLD-NOZZ' }};"),
            format!(
                "UPSERT dbnum_watermark:{DBNUM} SET dbnum = {DBNUM}, applied_sesno = {BASE_SESNO};"
            ),
        ]
    }

    /// 合成窗口终态：新增 BOX、改 EQUI 的 NAME 并挂上新成员、软删 `gone`、以 BOX 重建 `reused`。
    fn window_changes() -> (Vec<PersistElementChange>, Vec<RetiredTypeRow>) {
        let (site, equi, gone, reused, new_box) = (refu(1), refu(2), refu(3), refu(4), refu(5));
        let mut equi_now = element(equi, site, "EQUI", "/SD-EQUI-2");
        equi_now.children = RefU64Vec(vec![reused, new_box]);
        let changes = vec![
            PersistElementChange {
                refno: new_box,
                sesno: 42,
                state: PersistElementState::Add(element(new_box, equi, "BOX", "/SD-NEW-BOX")),
            },
            PersistElementChange { refno: equi, sesno: END_SESNO, state: PersistElementState::Modified(equi_now), },
            PersistElementChange {
                refno: gone,
                sesno: END_SESNO,
                state: PersistElementState::Deleted {
                    base: Some(element(gone, equi, "BOX", "/SD-GONE")),
                },
            },
            PersistElementChange {
                refno: reused,
                sesno: END_SESNO,
                state: PersistElementState::Add(element(reused, equi, "BOX", "/SD-REUSED-BOX")),
            },
        ];
        let retired = vec![RetiredTypeRow {
            refno: reused,
            old_noun: "NOZZ".into(),
            new_noun: "BOX".into(),
        }];
        (changes, retired)
    }

    fn side_statements() -> (Vec<String>, Vec<String>) {
        let (equi, new_box) = (refu(2), refu(5));
        (
            vec![format!(
                "UPSERT ref_rev_probe:⟨{new_box}⟩ SET referrer = {}, referenced = {};",
                pe(new_box),
                pe(equi)
            )],
            vec![
                format!(
                    "UPSERT datacenter_probe:⟨{equi}⟩ SET status = 'Modify', sesno = {END_SESNO}"
                ),
                format!("UPSERT anc_probe:⟨{new_box}⟩ SET anc = [{}]", pe(equi)),
            ],
        )
    }

    #[derive(Clone)]
    struct OwnedWindow {
        project: String,
        dbnum: u32,
        db_type: String,
        from_sesno: u32,
        target_sesno: u32,
        changes: Vec<PersistElementChange>,
        retired: Vec<RetiredTypeRow>,
        reverse_index_statements: Vec<String>,
        window_statements: Vec<String>,
        cache_targets: HashSet<RefnoEnum>,
    }

    impl OwnedWindow {
        fn as_landing(&self) -> WindowLanding<'_> {
            WindowLanding {
                project: &self.project,
                dbnum: self.dbnum,
                db_type: &self.db_type,
                from_sesno: self.from_sesno,
                target_sesno: self.target_sesno,
                changes: &self.changes,
                retired: &self.retired,
                cata: None,
                reverse_index_statements: &self.reverse_index_statements,
                window_statements: &self.window_statements,
                cache_targets: &self.cache_targets,
            }
        }
    }

    fn artifact() -> OwnedWindow {
        let (changes, retired) = window_changes();
        let (reverse_index_statements, window_statements) = side_statements();
        OwnedWindow {
            project: "SD".into(),
            dbnum: DBNUM,
            db_type: "DESI".into(),
            from_sesno: BASE_SESNO,
            target_sesno: END_SESNO,
            changes,
            retired,
            reverse_index_statements,
            window_statements,
            cache_targets: HashSet::new(),
        }
    }

    async fn prepared_db(name: &str) -> Surreal<Any> {
        let db = fresh_mem_db("sink_parity", name).await.expect("mem db");
        init_schema_on(&db).await.expect("schema");
        apply_all(&db, &base_statements())
            .await
            .expect("base world");
        db
    }

    #[tokio::test]
    async fn landing_the_window_product_equals_the_segment_by_segment_direct_write() {
        let direct = prepared_db("direct").await;
        let (changes, retired) = window_changes();
        let (batches, _) = terminal_persist_batches(&changes, &retired, DBNUM as i32, &UdaKeyMap::empty())
        .expect("render");
        for sql in &batches {
            crate::e3d_direct::pe_batch::execute_on(&direct, sql)
                .await
                .expect("direct pe batch");
        }
        let (reverse_index, window_statements) = side_statements();
        apply_all(&direct, &reverse_index)
            .await
            .expect("direct ref_rev");
        apply_all(&direct, &window_statements)
            .await
            .expect("direct window statements");

        let via_landing = prepared_db("landing").await;
        let option = DbOption::default();
        let window = artifact();
        let landing = land_increment_window(
            &via_landing,
            &option,
            u64::from(END_SESNO),
            &window.as_landing(),
            &aios_increment::WatchPolicy::unrestricted(),
        )
        .await
        .expect("landing");
        assert_eq!(
            (landing.sequence, landing.dbnum),
            (u64::from(END_SESNO), DBNUM)
        );
        assert_eq!((landing.from_sesno, landing.target_sesno), (BASE_SESNO, END_SESNO));
        assert_eq!(landing.elements, 4, "四条终态");
        assert_eq!(landing.reverse_index_statements, 1);
        assert_eq!(landing.window_statements, 2);

        let expected = snapshot_data_tables(&direct)
            .await
            .expect("direct snapshot");
        let actual = snapshot_data_tables(&via_landing)
            .await
            .expect("landing snapshot");
        assert_eq!(actual, expected, "窗口产物落出来的数据面必须与逐段直写逐表相等");
    }

    async fn room_member_epoch(db: &Surreal<Any>) -> u64 {
        let mut response = db
            .query("SELECT VALUE `value` FROM ONLY room_member_epoch:current;")
            .await
            .expect("读取房间归属版本")
            .check()
            .expect("查询房间归属版本");
        response
            .take::<Option<u64>>(0)
            .expect("解析房间归属版本")
            .expect("已提交的窗口应有房间归属版本")
    }

    #[tokio::test]
    async fn landing_the_same_window_twice_converges() {
        let db = prepared_db("twice").await;
        let option = DbOption::default();
        let window = artifact();
        let first = land_increment_window(
            &db,
            &option,
            1,
            &window.as_landing(),
            &aios_increment::WatchPolicy::unrestricted(),
        )
        .await
        .expect("first");
        let first_epoch = room_member_epoch(&db).await;
        assert!(first.element_transactions > 0);
        assert_eq!(first_epoch, first.element_transactions as u64);
        let once = snapshot_data_tables(&db).await.expect("snapshot");
        let second = land_increment_window(
            &db,
            &option,
            1,
            &window.as_landing(),
            &aios_increment::WatchPolicy::unrestricted(),
        )
        .await
        .expect("second");
        let twice = snapshot_data_tables(&db).await.expect("snapshot");
        assert_eq!(twice, once);
        assert_eq!(second.element_transactions, first.element_transactions);
        assert_eq!(
            room_member_epoch(&db).await,
            first_epoch + second.element_transactions as u64,
            "业务行重放应收敛，房间归属版本仍应逐事务递增"
        );
    }

    #[tokio::test]
    async fn a_failing_statement_errors_out_and_a_replay_converges() {
        let db = prepared_db("failing").await;
        let option = DbOption::default();
        // 随窗语句的目标表在生产里都是启动时 DEFINE 好的；`mem://` 上让一张**在被回滚的事务里
        let probe_tables =
            "DEFINE TABLE datacenter_probe SCHEMALESS; DEFINE TABLE anc_probe SCHEMALESS;";
        db.query(probe_tables)
            .await
            .expect("define")
            .check()
            .expect("define probe tables");
        let mut broken = artifact();
        broken
            .window_statements
            .push("THROW 'landing test: forced failure'".into());
        let error = land_increment_window(
            &db,
            &option,
            u64::from(END_SESNO),
            &broken.as_landing(),
            &aios_increment::WatchPolicy::unrestricted(),
        )
        .await
        .expect_err("must fail");
        assert!(
            format!("{error:#}").contains("forced failure"),
            "错误要带出 THROW 原话: {error:#}"
        );

        let good = artifact();
        land_increment_window(
            &db,
            &option,
            u64::from(END_SESNO),
            &good.as_landing(),
            &aios_increment::WatchPolicy::unrestricted(),
        )
        .await
        .expect("replay of the good window");
        let replayed = snapshot_data_tables(&db).await.expect("snapshot");
        let clean = prepared_db("failing_clean").await;
        clean
            .query(probe_tables)
            .await
            .expect("define")
            .check()
            .expect("define probe tables");
        land_increment_window(
            &clean,
            &option,
            u64::from(END_SESNO),
            &good.as_landing(),
            &aios_increment::WatchPolicy::unrestricted(),
        )
        .await
        .expect("clean landing");
        let once = snapshot_data_tables(&clean).await.expect("snapshot");
        let changed = changed_data_tables(&once, &replayed);
        assert!(
            changed.is_empty(),
            "失败后重放与一次成功终态相同；不同的表 {changed:?}：一次成功 {:?} / 重放 {:?}",
            changed
                .iter()
                .map(|table| once.get(table))
                .collect::<Vec<_>>(),
            changed
                .iter()
                .map(|table| replayed.get(table))
                .collect::<Vec<_>>()
        );
    }
    const DESIGN: u32 = 7997;

    /// 7997 第一个 extent 上的元素：库号由 refno 按位解得出来，层级索引只认这样的。
    fn design_refno(ref1: u32) -> RefU64 {
        RefU64::from_two_nums(DESIGN | (1 << 13), ref1)
    }

    /// 层级索引那两条测试共用的库和窗口。窗口前：WORL → SITE → EQUI → { BOX, PIPE → BRAN }，索引建好了、对齐着，
    /// 任务已经开工（索引对到的水位抄在标记行上，状态行作废）。窗口里：EQUI 底下新增一个 BOX、EQUI 改名、
    /// 原来的 BOX 删掉、PIPE 连同底下没变的 BRAN 从 EQUI 底下挪到 SITE 底下。
    async fn design_window(label: &str) -> (Surreal<Any>, OwnedWindow) {
        use crate::store_ops::tree_idx::{self, Reconciled};
        use crate::store_ops::write_state;
use aios_increment::write_state::WriteIntent;

        let (world, site, equi) = (design_refno(0), design_refno(1), design_refno(2));
        let (gone, pipe, bran, new_box) = (design_refno(3), design_refno(4), design_refno(5), design_refno(6));
        let design = |refno: RefU64, owner: RefU64, noun: &str, name: &str| {
            let mut ele = element(refno, owner, noun, name);
            ele.whole_attmap
                .attmap
                .map
                .insert("DBNUM".into(), NamedAttrValue::IntegerType(DESIGN as i32));
            ele
        };
        let before = |refno: RefU64, owner: Option<RefU64>, noun: &str| {
            format!(
                "UPSERT {} CONTENT {{ noun: '{noun}', deleted: false, owner: {}, \
                 refno: {noun}:⟨{refno}⟩, dbnum: {DESIGN}, sesno: {BASE_SESNO} }};",
                pe(refno),
                owner.map_or_else(|| "NONE".to_owned(), pe),
            )
        };

        let db = fresh_mem_db("sink_parity", label).await.expect("mem db");
        init_schema_on(&db).await.expect("schema");
        apply_all(
            &db,
            &[
                before(world, None, "WORL"),
                before(site, Some(world), "SITE"),
                before(equi, Some(site), "EQUI"),
                before(gone, Some(equi), "BOX"),
                before(pipe, Some(equi), "PIPE"),
                before(bran, Some(pipe), "BRAN"),
                format!(
                    "UPSERT dbnum_watermark:{DESIGN} SET dbnum = {DESIGN}, db_type = 'DESI', \
                     applied_sesno = {BASE_SESNO}, sesno = {BASE_SESNO};"
                ),
            ],
        )
        .await
        .expect("base world");
        assert!(matches!(
            tree_idx::reconcile_dbnum_on(&db, DESIGN).await.unwrap(),
            Reconciled::Done(_)
        ));
        assert!(tree_idx::ready_on(&db, DESIGN).await.unwrap());
        apply_all(
            &db,
            &[aios_increment::write_state::render_mark_writing(
                DESIGN,
                BASE_SESNO as i32,
                END_SESNO as i32,
                WriteIntent::ApplyWindow,
            )],
        )
        .await
        .expect("mark writing");
        assert!(
            !tree_idx::ready_on(&db, DESIGN).await.unwrap(),
            "任务开工，索引的状态行作废"
        );
        let mut site_now = design(site, world, "SITE", "/TI-SITE");
        site_now.children = RefU64Vec(vec![equi, pipe]);
        let mut equi_now = design(equi, site, "EQUI", "/TI-EQUI-2");
        equi_now.children = RefU64Vec(vec![new_box]);
        let mut pipe_now = design(pipe, site, "PIPE", "/TI-PIPE");
        pipe_now.children = RefU64Vec(vec![bran]);
        let changes = vec![
            PersistElementChange {
                refno: new_box,
                sesno: 42,
                state: PersistElementState::Add(design(new_box, equi, "BOX", "/TI-NEW-BOX")),
            },
            PersistElementChange { refno: site, sesno: END_SESNO, state: PersistElementState::Modified(site_now), },
            PersistElementChange { refno: equi, sesno: END_SESNO, state: PersistElementState::Modified(equi_now), },
            PersistElementChange {
                refno: gone,
                sesno: END_SESNO,
                state: PersistElementState::Deleted {
                    base: Some(design(gone, equi, "BOX", "/TI-GONE")),
                },
            },
            PersistElementChange { refno: pipe, sesno: END_SESNO, state: PersistElementState::Modified(pipe_now), },
        ];
        let window = OwnedWindow {
            project: "SD".into(),
            dbnum: DESIGN,
            db_type: "DESI".into(),
            from_sesno: BASE_SESNO,
            target_sesno: END_SESNO,
            changes,
            retired: Vec::new(),
            reverse_index_statements: Vec::new(),
            window_statements: Vec::new(),
            cache_targets: HashSet::new(),
        };
        (db, window)
    }

    async fn design_tail(db: &Surreal<Any>, tree_index_rows: Option<u64>) {
        crate::model_domain::increment_tail::finalize_attempt(
            db,
            DESIGN,
            END_SESNO as i32,
            None,
            &crate::model_domain::model_update_plan::ModelUpdatePlan::default(),
            &[],
            tree_index_rows,
        )
        .await
        .expect("tail");
    }

    async fn design_task_end(db: &Surreal<Any>) {
        apply_all(
            db,
            &[aios_increment::write_state::render_mark_finished(
                DESIGN,
            )],
        )
        .await
        .expect("task end");
    }

    async fn close_design_task(db: &Surreal<Any>, tree_index_rows: Option<u64>) {
        design_tail(db, tree_index_rows).await;
        design_task_end(db).await;
    }

    async fn assert_design_index_in_step(db: &Surreal<Any>) {
        use crate::store_ops::tree_idx;
        assert!(tree_idx::ready_on(db, DESIGN).await.unwrap());
        let parity = tree_idx::check_dbnum_on(db, DESIGN).await.unwrap();
        assert_eq!(
            (parity.expected_rows, parity.missing, parity.extra),
            (6, 0, 0),
            "缺 {:?}，多 {:?}",
            parity.missing_sample,
            parity.extra_sample
        );
        assert_eq!(
            parity.state,
            Some(tree_idx::IndexState { sesno: END_SESNO as i32, rows: 6 })
        );
        let under_site = tree_idx::subtree_on(db, design_refno(1))
            .await
            .unwrap().expect("走索引").into_iter().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(under_site, [1, 2, 6, 4, 5].into_iter().map(design_refno).collect::<std::collections::BTreeSet<_>>());
    }

    #[tokio::test]
    async fn landing_a_window_keeps_the_tree_index_in_step() {
        use crate::store_ops::tree_idx;
        let (db, window) = design_window("tree_index").await;
        let landing = land_increment_window(
            &db,
            &DbOption::default(),
            u64::from(END_SESNO),
            &window.as_landing(),
            &aios_increment::WatchPolicy::unrestricted(),
        )
        .await
        .expect("landing");
        let kept = landing.tree_idx.expect("开工时索引对齐着，随窗口维护");
        assert_eq!(
            (kept.changed, kept.written, kept.removed, kept.moved, kept.rows),
            (5, 3, 3, 1, 6),
            "写：新增的 BOX、新位置上的 PIPE 和 BRAN；删：删掉的 BOX、旧位置上的 PIPE 和 BRAN"
        );
        assert!(
            !tree_idx::ready_on(&db, DESIGN).await.unwrap(),
            "水位还没推进，状态行还没写回"
        );
        close_design_task(&db, Some(kept.rows)).await;
        assert_design_index_in_step(&db).await;
    }

    #[tokio::test]
    async fn a_window_that_fails_half_way_leaves_the_tree_index_to_the_full_reconcile() {
        use crate::store_ops::tree_idx::{self, Reconciled};
        use crate::store_ops::write_state;
use aios_increment::write_state::WriteIntent;
        let (db, window) = design_window("tree_index_failing").await;
        let mut broken = window.clone();
        broken
            .window_statements
            .push("THROW 'landing test: forced failure'".into());
        land_increment_window(
            &db,
            &DbOption::default(),
            u64::from(END_SESNO),
            &broken.as_landing(),
            &aios_increment::WatchPolicy::unrestricted(),
        )
        .await
        .expect_err("must fail");
        apply_all(
            &db,
            &[
                aios_increment::write_state::render_mark_finished(DESIGN),
                aios_increment::write_state::render_mark_writing(
                    DESIGN,
                    BASE_SESNO as i32,
                    END_SESNO as i32,
                    WriteIntent::ApplyWindow,
                ),
            ],
        )
        .await
        .expect("retry opens");
        let landing = land_increment_window(
            &db,
            &DbOption::default(),
            u64::from(END_SESNO),
            &window.as_landing(),
            &aios_increment::WatchPolicy::unrestricted(),
        )
        .await
        .expect("replay");
        assert_eq!(landing.tree_idx, None, "重来的那一次不随手维护");
        close_design_task(&db, None).await;
        assert!(
            !tree_idx::ready_on(&db, DESIGN).await.unwrap(),
            "状态行没有写回，索引不能用"
        );
        assert!(matches!(
            tree_idx::reconcile_dbnum_on(&db, DESIGN).await.unwrap(),
            Reconciled::Done(_)
        ));
        assert_design_index_in_step(&db).await;
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Stop {
        Opened,
        Noted,
        HalfLanded,
        Landed,
        Indexed,
        Tailed,
    }

    async fn run_design_window_until(
        db: &Surreal<Any>,
        window: &WindowLanding<'_>,
        stop: Stop,
    ) {
        use crate::store_ops::tree_idx;
        if stop == Stop::Opened {
            return;
        }
        if stop == Stop::Tailed {
            let landing = land_increment_window(
                db,
                &DbOption::default(),
                u64::from(END_SESNO),
                window,
                &aios_increment::WatchPolicy::unrestricted(),
            )
            .await
            .expect("landing");
            let kept = landing.tree_idx.expect("开工时索引对齐着，随窗口维护");
            design_tail(db, Some(kept.rows)).await;
            return;
        }
        let changes = window.changes;
        let upkeep =
            tree_idx::begin_window_on(db, DESIGN, changes.iter().map(|change| change.refno))
                .await
                .expect("开工时索引对齐着，随窗口维护");
        if stop == Stop::Noted {
            return;
        }
        let uda_keys = UdaKeyMap::load_on(db).await.expect("uda keys");
        let (batches, _) = crate::store_ops::element_batch::render_transactions_with_limits(
            changes,
            window.retired,
            DESIGN as i32,
            &uda_keys,
            crate::store_ops::element_batch::WriteMode::Replace,
            aios_increment::tx_limits::DataTxLimits { elements: 1,..Default::default() },
        )
        .expect("batches");
        assert!(batches.len() >= 1 + changes.len(), "前置块之外每个元素自成一笔：{}", batches.len());
        let landed = if stop == Stop::HalfLanded {
            batches.len() / 2
        } else {
            batches.len()
        };
        for sql in &batches[..landed] {
            crate::e3d_direct::pe_batch::execute_on(db, sql)
                .await
                .expect("pe batch");
        }
        if stop == Stop::Indexed {
            upkeep.finish_on(db).await.expect("索引随窗口改好");
        }
    }

    /// 那组现成的崩溃点对拍（`direct_window_replay_parity`）直接执行渲染好的事务，不经过窗口落库口，
    #[tokio::test]
    async fn a_window_stopped_anywhere_never_leaves_a_stale_index_in_use() {
        use crate::runtime_exec::fast_delete::rollback_to_watermark_on;
        use crate::store_ops::tree_idx::{self, Reconciled};
        use crate::store_ops::write_state;
use aios_increment::write_state::WriteIntent;

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Retry {
            AsIs,
            RolledBack,
            RolledBackAndReconciled,
        }

        async fn never_stale(db: &Surreal<Any>, context: &str) {
            if !tree_idx::ready_on(db, DESIGN).await.unwrap() {
                return;
            }
            let parity = tree_idx::check_dbnum_on(db, DESIGN).await.unwrap();
            assert_eq!(
                (parity.missing, parity.extra),
                (0, 0),
                "{context}：索引标着能用，却和 pe 行对不上。缺 {:?}，多 {:?}",
                parity.missing_sample,
                parity.extra_sample
            );
        }
        for stop in [
            Stop::Opened,
            Stop::Noted,
            Stop::HalfLanded,
            Stop::Landed,
            Stop::Indexed,
            Stop::Tailed,
        ] {
            for retry in [
                Retry::AsIs,
                Retry::RolledBack,
                Retry::RolledBackAndReconciled,
            ] {
                if stop == Stop::Tailed && retry == Retry::AsIs {
                    continue;
                }
                let context = format!("{stop:?} / {retry:?}");
                let (db, window) =
                    design_window(&format!("tree_index_stop_{stop:?}_{retry:?}")).await;
                run_design_window_until(&db, &window.as_landing(), stop).await;
                never_stale(&db, &format!("{context}：停下之后")).await;

                if retry != Retry::AsIs {
                    let report = rollback_to_watermark_on(
                        &db,
                        DESIGN,
                        BASE_SESNO as i32,
                        WriteIntent::ApplyWindow,
                    )
                    .await
                    .expect("rollback to watermark");
                    assert!(!report.wiped, "{context}");
                    never_stale(&db, &format!("{context}：退回之后")).await;
                    if retry == Retry::RolledBackAndReconciled {
                        assert!(
                            matches!(
                                tree_idx::reconcile_dbnum_on(&db, DESIGN).await.unwrap(),
                                Reconciled::Done(_)
                            ),
                            "{context}：退回之后后台对账"
                        );
                        never_stale(&db, &format!("{context}：退回、对账之后")).await;
                    }
                    apply_all(
                        &db,
                        &[aios_increment::write_state::render_mark_writing(
                            DESIGN,
                            BASE_SESNO as i32,
                            END_SESNO as i32,
                            WriteIntent::ApplyWindow,
                        )],
                    )
                    .await
                    .expect("reopen");
                }
                let landing = land_increment_window(
                    &db,
                    &DbOption::default(),
                    u64::from(END_SESNO),
                    &window.as_landing(),
                    &aios_increment::WatchPolicy::unrestricted(),
                )
                .await
                .unwrap_or_else(|error| panic!("{context}：重来的落库失败 {error:#}"));
                never_stale(&db, &format!("{context}：重来的落库之后")).await;
                design_tail(&db, landing.tree_idx.as_ref().map(|kept| kept.rows)).await;
                never_stale(&db, &format!("{context}：尾事务之后")).await;
                design_task_end(&db).await;
                never_stale(&db, &format!("{context}：任务收尾之后")).await;

                let kept = match (stop, retry) {
                    (Stop::Opened, Retry::AsIs) => true,
                    (_, Retry::AsIs | Retry::RolledBack) => false,
                    (_, Retry::RolledBackAndReconciled) => true,
                };
                assert_eq!(landing.tree_idx.is_some(), kept, "{context}");
                assert_eq!(
                    tree_idx::ready_on(&db, DESIGN).await.unwrap(),
                    kept,
                    "{context}：随手维护了的任务一收尾就能用，没有的要等对账"
                );
                if !kept {
                    assert!(
                        matches!(
                            tree_idx::reconcile_dbnum_on(&db, DESIGN).await.unwrap(),
                            Reconciled::Done(_)
                        ),
                        "{context}：收尾之后后台对账"
                    );
                }
                assert_design_index_in_step(&db).await;
            }
        }
    }
}
