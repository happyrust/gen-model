//! 数据窗口结构行的**同步**落库入口（ADR-071 D1 / D11）：`IncrementPipeline::apply_one` 把本窗
//! 的 pe / ATT_ / CATA 依赖行 / `ref_rev` / 随窗语句装成内存里的 [`IncrementWindowArtifact`]，
//! 随即在这里落成 SurrealDB 里的结构行，然后才走尾事务前移水位——行先落、水位最后。
//!
//! 写的是 Plant UI 与料表读的那几张表：`pe` / `<NOUN>` / `ATT_*` / `pe_owner`、CATA 依赖行、
//! `ref_rev`、`datacenter_version` 状态。渲染器与基线 / 老直写路**同一份**
//! （`IncrementPipeline::terminal_persist_batches` / `cata_dependency::persist_resolved_rows_on`）。
//! 水位与凭证不在这里——它们由任务的尾事务写（ADR-071 D4），这里一行水位都不碰。
//!
//! 顺序：CATA 依赖 → pe / ATT_（Replace，先删后插）→ `ref_rev` → 随窗语句 → 按产物名单失效缓存。
//! pe / ATT_ 那一步的前后各夹着层级索引（`tree_idx`）的一步：落之前记下变更元素窗口前的行，落完按前后的差别
//! 只改受影响的索引行（ADR-114 D9）。索引这一步不成不拦窗口，只是回执里没有 `tree_idx`，尾事务不写回它的状态行。
//! 每一步都是幂等的固定目标写：中途失败时任务返回错误、水位不动、attempt 记录保留，下一次
//! 同一固定区间整窗重放即收敛（`landing_the_same_window_twice_converges`）。任务与库之间没有
//! journal、lane 或 ACK（共识 d-285 / d-288 作废了 (a) 的异步账本）。
//!
//! 回执 warnings（UDA 键缺失、墓碑退化、CATA 闭包缺失）随 [`LandingReport`] 回给任务，进任务回执。
//!
//! 住址：2026-09-10（ADR-071 S7）从 `model_publish_queue/{structured_data_sink,increment_window_artifact}.rs`
//! 搬到这里——它们是去账本之后的**生产路**，只是还住在叫「发布队列 / sink / artifact」的目录里；
//! 名字与行为不变，产物在 [`artifact`]，落库口在本文件。

pub mod artifact;

use aios_core::options::DbOption;
use anyhow::{Context, ensure};
use serde::Serialize;
use surrealdb::{Surreal, engine::any::Any};

use crate::data_interface::ele_ops::UdaKeyMap;
use crate::data_interface::increment_pipeline::{
    IncrementPipeline, PERSIST_TX_CHUNK, persist_transaction_batches,
};
pub use artifact::IncrementWindowArtifact;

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
    pub tree_idx: Option<crate::data_interface::tree_idx::UpkeepReport>,
    pub warnings: Vec<String>,
}

/// 把一个数据窗口的内存产物落进 `db`。幂等：同一份产物重放收敛到同一终态。
/// `sequence` 只进回执（任务用目标会话号填），不参与任何判定。`option` 只在 CATA 依赖行触发前移
/// 刷新时用来解析目录根。
pub async fn land_increment_window(
    db: &Surreal<Any>,
    option: &DbOption,
    sequence: u64,
    window: &IncrementWindowArtifact,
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
        let cata = crate::data_interface::cata_dependency::persist_resolved_rows_on(
            db,
            option,
            &window.project,
            &rows,
        )
        .await
        .with_context(|| format!("land CATA dependency rows of dbnum {}", window.dbnum))?;
        report.cata_elements = cata.elements;
        report.cata_transactions = cata.transactions;
        report.warnings.extend(cata.warning(window.dbnum));
    }

    // 2. pe / ATT_ 主数据：与 `IncrementPipeline::persist_latest_main_data` 同一份渲染、同一个执行口。
    let changes = window.persist_changes();
    let retired = window.retired_rows();
    // 层级索引随窗口维护：第一笔 pe 落库之前记下变更元素此刻的行。开工时索引没对齐的窗口这里拿到 `None`。
    let index_upkeep = crate::data_interface::tree_idx::begin_window_on(
        db,
        window.dbnum,
        changes.iter().map(|change| change.refno),
    )
    .await;
    if !changes.is_empty() || !retired.is_empty() {
        let uda_keys = UdaKeyMap::load_on(db).await?;
        let (batches, elements) = IncrementPipeline::terminal_persist_batches(
            &changes,
            &retired,
            window.dbnum as i32,
            &uda_keys,
        )?;
        for sql in &batches {
            crate::data_interface::pe_batch::execute_on(db, sql)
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
    //    拿到的是库里的旧行，会把缓存填回 S⁻；此刻不清，那一格就永久陈旧（直到下一窗又碰同一
    //    元素）。名单随产物来，见 `IncrementWindowArtifact::cache_refnos`。
    report.cache_invalidations = IncrementPipeline::invalidate_caches(&window.cache_refnos()).await;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_interface::e3d_collector::RetiredTypeRow;
    use crate::data_interface::ele_data::EleData;
    use crate::data_interface::ele_ops::{PersistElementChange, PersistElementState};
    use crate::data_interface::table_parity::{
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
            PersistElementChange {
                refno: equi,
                sesno: END_SESNO,
                state: PersistElementState::Modified(equi_now),
            },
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
            // 随窗语句照生产形态不带分号：`wrap_in_transaction` 会补。
            vec![
                format!(
                    "UPSERT datacenter_probe:⟨{equi}⟩ SET status = 'Modify', sesno = {END_SESNO}"
                ),
                format!("UPSERT anc_probe:⟨{new_box}⟩ SET anc = [{}]", pe(equi)),
            ],
        )
    }

    fn artifact() -> IncrementWindowArtifact {
        let (changes, retired) = window_changes();
        let (reverse_index, window_statements) = side_statements();
        IncrementWindowArtifact::from_window(
            "SD",
            DBNUM,
            "DESI",
            BASE_SESNO,
            END_SESNO,
            &changes,
            &retired,
            None,
            reverse_index,
            window_statements,
            [],
        )
    }

    async fn prepared_db(name: &str) -> Surreal<Any> {
        let db = fresh_mem_db("sink_parity", name).await.expect("mem db");
        init_schema_on(&db).await.expect("schema");
        apply_all(&db, &base_statements())
            .await
            .expect("base world");
        db
    }

    /// 逐段直写（`terminal_persist_batches` + ref_rev + 随窗语句，基线与老 Task 路的写法）与
    /// 窗口产物一次落库（`land_increment_window`）落出来的数据面逐表相等——渲染器是同一份，
    /// 落库入口换了形状不能换结果。
    #[tokio::test]
    async fn landing_the_window_product_equals_the_segment_by_segment_direct_write() {
        let direct = prepared_db("direct").await;
        let (changes, retired) = window_changes();
        let (batches, _) = IncrementPipeline::terminal_persist_batches(
            &changes,
            &retired,
            DBNUM as i32,
            &UdaKeyMap::empty(),
        )
        .expect("render");
        for sql in &batches {
            crate::data_interface::pe_batch::execute_on(&direct, sql)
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
        let landing =
            land_increment_window(&via_landing, &option, u64::from(END_SESNO), &artifact())
                .await
                .expect("landing");
        assert_eq!(
            (landing.sequence, landing.dbnum),
            (u64::from(END_SESNO), DBNUM)
        );
        assert_eq!(
            (landing.from_sesno, landing.target_sesno),
            (BASE_SESNO, END_SESNO)
        );
        assert_eq!(landing.elements, 4, "四条终态");
        assert_eq!(landing.reverse_index_statements, 1);
        assert_eq!(landing.window_statements, 2);

        let expected = snapshot_data_tables(&direct)
            .await
            .expect("direct snapshot");
        let actual = snapshot_data_tables(&via_landing)
            .await
            .expect("landing snapshot");
        assert_eq!(
            actual, expected,
            "窗口产物落出来的数据面必须与逐段直写逐表相等"
        );
    }

    /// 同一份工件再落一遍，终态不变：这是「中途失败 → 整条重放」能收敛的前提。
    #[tokio::test]
    async fn landing_the_same_window_twice_converges() {
        let db = prepared_db("twice").await;
        let option = DbOption::default();
        let window = artifact();
        land_increment_window(&db, &option, 1, &window)
            .await
            .expect("first");
        let once = snapshot_data_tables(&db).await.expect("snapshot");
        land_increment_window(&db, &option, 1, &window)
            .await
            .expect("second");
        let twice = snapshot_data_tables(&db).await.expect("snapshot");
        assert_eq!(twice, once);
    }

    /// 随窗语句里有一句坏的：落库返回错误（任务据此不走尾事务、水位不动），pe 那一段已经落了
    /// 也没关系——同一固定区间重放一次，Replace 收敛到与一次成功相同的终态。
    #[tokio::test]
    async fn a_failing_statement_errors_out_and_a_replay_converges() {
        let db = prepared_db("failing").await;
        let option = DbOption::default();
        // 随窗语句的目标表在生产里都是启动时 DEFINE 好的；`mem://` 上让一张**在被回滚的事务里
        // 首次隐式定义**的表再被写，写会静默落空（fork 2.1 的怪癖，与本模块无关），所以两边都
        // 先把探针表定义出来，让比对只看落库逻辑。
        let probe_tables =
            "DEFINE TABLE datacenter_probe SCHEMALESS; DEFINE TABLE anc_probe SCHEMALESS;";
        db.query(probe_tables)
            .await
            .expect("define")
            .check()
            .expect("define probe tables");
        let mut broken = artifact();
        // 注意 `THIS IS NOT SURQL` 反而是合法的 SurrealQL（裸表达式语句），要用 THROW 才真失败。
        broken
            .window_statements
            .push("THROW 'landing test: forced failure'".into());
        let error = land_increment_window(&db, &option, u64::from(END_SESNO), &broken)
            .await
            .expect_err("must fail");
        assert!(
            format!("{error:#}").contains("forced failure"),
            "错误要带出 THROW 原话: {error:#}"
        );

        land_increment_window(&db, &option, u64::from(END_SESNO), &artifact())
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
        land_increment_window(&clean, &option, u64::from(END_SESNO), &artifact())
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
    async fn design_window(label: &str) -> (Surreal<Any>, IncrementWindowArtifact) {
        use crate::data_interface::tree_idx::{self, Reconciled};
        use crate::data_interface::write_state::{self, WriteIntent};

        let (world, site, equi) = (design_refno(0), design_refno(1), design_refno(2));
        let (gone, pipe, bran, new_box) = (
            design_refno(3),
            design_refno(4),
            design_refno(5),
            design_refno(6),
        );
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
            &[write_state::render_mark_writing(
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
            PersistElementChange {
                refno: site,
                sesno: END_SESNO,
                state: PersistElementState::Modified(site_now),
            },
            PersistElementChange {
                refno: equi,
                sesno: END_SESNO,
                state: PersistElementState::Modified(equi_now),
            },
            PersistElementChange {
                refno: gone,
                sesno: END_SESNO,
                state: PersistElementState::Deleted {
                    base: Some(design(gone, equi, "BOX", "/TI-GONE")),
                },
            },
            PersistElementChange {
                refno: pipe,
                sesno: END_SESNO,
                state: PersistElementState::Modified(pipe_now),
            },
        ];
        let window = IncrementWindowArtifact::from_window(
            "SD",
            DESIGN,
            "DESI",
            BASE_SESNO,
            END_SESNO,
            &changes,
            &[],
            None,
            Vec::new(),
            Vec::new(),
            [],
        );
        (db, window)
    }

    /// 数据尾事务。`tree_index_rows` 是落库回执里层级索引那一格的行数。
    async fn design_tail(db: &Surreal<Any>, tree_index_rows: Option<u64>) {
        crate::data_interface::increment_tail::finalize_attempt(
            db,
            DESIGN,
            END_SESNO as i32,
            None,
            &crate::data_interface::model_update_plan::ModelUpdatePlan::default(),
            &[],
            tree_index_rows,
        )
        .await
        .expect("tail");
    }

    /// 任务收尾：写入标记盖成 `finished`。
    async fn design_task_end(db: &Surreal<Any>) {
        apply_all(
            db,
            &[crate::data_interface::write_state::render_mark_finished(
                DESIGN,
            )],
        )
        .await
        .expect("task end");
    }

    /// 数据尾事务 + 任务收尾。
    async fn close_design_task(db: &Surreal<Any>, tree_index_rows: Option<u64>) {
        design_tail(db, tree_index_rows).await;
        design_task_end(db).await;
    }

    /// 索引和按 `pe` 行整库重算的逐行相同、现在就能用，SITE 的子树走索引取得到窗口之后的那五个元素。
    async fn assert_design_index_in_step(db: &Surreal<Any>) {
        use crate::data_interface::tree_idx;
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
            Some(tree_idx::IndexState {
                sesno: END_SESNO as i32,
                rows: 6
            })
        );
        let under_site = tree_idx::subtree_on(db, design_refno(1))
            .await
            .unwrap()
            .expect("走索引")
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            under_site,
            [1, 2, 6, 4, 5]
                .into_iter()
                .map(design_refno)
                .collect::<std::collections::BTreeSet<_>>()
        );
    }

    /// 层级索引随窗口走（ADR-114 D9）。任务开工时索引对齐着：落库时按变更元素窗口前后的行只改受影响的索引行，
    /// 尾事务把索引的状态行写回到新水位，任务一收尾索引就能用，不等后台对账。
    /// 走的是生产的渲染和落库口，`pe` 行上的 `owner` 是渲染器从属性表写出来的那一格。
    #[tokio::test]
    async fn landing_a_window_keeps_the_tree_index_in_step() {
        use crate::data_interface::tree_idx;
        let (db, window) = design_window("tree_index").await;
        let landing =
            land_increment_window(&db, &DbOption::default(), u64::from(END_SESNO), &window)
                .await
                .expect("landing");
        let kept = landing.tree_idx.expect("开工时索引对齐着，随窗口维护");
        assert_eq!(
            (
                kept.changed,
                kept.written,
                kept.removed,
                kept.moved,
                kept.rows
            ),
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

    /// 窗口落到一半失败：索引行可能只改了一半，但状态行没有写回，读的人不会用。同一个窗口重来的那一次不再随手维护
    /// （开工时抄下的那一格第一次就用掉了，重来时状态行不在、抄不到），收尾之后索引不能用，后台整库对一遍才对上。
    #[tokio::test]
    async fn a_window_that_fails_half_way_leaves_the_tree_index_to_the_full_reconcile() {
        use crate::data_interface::tree_idx::{self, Reconciled};
        use crate::data_interface::write_state::{self, WriteIntent};
        let (db, window) = design_window("tree_index_failing").await;
        let mut broken = window.clone();
        broken
            .window_statements
            .push("THROW 'landing test: forced failure'".into());
        land_increment_window(&db, &DbOption::default(), u64::from(END_SESNO), &broken)
            .await
            .expect_err("must fail");
        // 任务失败收尾（水位不动），同一个区间的任务重新开工。
        apply_all(
            &db,
            &[
                write_state::render_mark_finished(DESIGN),
                write_state::render_mark_writing(
                    DESIGN,
                    BASE_SESNO as i32,
                    END_SESNO as i32,
                    WriteIntent::ApplyWindow,
                ),
            ],
        )
        .await
        .expect("retry opens");
        let landing =
            land_increment_window(&db, &DbOption::default(), u64::from(END_SESNO), &window)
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

    /// `design_window` 的窗口停在哪一步。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Stop {
        /// 任务开了工，什么都还没写。
        Opened,
        /// 记下了变更元素窗口前的行：标记行上抄的那一格已经用掉。
        Noted,
        /// `pe` 行落了一部分（每个元素一笔事务，落了前一半）。
        HalfLanded,
        /// `pe` 行落完，索引还没改。
        Landed,
        /// 索引改完，尾事务还没提交。
        Indexed,
        /// 尾事务提交了（水位到了新会话，索引的状态行写回了），任务还没收尾。
        Tailed,
    }

    /// 把 `design_window` 的窗口照生产的次序走到 `stop` 为止，之后什么都不再做：进程死在这里，或者下一笔写失败了。
    async fn run_design_window_until(
        db: &Surreal<Any>,
        window: &IncrementWindowArtifact,
        stop: Stop,
    ) {
        use crate::data_interface::tree_idx;
        if stop == Stop::Opened {
            return;
        }
        if stop == Stop::Tailed {
            let landing =
                land_increment_window(db, &DbOption::default(), u64::from(END_SESNO), window)
                    .await
                    .expect("landing");
            let kept = landing.tree_idx.expect("开工时索引对齐着，随窗口维护");
            design_tail(db, Some(kept.rows)).await;
            return;
        }
        let changes = window.persist_changes();
        let upkeep =
            tree_idx::begin_window_on(db, DESIGN, changes.iter().map(|change| change.refno))
                .await
                .expect("开工时索引对齐着，随窗口维护");
        if stop == Stop::Noted {
            return;
        }
        let uda_keys = UdaKeyMap::load_on(db).await.expect("uda keys");
        let (batches, _) = crate::data_interface::element_batch::render_transactions_with_limits(
            &changes,
            &window.retired_rows(),
            DESIGN as i32,
            &uda_keys,
            crate::data_interface::element_batch::WriteMode::Replace,
            crate::data_interface::tx_limits::DataTxLimits {
                elements: 1,
                ..Default::default()
            },
        )
        .expect("batches");
        assert!(
            batches.len() >= 1 + changes.len(),
            "前置块之外每个元素自成一笔：{}",
            batches.len()
        );
        let landed = if stop == Stop::HalfLanded {
            batches.len() / 2
        } else {
            batches.len()
        };
        for sql in &batches[..landed] {
            crate::data_interface::pe_batch::execute_on(db, sql)
                .await
                .expect("pe batch");
        }
        if stop == Stop::Indexed {
            upkeep.finish_on(db).await.expect("索引随窗口改好");
        }
    }

    /// 方案第 7 节给第二步定的验收：窗口写到哪一步停下都一样，重来之后索引要么不能用，要么与按 `pe` 行整库重算的
    /// 逐行相同；中间任何时候都不出现「能用但是不对」。停的地方见 [`Stop`]。重来的走法三种：原样整窗重放
    /// （进程没死，落库失败后同一个任务重试）；先退回窗口前的水位再重跑（ADR-072 D2，`pe` 行不退）；
    /// 退回之后后台先对了一遍账再重跑。
    ///
    /// 那组现成的崩溃点对拍（`direct_window_replay_parity`）直接执行渲染好的事务，不经过窗口落库口，
    /// 而索引的维护挂在落库口上，所以这一条放在这里。
    #[tokio::test]
    async fn a_window_stopped_anywhere_never_leaves_a_stale_index_in_use() {
        use crate::data_interface::fast_delete::rollback_to_watermark_on;
        use crate::data_interface::tree_idx::{self, Reconciled};
        use crate::data_interface::write_state::{self, WriteIntent};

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
                // 尾事务提交之后同一个任务不会再落这一窗；只剩进程死掉、退回再来这一条路。
                if stop == Stop::Tailed && retry == Retry::AsIs {
                    continue;
                }
                let context = format!("{stop:?} / {retry:?}");
                let (db, window) =
                    design_window(&format!("tree_index_stop_{stop:?}_{retry:?}")).await;
                run_design_window_until(&db, &window, stop).await;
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
                        &[write_state::render_mark_writing(
                            DESIGN,
                            BASE_SESNO as i32,
                            END_SESNO as i32,
                            WriteIntent::ApplyWindow,
                        )],
                    )
                    .await
                    .expect("reopen");
                }

                let landing =
                    land_increment_window(&db, &DbOption::default(), u64::from(END_SESNO), &window)
                        .await
                        .unwrap_or_else(|error| panic!("{context}：重来的落库失败 {error:#}"));
                never_stale(&db, &format!("{context}：重来的落库之后")).await;
                design_tail(&db, landing.tree_idx.as_ref().map(|kept| kept.rows)).await;
                never_stale(&db, &format!("{context}：尾事务之后")).await;
                design_task_end(&db).await;
                never_stale(&db, &format!("{context}：任务收尾之后")).await;

                // 重来的那一次还能不能随手维护：标记行上抄的那一格还没用掉（什么都没写就停了），
                // 或者退回之后对账按现在的 `pe` 行把索引重建过，窗口从那里接着改。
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
