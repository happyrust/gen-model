//! CATA 依赖闭包按需入库（`docs/plans/2026-09-06-rocksdb-batch-write-and-cata-dependency-plan.md` §3 D5–D7，共识 d-29）。
//! **口径**：CATA **必须**入库，但只入被本批 DESI 元素所依赖的那部分（评审批注 2026-09-06：「需要保存，按 DESI
//! 解析的依赖的 CATA，按依赖保存」）。每一批 DESI 写回（基线、稳态窗口、模型根发布）都以本批 DESI 元素为 seed
//! 算依赖闭包，把闭包里的 CATA 元素与 DESI 行一起写进 `pe` / `<NOUN>` / `ATT_UDA` / `pe_owner`。
//! 一个 DESI 元素落库而它的目录链在库里缺行，算缺陷。ADR-058 D1 / S3「CATA 不入持久层」随之修订为
//! 「CATA 只按 DESI 依赖入库，不做整库基线」。
//! **判据只有一份**：
//! ```text
//! seed(写回批) = 本批 DESI 元素上目录链引用属性（CATALOGUE_CHAIN_ATTRIBUTES，与 e3d-model
//!                db_type 收口 CATA，排除 DESI 自身）
//! 闭包比 e3d-model 实读**宽**是允许的（多备份几行），窄就是漏。对拍 oracle 是 e3d-model
//! `GenerationOutcome::catalogue_visited`（一次生成真读到的目录元素，记录点在 e3d-io 读入口，2026-09-07 落地）：
//! `live_ams8000_catalogue_reads_are_covered_by_the_dependency_closure` 对 ams8000 每个生成根钉
//! **行**经同一个 `element_batch` 渲染（`pe.dependency = true` 标它是按依赖入库的，不代表该 CATA 库整库在场），
//! 首次 `Fresh`（`INSERT IGNORE`，命中即零成本）；CATA 文件版本前移的 `Replace` 由 `cata_dependency_state:{dbnum}`
//! 驱动（P5）。三个写入点：数据窗口（排在 DESI 块与水位之前）、基线收尾、模型根发布前的独立事务。
//! CATA 库**不进** `dbnum_watermark.applied_sesno`（ADR-001 语义不变）。

use aios_surreal_compat::TakeSerde;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use aios_core::options::DbOption;
use aios_core::{NamedAttrMap, NamedAttrValue, RefU64, SUL_DB, get_db_option};
use anyhow::Context;
use surrealdb::{Surreal, engine::any::Any};

use crate::model_domain::cata_closure::{
    CataClosureConfig, CataClosureManifest, CataClosureResolver, CataDbLocator,
    InMemoryCataLocator, is_valid_ref0,
};
use aios_e3d_record::ele_data::EleData;
use crate::e3d_direct::ele_ops::{ElementRows, UdaKeyMap};
use crate::store_ops::element_batch::{BatchItem, WriteMode, render_item_transactions};

/// e3d-model 几何管线实读的目录链引用属性（`vendor/e3d-model/tests/reference_reads_guard.rs`：
/// 有反向表 12 个里指向 CATA 的那一族 + 无表跨单元的 `HSRO` / `LSRO`）。`POSREF` / `STAREF` / `ENDREF`
/// 指向设计侧，不在这里。名单变了两边一起改，`catalogue_chain_attributes_match_e3d_model_guard` 钉着。
pub const CATALOGUE_CHAIN_ATTRIBUTES: &[&str] = &[
    "SPRE", "CATR", "PRTREF", "PTRE", "GMRE", "GSTR", "PSTR", "HSTU", "LSTU", "HSRO", "LSRO",
];

/// 从一个 DESI 元素的属性表抽目录链引用的出向 refno（只看 [`CATALOGUE_CHAIN_ATTRIBUTES`]）。
pub fn seeds_from_attmap(att: &NamedAttrMap) -> BTreeSet<RefU64> {
    let mut out = BTreeSet::new();
    for name in CATALOGUE_CHAIN_ATTRIBUTES {
        let Some(value) = att.map.get(*name) else {
            continue;
        };
        match value {
            NamedAttrValue::RefU64Type(r) => {
                if is_valid_ref0(r.get_0()) {
                    out.insert(*r);
                }
            }
            NamedAttrValue::RefnoEnumType(re) => {
                let r = re.refno();
                if is_valid_ref0(r.get_0()) {
                    out.insert(r);
                }
            }
            NamedAttrValue::RefU64Array(arr) => {
                for re in arr.iter() {
                    let r = re.refno();
                    if is_valid_ref0(r.get_0()) {
                        out.insert(r);
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// 一批 DESI 元素的 seed 合集。
pub fn seeds_from_elements<'a>(
    elements: impl IntoIterator<Item = &'a EleData>,
) -> BTreeSet<RefU64> {
    let mut out = BTreeSet::new();
    for element in elements {
        out.extend(seeds_from_attmap(element.att_map()));
    }
    out
}

/// 闭包解出来的行：按 CATA dbnum 分组的 `(sesno, EleData)`，外加闭包账。
#[derive(Default)]
pub struct CataDependencyRows {
    pub by_dbnum: BTreeMap<u32, Vec<(u32, EleData)>>,
    pub manifest: CataClosureManifest,
    /// 解析这一侧的拆项账（S0 取证）；经窗口工件过一遍线的行没有它（零值）。
    pub account: DependencyResolveAccount,
}

/// 一次 `resolve_dependency_rows` 的拆项账（plan 2026-09-15 S0 取证）。**只记账，不改行为。**
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DependencyResolveAccount {
    /// 每库读一次文件头取目录会话号（`catalogue_sesno`）累计。
    pub identity_ms: u128,
    /// `CataClosureResolver::resolve()` 整段（含 open / parse / expand）。
    pub resolve_ms: u128,
    /// `take_attmaps` → `element_from_attmap` 装行。
    pub rows_ms: u128,
    /// 闭包引擎自己的拆项。
    pub closure: crate::model_domain::cata_closure::ClosureAccount,
}

fn zero_usize(value: &usize) -> bool {
    *value == 0
}

fn zero_u128(value: &u128) -> bool {
    *value == 0
}

impl CataDependencyRows {
    pub fn elements(&self) -> usize {
        self.by_dbnum.values().map(Vec::len).sum()
    }
}

/// 闭包配置：`precise()` 的容器白名单（几何 / 点集 / 轮廓容器），db_type **只收 CATA**（`precise()`
/// 还会下探回指 DESI 的引用，这里不要——DESI 行由数据窗口自己写），有本批 DESI 库的把它排除。
fn closure_config(excluded_design_dbnum: Option<u32>) -> CataClosureConfig {
    let mut cfg = CataClosureConfig::precise();
    cfg.cata_db_types = ["CATA".to_string()].into_iter().collect();
    match excluded_design_dbnum {
        Some(dbnum) => cfg.excluding_dbnum(dbnum),
        None => cfg,
    }
}

/// seed → 闭包 → 行。`project` 给 locator（`dbnum_watermark` 文件身份 + 依赖清单）；读不到的 refno
/// 进 `manifest.missing`（库不在 MDB / 文件缺失 / 元素不在），不是错误——调用方按 Q3 只记 warning。
pub async fn resolve_dependency_rows(
    project: &str,
    design_dbnum: u32,
    seeds: &BTreeSet<RefU64>,
    watch_policy: &aios_increment::WatchPolicy,
) -> anyhow::Result<CataDependencyRows> {
    resolve_dependency_rows_on(
        &SUL_DB,
        get_db_option(),
        project,
        design_dbnum,
        seeds,
        watch_policy,
    )
    .await
}

/// 同 [`resolve_dependency_rows`]：locator 的文件身份从 `db` 读、目录根按 `option` 解析，
/// 闭包里的解析失败也记到 `db`。
pub async fn resolve_dependency_rows_on(
    db: &Surreal<Any>,
    option: &DbOption,
    project: &str,
    design_dbnum: u32,
    seeds: &BTreeSet<RefU64>,
    watch_policy: &aios_increment::WatchPolicy,
) -> anyhow::Result<CataDependencyRows> {
    if seeds.is_empty() {
        return Ok(CataDependencyRows::default());
    }
    let locator = InMemoryCataLocator::build_for_project_on(db, option, project, watch_policy)
        .await
        .context("build CATA locator for dependency closure")?;
    resolve_rows_with_config(db, &locator, closure_config(Some(design_dbnum)), seeds).await
}

/// 同 [`resolve_dependency_rows`]，定位器由调用方给：闭包路径只有这一条，对拍 oracle
/// （`live_ams8000_catalogue_reads_are_covered_by_the_dependency_closure`）用文件扫描出来的
pub async fn resolve_dependency_rows_with<L: CataDbLocator>(
    locator: &L,
    design_dbnum: u32,
    seeds: &BTreeSet<RefU64>,
) -> anyhow::Result<CataDependencyRows> {
    resolve_rows_with_config(&SUL_DB, locator, closure_config(Some(design_dbnum)), seeds).await
}

/// 惰性兜底（`cata_closure::ensure_cata_refnos_parsed`）走的**同一条**闭包路：seed 已经是目录侧 refno，
/// 没有「本批 DESI 库」可排除；db_type 照样只收 CATA——这条路以前拿 `precise()` 原样跑，会把回指到
/// 别的 DESI 库的元素也解出来写进去，而 DESI 行只能由它自己的数据窗口写（ADR-064 Q2）。
pub async fn resolve_catalogue_rows_with<L: CataDbLocator>(
    locator: &L,
    seeds: &BTreeSet<RefU64>,
) -> anyhow::Result<CataDependencyRows> {
    resolve_rows_with_config(&SUL_DB, locator, closure_config(None), seeds).await
}

async fn resolve_rows_with_config<L: CataDbLocator>(
    db: &Surreal<Any>,
    locator: &L,
    config: CataClosureConfig,
    seeds: &BTreeSet<RefU64>,
) -> anyhow::Result<CataDependencyRows> {
    if seeds.is_empty() {
        return Ok(CataDependencyRows::default());
    }
    let mut resolver = CataClosureResolver::new(locator, config)
        .with_retain_attmaps(true)
        .with_db(db);
    resolver.seed(seeds.iter().copied());
    let resolve_started = std::time::Instant::now();
    let manifest = resolver
        .resolve()
        .await
        .context("resolve CATA dependency closure")?;
    let resolve_ms = resolve_started.elapsed().as_millis();
    let mut attmaps = resolver.take_attmaps();

    // 每库一次文件头：目录会话号（P5 版本前移的比较基准）。
    let identity_started = std::time::Instant::now();
    let sesnos: BTreeMap<u32, u32> = manifest
        .by_dbnum
        .keys()
        .map(|dbnum| (*dbnum, catalogue_sesno(locator, *dbnum)))
        .collect();
    let identity_ms = identity_started.elapsed().as_millis();

    let rows_started = std::time::Instant::now();
    let mut by_dbnum: BTreeMap<u32, Vec<(u32, EleData)>> = BTreeMap::new();
    for (dbnum, refnos) in &manifest.by_dbnum {
        let sesno = sesnos.get(dbnum).copied().unwrap_or(0);
        let rows = by_dbnum.entry(*dbnum).or_default();
        for refno in refnos {
            let Some((att, children)) = attmaps.remove(refno) else {
                continue;
            };
            rows.push((sesno, element_from_attmap(*refno, att, children)));
        }
    }
    let rows_ms = rows_started.elapsed().as_millis();
    let account = DependencyResolveAccount {
        identity_ms,
        resolve_ms,
        rows_ms,
        closure: manifest.account.clone(),
    };
    let rows = CataDependencyRows {
        by_dbnum,
        manifest,
        account,
    };
    if rows.elements() > 0 || rows.manifest.missing > 0 {
        let closure = &rows.account.closure;
        println!(
            "[cata_closure] seeds={} → {} 行 / {} 库 / {} 轮，缺失 {}：resolve {} ms（缓存 {} 命中 / {} 未命中，身份 {} ms，open {} ms × {} 会话，parse {} ms / {} 次请求 / {} 成功，expand {} ms），identity {} ms，装行 {} ms",
            rows.manifest.seed_count,
            rows.elements(),
            rows.by_dbnum.len(),
            rows.manifest.rounds,
            rows.manifest.missing,
            rows.account.resolve_ms,
            closure.cache_hits,
            closure.cache_misses,
            closure.identity_ms,
            closure.open_ms,
            closure.sessions_opened,
            closure.parse_ms,
            closure.parse_requests,
            closure.parsed,
            closure.expand_ms,
            rows.account.identity_ms,
            rows.account.rows_ms,
        );
    }
    Ok(rows)
}

/// CATA 文件当前的会话号——`pe.sesno` 要说得出这行是按哪一版目录文件渲的（P5 版本前移的比较基准）。
fn catalogue_sesno<L: CataDbLocator>(locator: &L, dbnum: u32) -> u32 {
    locator
        .file_of(dbnum)
        .and_then(|(_, path)| {
            aios_e3d_record::frozen_source::FrozenSource::capture(&path)
                .ok()
                .map(|frozen| frozen.target_sesno())
        })
        .unwrap_or(0)
}

/// 闭包解析器交回的 `(属性表, 成员)` → `EleData`（与 DESI 行同一个渲染入口 `ElementRows::render`）。
/// 目录元素的 UDA 值不在闭包解析器的产物里，`uda_atts` 为空——目录 UDA 不参与几何，先不背。
fn element_from_attmap(refno: RefU64, att: NamedAttrMap, children: Vec<RefU64>) -> EleData {
    let owner = att
        .get_refno_by_att("OWNER")
        .map(|owner| owner.refno())
        .unwrap_or_default();
    let name = att
        .map
        .get("NAME")
        .and_then(|value| match value {
            NamedAttrValue::StringType(name) => Some(name.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let noun = aios_core::tool::db_tool::db1_hash(&att.get_type());
    let mut element = EleData::default();
    element.refno = refno;
    element.owner = owner;
    element.noun = noun;
    element.name = name;
    element.children = aios_core::RefU64Vec(children);
    element.whole_attmap.attmap = att;
    element
}

/// 一次依赖入库的账（回执 / 日志 / `/health`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct CataDependencyReport {
    pub seeds: usize,
    pub elements: usize,
    pub dbnums: Vec<u32>,
    pub transactions: usize,
    pub missing: usize,
    pub missing_samples: Vec<String>,
    pub elapsed_ms: u128,
    /// D7：本批顺手做的目录版本前移刷新（每个前移了的目录库一条）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refreshed: Vec<CatalogueRefresh>,
    /// S0 取证（plan 2026-09-15）：解析 / 渲染的拆项账。零值不序列化——回执形状对旧读者不变；
    #[serde(default, skip_serializing_if = "zero_u128")]
    pub resolve_ms: u128,
    #[serde(default, skip_serializing_if = "zero_u128")]
    pub render_ms: u128,
    /// 渲出来送去执行的 SQL 字节数（`Fresh` 命中也算——那正是要省的那份）。
    #[serde(default, skip_serializing_if = "zero_usize")]
    pub sql_bytes: usize,
    #[serde(default, skip_serializing_if = "zero_usize")]
    pub parse_requests: usize,
    #[serde(default, skip_serializing_if = "zero_usize")]
    pub parsed: usize,
    /// S2：解析缓存命中 / 未命中的元素数（`cache_hits + parsed` = 这一批拿到的元素）。
    #[serde(default, skip_serializing_if = "zero_usize")]
    pub cache_hits: usize,
    #[serde(default, skip_serializing_if = "zero_usize")]
    pub cache_misses: usize,
    /// S3（D6）：这一版已经落过库、因此没有再渲的元素数。`elements` 仍是闭包解出来的总数——
    #[serde(default, skip_serializing_if = "zero_usize")]
    pub skipped_persisted: usize,
}

impl CataDependencyReport {
    /// 闭包缺失要在回执里出声（Q3：不拦水位，但不许静默）；整库刷新（差分退化）也要点名。
    pub fn warning(&self, design_dbnum: u32) -> Option<String> {
        let mut parts = Vec::new();
        if self.missing > 0 {
            parts.push(format!(
                "CATA 依赖闭包有 {} 个 refno 落不了库（库不在 MDB / 文件缺失 / 元素不在），样例 {:?}",
                self.missing,
                self.missing_samples.iter().take(5).collect::<Vec<_>>()
            ));
        }
        for refresh in self.refreshed.iter().filter(|refresh| refresh.full_refresh) {
            parts.push(format!(
                "cata_dependency_full_refresh: 目录库 {} 的 {}→{} 差分不可用（{}），已入库的 {} 行依赖整库重渲",
                refresh.dbnum,
                refresh.base_sesno,
                refresh.target_sesno,
                refresh.degraded_reason.as_deref().unwrap_or("unknown"),
                refresh.refreshed
            ));
        }
        (!parts.is_empty()).then(|| format!("dbnum={design_dbnum}: {}", parts.join("；")))
    }
}

pub use aios_increment::phase::CatalogueRefresh;

/// 差分候选超过这个数就不逐条读，退化为整库依赖行重渲（与 `cata_cascade_window` 启动路径同一阈值）。
const CATALOGUE_WINDOW_MAX_RECORDS: usize = 20_000;

/// D7：目录文件前移 → 已入库依赖行里被改的 Replace 重渲、被删的落墓碑 → 推进 `cata_dependency_state.sesno`。
/// 只看 `dbnums` 里**有依赖状态行**的目录库；文件没前移的一步不走。差分不可用（记在案的会话被
/// MERGE CHANGES 折掉、候选超上限）时退化为「该库全部依赖行 Replace」，回执点名 `cata_dependency_full_refresh`。
pub async fn refresh_moved_catalogues(
    project: &str,
    dbnums: impl IntoIterator<Item = u32>,
    uda_keys: &UdaKeyMap,
    watch_policy: &aios_increment::WatchPolicy,
) -> anyhow::Result<Vec<CatalogueRefresh>> {
    refresh_moved_catalogues_on(&SUL_DB, get_db_option(), project, dbnums, uda_keys, watch_policy)
        .await
}

/// 同 [`refresh_moved_catalogues`]，目标库由调用方给：本地优先化的结构化 sink 在 backup lane 上
/// 落 CATA 依赖行时用它（`docs/plans/2026-09-09-local-first-data-window-plan.md` §2.3）；
/// 文件侧的差分不变。读写库的那几口、locator 的文件身份与闭包的解析失败都走 `db`，目录根按
pub async fn refresh_moved_catalogues_on(
    db: &Surreal<Any>,
    option: &DbOption,
    project: &str,
    dbnums: impl IntoIterator<Item = u32>,
    uda_keys: &UdaKeyMap,
    watch_policy: &aios_increment::WatchPolicy,
) -> anyhow::Result<Vec<CatalogueRefresh>> {
    let dbnums = dbnums.into_iter().collect::<BTreeSet<_>>();
    if dbnums.is_empty() {
        return Ok(Vec::new());
    }
    let locator = InMemoryCataLocator::build_for_project_on(db, option, project, watch_policy)
        .await
        .context("build CATA locator for dependency refresh")?;
    let mut out = Vec::new();
    for dbnum in dbnums {
        let Some((base_sesno, _rows)) = dependency_rows_of_on(db, dbnum).await? else {
            continue; // 从没入过依赖行的库没有可前移的东西
        };
        let Some((_, file)) = locator.file_of(dbnum) else {
            continue;
        };
        let target_sesno = aios_e3d_record::frozen_source::FrozenSource::capture(&file)
            .ok()
            .map(|frozen| frozen.target_sesno())
            .unwrap_or(0);
        if base_sesno == 0 || target_sesno <= base_sesno {
            continue;
        }
        let mut refresh = CatalogueRefresh {
            dbnum,
            base_sesno,
            target_sesno,
            ..Default::default()
        };
        // 差分是阻塞 I/O。
        let window = {
            let file = file.clone();
            tokio::task::spawn_blocking(move || {
                crate::e3d_direct::cata_cascade_window::collect_catalogue_window_bounded(
                    dbnum,
                    &file,
                    base_sesno,
                    target_sesno,
                    CATALOGUE_WINDOW_MAX_RECORDS,
                )
            })
            .await
            .map_err(|error| anyhow::anyhow!("catalogue window task failed: {error}"))?
        };
        let (targets, deleted): (Vec<RefU64>, Vec<RefU64>) = match window {
            Ok(window) if window.truncated_candidates.is_none() => {
                refresh.changed = window.changes.len();
                let mut targets = Vec::new();
                let mut deleted = Vec::new();
                for change in &window.changes {
                    let refno = RefU64::from_two_nums(change.key.0, change.key.1);
                    match change.kind {
                        crate::e3d_direct::cata_cascade_window::CatalogueChangeKind::Deleted => {
                            deleted.push(refno)
                        }
                        _ => targets.push(refno),
                    }
                }
                (targets, deleted)
            }
            Ok(window) => {
                refresh.full_refresh = true;
                refresh.degraded_reason = Some(format!(
                    "候选 {} 超过 {CATALOGUE_WINDOW_MAX_RECORDS}",
                    window.truncated_candidates.unwrap_or_default()
                ));
                (all_dependency_refnos_on(db, dbnum).await?, Vec::new())
            }
            Err(error) => {
                refresh.full_refresh = true;
                refresh.degraded_reason = Some(format!("{error:#}"));
                (all_dependency_refnos_on(db, dbnum).await?, Vec::new())
            }
        };
        // 只刷已入库的依赖行：与 `pe … dependency = true` 求交（点查，不扫表）。
        let present = dependency_rows_among_on(db, &targets).await?;
        let gone = dependency_rows_among_on(db, &deleted).await?;
        if !present.is_empty() {
            let seeds = present.iter().copied().collect::<BTreeSet<_>>();
            let mut resolver = CataClosureResolver::new(&locator, {
                let mut cfg = CataClosureConfig::precise();
                cfg.cata_db_types = ["CATA".to_string()].into_iter().collect();
                cfg
            })
            .with_retain_attmaps(true)
            .with_db(db);
            resolver.seed(seeds.iter().copied());
            let manifest = resolver
                .resolve()
                .await
                .with_context(|| format!("re-resolve moved catalogue rows of dbnum {dbnum}"))?;
            let mut attmaps = resolver.take_attmaps();
            let mut rows = CataDependencyRows::default();
            for (row_dbnum, refnos) in &manifest.by_dbnum {
                let entry = rows.by_dbnum.entry(*row_dbnum).or_default();
                for refno in refnos {
                    if let Some((att, children)) = attmaps.remove(refno) {
                        entry.push((target_sesno, element_from_attmap(*refno, att, children)));
                    }
                }
            }
            refresh.refreshed = rows.elements();
            for (row_dbnum, sqls) in
                render_dependency_transactions(&rows, uda_keys, WriteMode::Replace)?
            {
                for sql in sqls {
                    crate::e3d_direct::pe_batch::execute_on(db, &sql)
                        .await
                        .with_context(|| {
                            format!("refresh moved catalogue rows of dbnum {row_dbnum}")
                        })?;
                }
            }
        }
        if !gone.is_empty() {
            let changes = gone
                .iter()
                .map(
                    |refno| crate::e3d_direct::ele_ops::PersistElementChange {
                        refno: *refno,
                        sesno: target_sesno,
                        state: crate::e3d_direct::ele_ops::PersistElementState::Deleted {
                            base: None,
                        },
                    },
                )
                .collect::<Vec<_>>();
            let (sqls, _) = crate::store_ops::element_batch::render_transactions(
                &changes,
                &[],
                dbnum as i32,
                uda_keys,
                WriteMode::Replace,
            )?;
            for sql in sqls {
                crate::e3d_direct::pe_batch::execute_on(db, &sql)
                    .await
                    .with_context(|| {
                        format!("tombstone deleted catalogue rows of dbnum {dbnum}")
                    })?;
            }
            refresh.tombstoned = gone.len();
        }
        db.query(render_dependency_state(dbnum, target_sesno, 0))
            .await
            .and_then(|response| response.check())
            .with_context(|| format!("advance CATA dependency state of dbnum {dbnum}"))?;
        // D6：这一库的依赖行刚被 Replace / 墓碑动过，记忆整库作废（新 sesno 本来也不会命中，
        forget_persisted_catalogue_rows(ForgetScope::Catalogue(dbnum));
        println!(
            "[cata_dependency] 目录库 {dbnum} 前移 {base_sesno}→{target_sesno}：变动 {}，刷新 {} 行，墓碑 {}{}",
            refresh.changed,
            refresh.refreshed,
            refresh.tombstoned,
            if refresh.full_refresh {
                "（差分不可用，整库依赖行重渲）"
            } else {
                ""
            }
        );
        out.push(refresh);
    }
    Ok(out)
}

pub use aios_increment::phase::CatalogueDependencyRefreshReport;

/// A3：把**全部有依赖状态行**的目录库过一遍 [`refresh_moved_catalogues`]——逐库调用，一库失败记进
pub async fn refresh_dependency_rows_of_moved_catalogues(
    project: &str,
    watch_policy: &aios_increment::WatchPolicy,
) -> CatalogueDependencyRefreshReport {
    let started = std::time::Instant::now();
    let mut report = CatalogueDependencyRefreshReport::default();
    let dbnums = match dependency_state_dbnums_on(&SUL_DB).await {
        Ok(dbnums) => dbnums,
        Err(error) => {
            report
                .errors
                .push(format!("读不到 cata_dependency_state 候选名单: {error:#}"));
            report.elapsed_ms = started.elapsed().as_millis();
            return report;
        }
    };
    report.candidates = dbnums.len();
    if dbnums.is_empty() {
        report.elapsed_ms = started.elapsed().as_millis();
        return report;
    }
    let uda_keys = match UdaKeyMap::load().await {
        Ok(uda_keys) => uda_keys,
        Err(error) => {
            report.errors.push(format!("读不到 UDA 键表: {error:#}"));
            report.elapsed_ms = started.elapsed().as_millis();
            return report;
        }
    };
    for dbnum in dbnums {
        match refresh_moved_catalogues(project, [dbnum], &uda_keys, watch_policy).await {
            Ok(refreshed) => report.refreshed.extend(refreshed),
            Err(error) => report.errors.push(format!("{dbnum}: {error:#}")),
        }
    }
    report.elapsed_ms = started.elapsed().as_millis();
    report
}

/// 有依赖状态行的目录库（升序去重）。`dbnum` 缺格的行跳过——它没法对到文件。
async fn dependency_state_dbnums_on(db: &Surreal<Any>) -> anyhow::Result<Vec<u32>> {
    let mut response = db
        .query("SELECT VALUE dbnum FROM cata_dependency_state;")
        .await?
        .check()?;
    let dbnums: Vec<Option<u32>> = response.take_serde(0)?;
    Ok(dbnums
        .into_iter()
        .flatten()
        .collect::<BTreeSet<u32>>()
        .into_iter()
        .collect())
}

/// 这些 refno 里哪些是已入库的依赖行（`pe … dependency = true`）：点查，不扫表。
async fn dependency_rows_among_on(
    db: &Surreal<Any>,
    refnos: &[RefU64],
) -> anyhow::Result<Vec<RefU64>> {
    let mut out = Vec::new();
    for chunk in refnos.chunks(200) {
        let keys = chunk
            .iter()
            .map(|refno| format!("pe:{refno}"))
            .collect::<Vec<_>>()
            .join(",");
        let mut response = db
            .query(format!(
                "SELECT VALUE record::id(id) FROM [{keys}] WHERE record::exists(id) AND dependency = true;"
            ))
            .await?
            .check()?;
        let ids: Vec<String> = response.take_serde(0)?;
        out.extend(ids.iter().filter_map(|id| id.parse::<RefU64>().ok()));
    }
    Ok(out)
}

/// 一个目录库全部已入库的依赖行（差分退化时的整库重渲名单）。
async fn all_dependency_refnos_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<Vec<RefU64>> {
    let mut response = db
        .query(format!(
            "SELECT VALUE record::id(id) FROM pe WHERE dbnum = {dbnum} AND dependency = true;"
        ))
        .await?
        .check()?;
    let ids: Vec<String> = response.take_serde(0)?;
    Ok(ids
        .iter()
        .filter_map(|id| id.parse::<RefU64>().ok())
        .collect())
}

/// 把依赖行渲成事务（每个 CATA dbnum 各自一组——pe 统计观测按库记账）。
pub fn render_dependency_transactions(
    rows: &CataDependencyRows,
    uda_keys: &UdaKeyMap,
    mode: WriteMode,
) -> anyhow::Result<Vec<(u32, Vec<String>)>> {
    let mut out = Vec::new();
    for (dbnum, elements) in &rows.by_dbnum {
        out.push((
            *dbnum,
            render_one_catalogue(*dbnum, elements.iter(), uda_keys, mode)?,
        ));
    }
    Ok(out)
}

/// 一个目录库的一批元素 → 事务。两条渲染路（全量与 D6 摘剩的）共用这一处，
fn render_one_catalogue<'a>(
    dbnum: u32,
    elements: impl Iterator<Item = &'a (u32, EleData)>,
    uda_keys: &UdaKeyMap,
    mode: WriteMode,
) -> anyhow::Result<Vec<String>> {
    let items = elements
        .map(|(sesno, element)| BatchItem::Rows {
            rows: ElementRows::render(
                element,
                &element.refno.to_string(),
                dbnum as i32,
                *sesno,
                uda_keys,
            ),
            is_add: false,
            old_noun: None,
            dependency: true,
        })
        .collect::<Vec<_>>();
    let (transactions, report) = render_item_transactions(&items, dbnum as i32, mode)?;
    // 目录里一个属主名下上万个成员是常态（MDS 支吊架的 `CATE`、船体型材的 `SECT`）：它的成员边分笔写，说一声。
    if let Some(notice) = report.split_notice(dbnum) {
        println!("[cata_dependency] {notice}");
    }
    Ok(transactions)
}

/// D6：一个目录库这一批真要落的东西（memo 摘剩的）。
pub struct CatalogueBatch {
    /// 这一批行的目录会话号（同一库同一批只有一个）。
    pub sesno: u32,
    /// 真要落的元素，按渲染顺序——写成功之后按它记忆。
    pub refnos: Vec<RefU64>,
    pub transactions: Vec<String>,
}

/// D6：一批依赖行摘掉「已经落过库的那些」之后要渲的东西。
pub struct DependencyBatches {
    /// 每个还有东西要落的目录库一条。**摘光的库不在里面**：不渲事务，也不发状态行
    pub by_dbnum: Vec<(u32, CatalogueBatch)>,
    /// 被 memo 摘掉的元素数（回执 `skipped_persisted`）。
    pub skipped: usize,
}

/// 同 [`render_dependency_transactions`]，但先按 D6 的已落库记忆摘：同库、同 sesno 已经写过的
pub fn render_dependency_transactions_unpersisted(
    rows: &CataDependencyRows,
    uda_keys: &UdaKeyMap,
    mode: WriteMode,
) -> anyhow::Result<DependencyBatches> {
    let mut skipped = 0;
    let mut kept: Vec<(u32, u32, Vec<&(u32, EleData)>)> = Vec::new();
    {
        // 锁里只做查表，渲染在锁外。
        let memo = persisted_dependency_memo();
        for (dbnum, elements) in &rows.by_dbnum {
            let sesno = elements.first().map(|(sesno, _)| *sesno).unwrap_or(0);
            let mut fresh = Vec::with_capacity(elements.len());
            for entry in elements {
                if memo.rows.get(&(*dbnum, entry.1.refno)) == Some(&entry.0) {
                    skipped += 1;
                } else {
                    fresh.push(entry);
                }
            }
            if !fresh.is_empty() {
                kept.push((*dbnum, sesno, fresh));
            }
        }
    }
    let mut by_dbnum = Vec::with_capacity(kept.len());
    for (dbnum, sesno, elements) in kept {
        let transactions = render_one_catalogue(dbnum, elements.iter().copied(), uda_keys, mode)?;
        by_dbnum.push((
            dbnum,
            CatalogueBatch {
                sesno,
                refnos: elements.iter().map(|(_, element)| element.refno).collect(),
                transactions,
            },
        ));
    }
    Ok(DependencyBatches { by_dbnum, skipped })
}

/// `cata_dependency_state:{dbnum}`：这个 CATA 库的依赖行是按哪一版文件渲的、有多少行。**不是水位**
/// （不进 `dbnum_watermark`、不参与 ADR-021 的判据），只给 P5 的版本前移与 `/health` 用。
pub fn render_dependency_state(dbnum: u32, sesno: u32, elements: usize) -> String {
    format!(
        "UPSERT cata_dependency_state:{dbnum} SET dbnum = {dbnum}, sesno = math::max([sesno ?: 0, {sesno}]), \
         rows = (rows ?: 0) + {elements}, updated_at = time::now();"
    )
}

/// 三个写入点共用的入口：seed → 闭包 → （目录文件前移的先 Replace 刷新，D7）→ `Fresh` 入库 → 状态行。
pub async fn persist_cata_dependencies(
    project: &str,
    design_dbnum: u32,
    seeds: &BTreeSet<RefU64>,
    watch_policy: &aios_increment::WatchPolicy,
) -> anyhow::Result<CataDependencyReport> {
    let started = std::time::Instant::now();
    let rows = resolve_dependency_rows(project, design_dbnum, seeds, watch_policy).await?;
    let mut report = persist_resolved_rows(project, &rows, watch_policy).await?;
    report.seeds = seeds.len();
    report.elapsed_ms = started.elapsed().as_millis();
    if report.elements > 0 || report.missing > 0 {
        println!(
            "[cata_dependency] dbnum={design_dbnum} seeds={} → CATA 依赖 {} 行 / {} 库 / {} 笔事务，缺失 {}，{} ms（resolve {} ms · render {} ms · SQL {} KB · parse {} 次 / {} 成功 · 缓存 {} 命中 / {} 未命中 · 已落库跳过 {}）",
            report.seeds,
            report.elements,
            report.dbnums.len(),
            report.transactions,
            report.missing,
            report.elapsed_ms,
            report.resolve_ms,
            report.render_ms,
            report.sql_bytes / 1024,
            report.parse_requests,
            report.parsed,
            report.cache_hits,
            report.cache_misses,
            report.skipped_persisted,
        );
    }
    Ok(report)
}

/// 已解出的行 → （目录文件前移的先 Replace 刷新，D7）→ `Fresh` 入库 → 状态行。三个写入点
pub async fn persist_resolved_rows(
    project: &str,
    rows: &CataDependencyRows,
    watch_policy: &aios_increment::WatchPolicy,
) -> anyhow::Result<CataDependencyReport> {
    persist_resolved_rows_on(&SUL_DB, get_db_option(), project, rows, watch_policy).await
}

/// 同 [`persist_resolved_rows`]，目标库由调用方给（结构化 sink 在 backup lane 上落本窗的
/// CATA 依赖行走这里；语句与判据一行不差）。前移刷新建 locator 时目录根按 `option` 解析。
pub async fn persist_resolved_rows_on(
    db: &Surreal<Any>,
    option: &DbOption,
    project: &str,
    rows: &CataDependencyRows,
    watch_policy: &aios_increment::WatchPolicy,
) -> anyhow::Result<CataDependencyReport> {
    let uda_keys = UdaKeyMap::load_on(db).await?;
    // D7：本批碰到的目录库，文件比已入库依赖行的版本新的，先把被改的依赖行 Replace 刷新——
    let refreshed = refresh_moved_catalogues_on(
        db,
        option,
        project,
        rows.by_dbnum.keys().copied(),
        &uda_keys,
        watch_policy,
    )
    .await?;
    let mut report = land_dependency_rows_on(db, rows, &uda_keys).await?;
    report.refreshed = refreshed;
    Ok(report)
}

/// `Fresh` 入库那一段：D6 摘掉已落库的 → 渲 → 执行 → 状态行 → 记忆。
/// 与 [`persist_resolved_rows_on`] 分开是为了让它在 `mem://` 上可测——前移刷新要一份真定位器
/// （读 `dbnum_watermark` 与目录文件），那是另一条路的判据。
async fn land_dependency_rows_on(
    db: &Surreal<Any>,
    rows: &CataDependencyRows,
    uda_keys: &UdaKeyMap,
) -> anyhow::Result<CataDependencyReport> {
    let render_started = std::time::Instant::now();
    // D6：这一版已经落过库的行不再渲、不再发（`Fresh` 本来也是 no-op，省的是渲染与字节）。
    let batches = render_dependency_transactions_unpersisted(rows, uda_keys, WriteMode::Fresh)?;
    let render_ms = render_started.elapsed().as_millis();
    let sql_bytes = batches
        .by_dbnum
        .iter()
        .flat_map(|(_, batch)| batch.transactions.iter())
        .map(String::len)
        .sum();
    let mut report = CataDependencyReport {
        elements: rows.elements(),
        dbnums: rows.by_dbnum.keys().copied().collect(),
        missing: rows.manifest.missing,
        missing_samples: rows.manifest.missing_samples.clone(),
        resolve_ms: rows.account.resolve_ms,
        render_ms,
        sql_bytes,
        parse_requests: rows.account.closure.parse_requests,
        parsed: rows.account.closure.parsed,
        cache_hits: rows.account.closure.cache_hits,
        cache_misses: rows.account.closure.cache_misses,
        skipped_persisted: batches.skipped,
        ..Default::default()
    };
    for (dbnum, batch) in &batches.by_dbnum {
        for sql in &batch.transactions {
            crate::e3d_direct::pe_batch::execute_on(db, sql)
                .await
                .with_context(|| format!("persist CATA dependency rows for dbnum {dbnum}"))?;
            report.transactions += 1;
        }
        db.query(render_dependency_state(
            *dbnum,
            batch.sesno,
            batch.refnos.len(),
        ))
        .await
        .and_then(|response| response.check())
        .with_context(|| format!("record CATA dependency state for dbnum {dbnum}"))?;
        remember_persisted_rows(*dbnum, batch);
    }
    Ok(report)
}

/// 任务范围内「这一版已经落过库的 seed」。
/// 规格、同一个元件，几千根管子都指着它。7997 那一轮实测：2,469 次调用重解重写了 387,132 行，
/// 与 `model_db_adapter` 的对账基线同一条纪律（ADR-071 D1：任务是这个 dbnum 唯一的写者，
struct CataSeedMemo {
    window: (u32, i32),
    seeds: BTreeSet<RefU64>,
}

static CATA_SEED_MEMO: std::sync::Mutex<Option<CataSeedMemo>> = std::sync::Mutex::new(None);

fn cata_seed_memo() -> std::sync::MutexGuard<'static, Option<CataSeedMemo>> {
    CATA_SEED_MEMO
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// D6：进程级「这一行这一版已经落过库」的记忆：`(cata_dbnum, refno) → sesno`。
/// 与 [`CataSeedMemo`] 同一条纪律（ADR-071 D1：任务是这个库唯一的写者，**它知道自己写了什么**），
/// 但记的不是 seed 而是落库出口真写进去的目录行。`Fresh` = `INSERT IGNORE`，行已经在（任何 sesno）
/// 本来就是 no-op；memo 只是把这个 no-op 提前到进程里——省掉的是渲染、SQL 字节与事务，语义不变。
/// （[`forget_persisted_catalogue_rows`]）、进程重启自然消失。「别的进程动了这个库」本来就在
struct PersistedDependencyMemo {
    rows: BTreeMap<(u32, RefU64), u32>,
}

static PERSISTED_DEPENDENCY_MEMO: std::sync::Mutex<PersistedDependencyMemo> =
    std::sync::Mutex::new(PersistedDependencyMemo {
        rows: BTreeMap::new(),
    });

fn persisted_dependency_memo() -> std::sync::MutexGuard<'static, PersistedDependencyMemo> {
    PERSISTED_DEPENDENCY_MEMO
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// [`forget_persisted_catalogue_rows`] 的范围。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForgetScope {
    /// 一个目录库：它的依赖行刚被 Replace / 墓碑动过。
    Catalogue(u32),
    /// 全部：整库清空重来，或测试要一个干净起点。
    Everything,
}

/// 库被动过之后调：记忆不再等于库。两份记忆在同一处作废——目录 seed 记忆
pub(crate) fn forget_persisted_catalogue_rows(scope: ForgetScope) {
    match scope {
        ForgetScope::Catalogue(dbnum) => persisted_dependency_memo()
            .rows
            .retain(|(cata_dbnum, _), _| *cata_dbnum != dbnum),
        ForgetScope::Everything => persisted_dependency_memo().rows.clear(),
    }
    *cata_seed_memo() = None;
}

/// 记下这一库这一批真落进去的行。**只在这一库的事务全部成功之后调**：失败的行必须让下一次
fn remember_persisted_rows(dbnum: u32, batch: &CatalogueBatch) {
    let mut memo = persisted_dependency_memo();
    for refno in &batch.refnos {
        memo.rows.insert((dbnum, *refno), batch.sesno);
    }
}

/// 本窗还没落过库的那些 seed。窗口不在就原样返回——不记忆的路每次都得自己解。
fn unseen_seeds(window: Option<(u32, i32)>, seeds: &BTreeSet<RefU64>) -> BTreeSet<RefU64> {
    let Some(window) = window else {
        return seeds.clone();
    };
    match cata_seed_memo()
        .as_ref()
        .filter(|memo| memo.window == window)
    {
        Some(memo) => seeds.difference(&memo.seeds).cloned().collect(),
        None => seeds.clone(),
    }
}

/// 记下这些 seed 已经落过库。**只在写成功之后调**：失败的 seed 必须让下一根重试，
fn remember_seeds(window: Option<(u32, i32)>, seeds: &BTreeSet<RefU64>) {
    let Some(window) = window else {
        return;
    };
    let mut memo = cata_seed_memo();
    match memo.as_mut().filter(|memo| memo.window == window) {
        Some(memo) => memo.seeds.extend(seeds.iter().cloned()),
        None => {
            *memo = Some(CataSeedMemo {
                window,
                seeds: seeds.clone(),
            });
        }
    }
}

/// 模型根发布前的入口：根的子树名单（e3d-model DFS `visited`）→ 从文件读属性 → seed → 入库。
/// 只 warning 不拦发布（ADR-056 D1 的对偶：依赖块也不拦模型）。
/// `window` 是调用方所在的数据窗口（dbnum、会话），不在窗口里就传 `None`。
/// 本窗已经落过的 seed 不再解第二遍闭包（见 [`CataSeedMemo`]）：整根的 seed 都是老面孔时
pub async fn persist_for_design_subtree(
    project: &str,
    design_dbnum: u32,
    set: &std::sync::Arc<e3d_io::db_element::DbSet>,
    visited: &[e3d_io::refno::RefNo],
    watch_policy: &aios_increment::WatchPolicy,
    window: Option<(u32, i32)>,
) -> anyhow::Result<CataDependencyReport> {
    let mut seeds = BTreeSet::new();
    for refno in visited {
        let refno = RefU64::from_two_nums(refno.word0, refno.word1);
        if let Some(element) = crate::e3d_direct::e3d_collector::read_ele_data(set, refno)? {
            seeds.extend(seeds_from_attmap(element.att_map()));
        }
    }
    let fresh = unseen_seeds(window, &seeds);
    if fresh.is_empty() {
        return Ok(CataDependencyReport {
            seeds: seeds.len(),
            ..Default::default()
        });
    }
    let report = persist_cata_dependencies(project, design_dbnum, &fresh, watch_policy).await?;
    remember_seeds(window, &fresh);
    Ok(report)
}

/// 同一批根合起来只办一次：各根子树名单上的 seed 取并集，闭包只解一遍、定位器只建一个、库只落一回。
/// 逐根调就是把同一个闭包重解几千遍——7997 最大的 SITE 1541 根实测 45.6 s，占逐根生成那一段的四成半。
pub async fn persist_for_design_subtrees(
    project: &str,
    design_dbnum: u32,
    set: &std::sync::Arc<e3d_io::db_element::DbSet>,
    visited_by_root: &[&[e3d_io::refno::RefNo]],
    watch_policy: &aios_increment::WatchPolicy,
    window: Option<(u32, i32)>,
) -> anyhow::Result<CataDependencyReport> {
    let mut seeds = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for visited in visited_by_root {
        for refno in visited.iter() {
            let refno = RefU64::from_two_nums(refno.word0, refno.word1);
            // 相邻的根会走到同一批元素（共用的祖先、被引用的件），读过的不再读第二遍。
            if !seen.insert(refno) {
                continue;
            }
            if let Some(element) = crate::e3d_direct::e3d_collector::read_ele_data(set, refno)?
            {
                seeds.extend(seeds_from_attmap(element.att_map()));
            }
        }
    }
    let batch_fresh = unseen_seeds(window, &seeds);
    if batch_fresh.is_empty() {
        return Ok(CataDependencyReport {
            seeds: seeds.len(),
            ..Default::default()
        });
    }
    let report =
        persist_cata_dependencies(project, design_dbnum, &batch_fresh, watch_policy).await?;
    remember_seeds(window, &batch_fresh);
    Ok(report)
}

/// 一个 CATA 库已入库的依赖行数（`/health` / 回执用）。
pub async fn dependency_rows_of(dbnum: u32) -> anyhow::Result<Option<(u32, u64)>> {
    dependency_rows_of_on(&SUL_DB, dbnum).await
}

/// 同 [`dependency_rows_of`]，目标库由调用方给。
pub async fn dependency_rows_of_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<Option<(u32, u64)>> {
    #[derive(serde::Deserialize)]
    struct Row {
        sesno: Option<u32>,
        rows: Option<u64>,
    }
    let mut response = db
        .query(format!(
            "SELECT sesno, rows FROM ONLY cata_dependency_state:{dbnum};"
        ))
        .await?
        .check()?;
    let row: Option<Row> = response.take_serde(0)?;
    Ok(row.map(|row| (row.sesno.unwrap_or(0), row.rows.unwrap_or(0))))
}

/// 一次写回里 seed 的来源（回执文案）。
pub fn describe_seeds(seeds: &BTreeSet<RefU64>) -> String {
    let mut by_ref0: HashMap<u32, usize> = HashMap::new();
    for seed in seeds {
        *by_ref0.entry(seed.get_0()).or_default() += 1;
    }
    let mut parts = by_ref0.into_iter().collect::<Vec<_>>();
    parts.sort();
    parts
        .into_iter()
        .map(|(ref0, count)| format!("ref0 {ref0}: {count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// D6 的两份记忆都是进程级的：碰它们的单测串行跑，别互相清账。整库重初始化清库也会清这里的
#[cfg(test)]
static MEMO_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn memo_test_guard() -> std::sync::MutexGuard<'static, ()> {
    MEMO_TESTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

static LAZY_CATA_FALLBACK_LOCK: once_cell::sync::Lazy<tokio::sync::Mutex<()>> =
    once_cell::sync::Lazy::new(|| tokio::sync::Mutex::new(()));

#[derive(Debug, Default, Clone)]
pub struct LazyFallbackOutcome {
    pub parsed: usize,
    pub missing: usize,
}

/// 运行期惰性兜底：对未解析的 CATA refno 跑小闭包并即时落库。
pub async fn ensure_cata_refnos_parsed(
    project: &str,
    seeds: &[RefU64],
    watch_policy: &aios_increment::WatchPolicy,
) -> anyhow::Result<LazyFallbackOutcome> {
    if seeds.is_empty() {
        return Ok(LazyFallbackOutcome::default());
    }
    let _guard = LAZY_CATA_FALLBACK_LOCK.lock().await;
    let locator = InMemoryCataLocator::build_for_project(project, watch_policy).await?;
    let seeds: BTreeSet<RefU64> = seeds.iter().copied().collect();
    let rows = resolve_catalogue_rows_with(&locator, &seeds).await?;
    for (dbnum, elements) in &rows.by_dbnum {
        crate::e3d_direct::primitives::note_dependency_location(
            "dependency_write",
            Some(*dbnum),
            locator
                .file_of(*dbnum)
                .map(|(_, path)| path.display().to_string()),
            elements.len() as u64,
        );
    }
    let report = persist_resolved_rows(project, &rows, watch_policy).await?;
    crate::e3d_direct::primitives::note_dependency_progress(
        "dependency_write",
        None,
        None,
        rows.elements() as u64,
        report.elements as u64,
        report.missing as u64,
    );
    Ok(LazyFallbackOutcome {
        parsed: report.elements,
        missing: rows.manifest.missing,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refu(ref0: u64, n: u64) -> RefU64 {
        RefU64((ref0 << 32) | n)
    }

    fn design_element(spre: RefU64, catr: RefU64, name: &str) -> EleData {
        let mut ele = EleData::default();
        ele.refno = refu(24384, 1);
        let map = &mut ele.whole_attmap.attmap.map;
        map.insert("REFNO".into(), NamedAttrValue::RefU64Type(ele.refno));
        map.insert("TYPE".into(), NamedAttrValue::StringType("BRAN".into()));
        map.insert("NAME".into(), NamedAttrValue::StringType(name.into()));
        map.insert("SPRE".into(), NamedAttrValue::RefU64Type(spre));
        map.insert("CATR".into(), NamedAttrValue::RefU64Type(catr));
        map.insert("POSREF".into(), NamedAttrValue::RefU64Type(refu(24384, 9)));
        map.insert("HREF".into(), NamedAttrValue::RefU64Type(refu(24384, 8)));
        map.insert("OWNER".into(), NamedAttrValue::RefU64Type(refu(24384, 0)));
        ele
    }

    #[test]
    fn seeds_come_only_from_the_catalogue_chain_attributes() {
        let spre = refu(5052, 100);
        let catr = refu(5052, 200);
        let element = design_element(spre, catr, "/B1");
        let seeds = seeds_from_attmap(element.att_map());
        assert_eq!(seeds, BTreeSet::from([spre, catr]), "{seeds:?}");
        let all = seeds_from_elements([&element, &design_element(spre, refu(5052, 300), "/B2")]);
        assert_eq!(all.len(), 3);
    }

    /// 名单必须与 e3d-model 的护栏同源：`FILE_TABLE_REFERENCES` 里指向 CATA 的那一族 + `HSRO` / `LSRO`。
    #[test]
    fn catalogue_chain_attributes_match_e3d_model_guard() {
        let guard = include_str!("../../vendor/shared/e3d-model/tests/reference_reads_guard.rs");
        for name in CATALOGUE_CHAIN_ATTRIBUTES {
            assert!(
                guard.contains(&format!("\"{name}\"")),
                "{name} 不在 e3d-model reference_reads_guard 的名单里：两边名单必须同源"
            );
        }
        for design_side in ["POSREF", "STAREF", "ENDREF", "VXREF"] {
            assert!(
                !CATALOGUE_CHAIN_ATTRIBUTES.contains(&design_side),
                "{design_side} 指向设计侧 / 单元内，不该当 CATA seed"
            );
        }
    }

    #[test]
    fn element_from_attmap_keeps_identity_name_and_members() {
        let refno = refu(5052, 100);
        let owner = refu(5052, 10);
        let mut att = NamedAttrMap::default();
        att.map
            .insert("REFNO".into(), NamedAttrValue::RefU64Type(refno));
        att.map
            .insert("OWNER".into(), NamedAttrValue::RefU64Type(owner));
        att.map
            .insert("TYPE".into(), NamedAttrValue::StringType("SPCO".into()));
        att.map
            .insert("NAME".into(), NamedAttrValue::StringType("/SPCO-1".into()));
        let children = vec![refu(5052, 101)];
        let element = element_from_attmap(refno, att, children.clone());
        assert_eq!(element.refno, refno);
        assert_eq!(element.owner, owner);
        assert_eq!(element.name, "/SPCO-1");
        assert_eq!(element.children.iter().copied().collect::<Vec<_>>(), children);
        assert_eq!(element.att_map().get_type(), "SPCO");
    }

    /// 闭包配置只有一份：三个写入点与惰性兜底都只收 CATA（`precise()` 自带的 DESI 在这里去掉——
    /// DESI 行只能由它自己的数据窗口写），差别只在有没有「本批 DESI 库」可排除。
    #[test]
    fn closure_config_collects_only_cata_for_every_entry() {
        let precise = CataClosureConfig::precise();
        assert!(
            precise.cata_db_types.contains("DESI"),
            "前提：precise() 本身会下探 DESI"
        );

        let window = closure_config(Some(24384));
        assert_eq!(
            window.cata_db_types,
            std::collections::HashSet::from(["CATA".to_string()])
        );
        assert!(window.excluded_dbnums.contains(&24384));

        let lazy = closure_config(None);
        assert_eq!(lazy.cata_db_types, window.cata_db_types);
        assert!(lazy.excluded_dbnums.is_empty());
        assert_eq!(lazy.container_subtree_nouns, precise.container_subtree_nouns);
    }

    /// 依赖行经同一个 `element_batch` 渲染，`Fresh` 只插、`pe.dependency = true`，按 CATA dbnum 各成一组事务。
    #[test]
    fn dependency_rows_render_as_fresh_batches_flagged_dependency_per_catalogue_dbnum() {
        let mut att = NamedAttrMap::default();
        let refno = refu(5052, 100);
        att.map
            .insert("REFNO".into(), NamedAttrValue::RefU64Type(refno));
        att.map
            .insert("OWNER".into(), NamedAttrValue::RefU64Type(refu(5052, 10)));
        att.map
            .insert("TYPE".into(), NamedAttrValue::StringType("SPCO".into()));
        att.map
            .insert("NAME".into(), NamedAttrValue::StringType("/SPCO-1".into()));
        att.map
            .insert("DBNUM".into(), NamedAttrValue::IntegerType(5052));
        let mut rows = CataDependencyRows::default();
        rows.by_dbnum
            .entry(5052)
            .or_default()
            .push((184, element_from_attmap(refno, att, vec![refu(5052, 101)])));
        let rendered = render_dependency_transactions(&rows, &UdaKeyMap::empty(), WriteMode::Fresh).unwrap();
        assert_eq!(rendered.len(), 1);
        let (dbnum, sqls) = &rendered[0];
        assert_eq!(*dbnum, 5052);
        assert_eq!(sqls.len(), 1);
        let sql = &sqls[0];
        assert!(sql.contains("INSERT IGNORE INTO pe ["), "{sql}");
        assert!(sql.contains("\"dependency\": true"), "{sql}");
        assert!(sql.contains("INSERT IGNORE INTO SPCO ["), "{sql}");
        assert!(
            sql.contains("INSERT RELATION IGNORE INTO pe_owner ["),
            "{sql}"
        );
        assert!(!sql.contains("DELETE"), "Fresh 只插:\n{sql}");
        // Ref0 统计已退役（ADR-071 D6）：写事务里没有观测块。
        assert!(
            !sql.contains("dbnum_stats_state") && !sql.contains("dbnum_info_table"),
            "写事务不得再带逐笔统计观测:\n{sql}"
        );
    }

    #[tokio::test]
    async fn dependency_batches_execute_idempotently_on_mem() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("dep").use_db("fresh").await.unwrap();
        let mut rows = CataDependencyRows::default();
        for n in [100u64, 101] {
            let refno = refu(5052, n);
            let mut att = NamedAttrMap::default();
            att.map
                .insert("REFNO".into(), NamedAttrValue::RefU64Type(refno));
            att.map
                .insert("OWNER".into(), NamedAttrValue::RefU64Type(refu(5052, 10)));
            att.map
                .insert("TYPE".into(), NamedAttrValue::StringType("SCOM".into()));
            att.map.insert(
                "NAME".into(),
                NamedAttrValue::StringType(format!("/SCOM-{n}")),
            );
            att.map
                .insert("DBNUM".into(), NamedAttrValue::IntegerType(5052));
            rows.by_dbnum
                .entry(5052)
                .or_default()
                .push((184, element_from_attmap(refno, att, vec![])));
        }
        let batches = render_dependency_transactions(&rows, &UdaKeyMap::empty(), WriteMode::Fresh).unwrap();
        for _ in 0..2 {
            for (dbnum, sqls) in &batches {
                for sql in sqls {
                    crate::e3d_direct::pe_batch::execute_on(&db, sql)
                        .await
                        .unwrap();
                }
                db.query(render_dependency_state(*dbnum, 184, 2))
                    .await
                    .unwrap()
                    .check()
                    .unwrap();
            }
        }
        let mut response = db
            .query(
                "SELECT VALUE dependency FROM pe;\n\
                 SELECT VALUE NAME FROM SCOM;\n\
                 RETURN cata_dependency_state:5052.sesno;\n\
                 INFO FOR DB;",
            )
            .await
            .unwrap()
            .check()
            .unwrap();
        let flags: Vec<bool> = response.take_serde(0).unwrap();
        assert_eq!(flags, vec![true, true], "依赖行都带 dependency = true");
        let mut names: Vec<String> = response.take_serde(1).unwrap();
        names.sort();
        assert_eq!(
            names,
            vec!["/SCOM-100", "/SCOM-101"],
            "重跑不翻倍（已有行赢）"
        );
        assert_eq!(response.take_serde::<Option<i64>>(2).unwrap(), Some(184));
        // Ref0 统计已退役（ADR-071 D6）。直接查缺表在 4.x 会报错，核对 schema 即可。
        let info: serde_json::Value = response.take_serde::<Option<_>>(3).unwrap().unwrap();
        let tables = info["tables"].as_object().expect("INFO FOR DB 返回表清单");
        assert!(tables.contains_key("cata_dependency_state"));
        assert!(!tables.contains_key("dbnum_info_table"));
    }

    #[test]
    fn dependency_state_is_not_a_watermark_and_grows_monotonically() {
        let sql = render_dependency_state(5052, 184, 37);
        assert!(sql.starts_with("UPSERT cata_dependency_state:5052 SET"));
        assert!(sql.contains("sesno = math::max([sesno ?: 0, 184])"));
        assert!(sql.contains("rows = (rows ?: 0) + 37"));
        assert!(!sql.contains("dbnum_watermark"), "依赖状态不是水位");
    }

    /// 三个写入点都接了线（plan §3 D6）：数据窗口（排在 DESI 块之前，`increment_pipeline` 另有顺序钉）、
    /// 基线收尾（经同一条写者队列）、模型根发布前（独立、只 warning）。少一处就是「某条路写回的 DESI
    #[test]
    fn all_three_write_points_persist_catalogue_dependencies() {
        let pipeline = include_str!("../runtime_exec/increment_pipeline.rs")
            .split_once("async fn apply_one(")
            .expect("apply_one 还在").1;
        assert!(
            pipeline.contains("cata_dependency::resolve_dependency_rows_on("),
            "数据窗口 apply_one 必须在 Task 侧解 CATA 依赖闭包"
        );
        let sink = include_str!("../runtime_exec/window_landing/mod.rs");
        assert!(
            sink.contains("cata_dependency::persist_resolved_rows_on(")
                && sink.contains("window.cata_rows()"),
            "落库入口必须用同一个写入口把窗口产物里的 CATA 依赖行落库"
        );
        let baseline = include_str!("../versioned_db/baseline_ingest.rs");
        let compact: String = baseline.split_whitespace().collect::<Vec<_>>().join("");
        assert!(
            compact.contains("cata_dependency::resolve_dependency_rows_on(")
                && compact.contains("cata_dependency::render_dependency_transactions_unpersisted(")
                && compact.contains(".send_async(WriteJob::new(sql,"),
            "基线必须经同一条属性 lane 入库 CATA 依赖（单写者不变，ADR-077 D2）"
        );
        let publish = include_str!("../runtime_exec/model_refresh.rs");
        assert!(
            publish.contains("cata_dependency::persist_for_design_subtree("),
            "模型根发布前必须入库该根子树的 CATA 依赖"
        );
        let publish_body = publish
            .split_once("cata_dependency::persist_for_design_subtree(")
            .unwrap().1;
        assert!(
            publish_body.contains("cata_dependency_degraded") && publish_body.contains("不拦发布"),
            "模型侧的依赖块失败只 warning、不拦发布"
        );
    }

    fn seed_set(raw: &[(u32, u32)]) -> BTreeSet<RefU64> {
        raw.iter()
            .map(|(word0, word1)| RefU64::from_two_nums(*word0, *word1))
            .collect()
    }

    /// 钉的是 2026-09-10 那次实测：7997 模型阶段 2,469 次逐根调用重解重写了 387,132 行，
    #[test]
    fn the_catalogue_seed_memo_is_scoped_to_one_data_window() {
        let _guard = memo_test_guard();
        forget_persisted_catalogue_rows(ForgetScope::Everything);
        let window = Some((7997, 160));
        let first = seed_set(&[(24381, 1), (24381, 2)]);
        assert_eq!(unseen_seeds(window, &first), first, "第一根：全都是新的");
        remember_seeds(window, &first);
        assert!(
            unseen_seeds(window, &first).is_empty(),
            "同一窗里的第二根：老面孔一个都不该再解"
        );
        assert_eq!(unseen_seeds(window, &seed_set(&[(24381, 2), (24381, 3)])), seed_set(&[(24381, 3)]), "混着新老 seed 时只解新的那些");
        assert_eq!(
            unseen_seeds(Some((7997, 161)), &first),
            first,
            "换一版目标就是另一窗：记忆不跨窗"
        );
        assert_eq!(unseen_seeds(None, &first), first, "没有窗口就不吃记忆");
        remember_seeds(None, &first);
        assert_eq!(unseen_seeds(None, &first), first, "也记不进去");

        forget_persisted_catalogue_rows(ForgetScope::Everything);
        assert_eq!(unseen_seeds(window, &first), first, "作废之后回到「什么都不知道」");
    }

    #[test]
    fn the_catalogue_seed_memo_records_only_after_a_successful_write() {
        let body = include_str!("cata_dependency.rs")
            .split_once("pub async fn persist_for_design_subtree(")
            .expect("模型根发布的入口还在").1;
        let persisted = body
            .find("persist_cata_dependencies(project, design_dbnum, &fresh, watch_policy)")
            .expect("落库那一句还在");
        let remembered = body
            .find("remember_seeds(window, &fresh)")
            .expect("记忆那一句还在");
        assert!(
            persisted < remembered,
            "remember_seeds 必须排在落库之后：写失败的 seed 要让下一根重试"
        );
        assert!(
            body[..persisted].contains("if fresh.is_empty()"),
            "整根都是老 seed 时必须直接返回——不建定位器、不解闭包、不发事务"
        );
    }

    fn catalogue_rows(dbnum: u32, sesno: u32, count: u64) -> CataDependencyRows {
        let mut rows = CataDependencyRows::default();
        for n in 0..count {
            let refno = refu(dbnum as u64, 100 + n);
            let mut att = NamedAttrMap::default();
            att.map
                .insert("REFNO".into(), NamedAttrValue::RefU64Type(refno));
            att.map.insert(
                "OWNER".into(),
                NamedAttrValue::RefU64Type(refu(dbnum as u64, 10)),
            );
            att.map
                .insert("TYPE".into(), NamedAttrValue::StringType("SCOM".into()));
            att.map.insert(
                "NAME".into(),
                NamedAttrValue::StringType(format!("/SCOM-{dbnum}-{n}")),
            );
            att.map
                .insert("DBNUM".into(), NamedAttrValue::IntegerType(dbnum as i32));
            rows.by_dbnum
                .entry(dbnum)
                .or_default()
                .push((sesno, element_from_attmap(refno, att, vec![])));
        }
        rows
    }

    async fn dependency_facts(db: &Surreal<Any>, dbnum: u32) -> (usize, i64) {
        let mut response = db
            .query(format!(
                "SELECT VALUE record::id(id) FROM pe WHERE dependency = true;\n\
                 RETURN cata_dependency_state:{dbnum}.rows;"
            ))
            .await
            .unwrap()
            .check()
            .unwrap();
        let ids: Vec<String> = response.take_serde(0).unwrap();
        let state: Option<i64> = response.take_serde(1).unwrap();
        (ids.len(), state.unwrap_or(0))
    }

    /// D6：同一份行连落两次，第二次一笔事务都不发——`Fresh` 是 `INSERT IGNORE`，行在库里
    /// 本来就是 no-op，memo 把这个 no-op 提前到进程里：省的是渲染、SQL 字节与事务往返。
    #[tokio::test]
    async fn rows_that_are_already_in_the_database_are_not_sent_a_second_time() {
        let _guard = memo_test_guard();
        forget_persisted_catalogue_rows(ForgetScope::Everything);
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("dep").use_db("memo").await.unwrap();
        let uda_keys = UdaKeyMap::empty();
        let rows = catalogue_rows(5052, 184, 2);

        let first = land_dependency_rows_on(&db, &rows, &uda_keys)
            .await
            .unwrap();
        assert_eq!(first.elements, 2);
        assert_eq!(first.skipped_persisted, 0, "第一次谁都不认识");
        assert_eq!(first.transactions, 1);
        assert!(first.sql_bytes > 0);
        assert_eq!(dependency_facts(&db, 5052).await, (2, 2));

        let second = land_dependency_rows_on(&db, &rows, &uda_keys)
            .await
            .unwrap();
        assert_eq!(second.elements, 2, "闭包账不摘：这一批仍然依赖这 2 行");
        assert_eq!(second.skipped_persisted, 2);
        assert_eq!(second.transactions, 0, "一笔事务都不发");
        assert_eq!(second.sql_bytes, 0, "一个字节都不渲");
        assert_eq!(
            dependency_facts(&db, 5052).await,
            (2, 2),
            "数据面一动不动：行不翻倍、状态行的 rows 也不加第二遍"
        );

        // 目录文件前移 = 新 sesno：memo 认不出，整库照常重发。
        let moved = catalogue_rows(5052, 185, 2);
        let third = land_dependency_rows_on(&db, &moved, &uda_keys)
            .await
            .unwrap();
        assert_eq!(third.skipped_persisted, 0, "换了 sesno 就不是同一版");
        assert_eq!(third.transactions, 1);
    }

    #[tokio::test]
    async fn the_persisted_memo_records_only_after_every_transaction_of_that_dbnum_succeeded() {
        let _guard = memo_test_guard();
        forget_persisted_catalogue_rows(ForgetScope::Everything);
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("dep").use_db("memo_fail").await.unwrap();
        let uda_keys = UdaKeyMap::empty();
        let rows = catalogue_rows(5052, 184, 2);

        db.query("DEFINE FIELD dependency ON pe TYPE int;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let failed = land_dependency_rows_on(&db, &rows, &uda_keys).await;
        assert!(failed.is_err(), "写不进去必须上浮");

        db.query("REMOVE FIELD dependency ON pe;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let retried = land_dependency_rows_on(&db, &rows, &uda_keys)
            .await
            .unwrap();
        assert_eq!(retried.skipped_persisted, 0, "上一次是失败的，这两行一个都不许被记成已落库");
        assert_eq!(retried.transactions, 1);
        assert_eq!(dependency_facts(&db, 5052).await, (2, 2));

        let body = include_str!("cata_dependency.rs")
            .split_once("async fn land_dependency_rows_on(")
            .expect("落库那一段还在").1;
        let executed = body
            .find("pe_batch::execute_on(db, sql)")
            .expect("执行那一句");
        let remembered = body
            .find("remember_persisted_rows(*dbnum, batch)")
            .expect("记忆那一句");
        assert!(
            executed < remembered,
            "remember_persisted_rows 必须排在 execute_on 之后"
        );
    }

    #[test]
    fn persisted_rows_are_dropped_from_rendering_but_not_from_the_closure_account() {
        let _guard = memo_test_guard();
        forget_persisted_catalogue_rows(ForgetScope::Everything);
        let mut rows = catalogue_rows(5052, 184, 2);
        for (dbnum, elements) in catalogue_rows(7002, 98, 1).by_dbnum {
            rows.by_dbnum.insert(dbnum, elements);
        }
        rows.manifest.missing = 3;
        let all = render_dependency_transactions_unpersisted(&rows, &UdaKeyMap::empty(), WriteMode::Fresh).unwrap();
        assert_eq!(all.by_dbnum.len(), 2);
        assert_eq!(all.skipped, 0);

        // 把 5052 那一库记成已落库。
        let (dbnum, batch) = &all.by_dbnum[0];
        assert_eq!(*dbnum, 5052);
        remember_persisted_rows(*dbnum, batch);

        let left = render_dependency_transactions_unpersisted(
            &rows,
            &UdaKeyMap::empty(),
            WriteMode::Fresh,
        )
        .unwrap();
        assert_eq!(left.skipped, 2);
        assert_eq!(
            left.by_dbnum
                .iter()
                .map(|(dbnum, _)| *dbnum)
                .collect::<Vec<_>>(),
            vec![7002],
            "摘光的库整个不出现：不渲事务，也不发状态行"
        );
        assert_eq!(rows.elements(), 3, "闭包账不摘");
        assert_eq!(rows.manifest.missing, 3, "缺失账也不摘");
    }

    /// `delete_dbnum_fast`（全部）。少一处，记忆就会在库已经变了之后继续说「写过了」。
    #[test]
    fn a_moved_catalogue_and_a_wipe_both_forget_the_memo() {
        let _guard = memo_test_guard();
        forget_persisted_catalogue_rows(ForgetScope::Everything);
        let rendered = |rows: &CataDependencyRows| {
            render_dependency_transactions_unpersisted(rows, &UdaKeyMap::empty(), WriteMode::Fresh)
                .unwrap()
        };
        let cata = catalogue_rows(5052, 184, 2);
        let neighbour = catalogue_rows(7002, 98, 1);
        remember_persisted_rows(5052, &rendered(&cata).by_dbnum[0].1);
        remember_persisted_rows(7002, &rendered(&neighbour).by_dbnum[0].1);

        forget_persisted_catalogue_rows(ForgetScope::Catalogue(5052));
        assert_eq!(rendered(&cata).skipped, 0, "前移的那一库整库忘掉");
        assert_eq!(rendered(&neighbour).skipped, 1, "邻库不受牵连");

        forget_persisted_catalogue_rows(ForgetScope::Everything);
        assert_eq!(rendered(&neighbour).skipped, 0, "wipe 之后谁都不认识");

        let refresh = include_str!("cata_dependency.rs")
            .split_once("pub async fn refresh_moved_catalogues_on(")
            .expect("前移刷新还在")
            .1
            .split_once("\npub use aios_increment::phase::CatalogueDependencyRefreshReport")
            .expect("前移刷新的边界").0;
        assert!(
            refresh.contains("forget_persisted_catalogue_rows(ForgetScope::Catalogue(dbnum))"),
            "Replace / 墓碑之后必须忘掉那一库"
        );
        let wipe = include_str!("../runtime_exec/fast_delete.rs")
            .split_once("pub(crate) async fn wipe_dbnum_for_reinit(")
            .expect("wipe 入口还在").1;
        assert!(
            wipe.contains("forget_persisted_catalogue_rows(")
                && wipe.contains("ForgetScope::Everything"),
            "清库之后必须整份忘掉"
        );
        // 运维口 `DELETE /dbnums/{dbnum}`：同样清行，同样得忘——删的若是目录库，别的任务会因
        // memo 跳过它的依赖行不发；投影里那个库的根也一并清掉。
        let delete = include_str!("../runtime_exec/fast_delete.rs")
            .split_once("pub async fn delete_dbnum_fast(")
            .expect("delete_dbnum_fast 还在")
            .1
            .split_once("pub(crate) async fn wipe_dbnum_for_reinit(")
            .expect("delete_dbnum_fast 排在 wipe 之前")
            .0;
        assert!(
            delete.contains("forget_persisted_catalogue_rows(")
                && delete.contains("ForgetScope::Everything"),
            "整库删除之后必须整份忘掉: {delete}"
        );
        assert!(
            delete.contains("projection_removal::clear_dbnum(dbnum,"),
            "整库删除之后投影里那个库也得清（走删除入口）: {delete}"
        );
    }

    /// 重复的 id 会让 `INSERT IGNORE` 的「已有行赢」在同一笔里自己跟自己较劲。
    #[test]
    fn a_dependency_transaction_never_lists_one_refno_twice() {
        let rows = catalogue_rows(5052, 184, 3);
        let rendered = render_dependency_transactions(&rows, &UdaKeyMap::empty(), WriteMode::Fresh).unwrap();
        for (_, sqls) in &rendered {
            for sql in sqls {
                for n in 0..3u64 {
                    let id = format!("pe:{}", refu(5052, 100 + n));
                    assert_eq!(
                        sql.matches(&format!("\"id\": {id}")).count()
                            + sql.matches(&format!("id: {id}")).count(),
                        1,
                        "{id} 在一笔事务里只该出现一次:\n{sql}"
                    );
                }
            }
        }
    }

    #[test]
    fn missing_closure_entries_are_reported_not_swallowed() {
        let report = CataDependencyReport {
            missing: 2,
            missing_samples: vec!["a".into(), "b".into()],
            ..Default::default()
        };
        assert!(report.warning(8000).unwrap().contains("2 个 refno"));
        assert!(CataDependencyReport::default().warning(8000).is_none());
    }

    /// D7：差分不可用退化成整库重渲时必须点名 `cata_dependency_full_refresh`；正常前移不出声。
    #[test]
    fn a_degraded_catalogue_refresh_is_named_in_the_warning() {
        let quiet = CataDependencyReport {
            refreshed: vec![CatalogueRefresh {
                dbnum: 5052,
                base_sesno: 184,
                target_sesno: 185,
                changed: 1,
                refreshed: 3,
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(quiet.warning(8000).is_none(), "正常前移不是告警");
        let degraded = CataDependencyReport {
            refreshed: vec![CatalogueRefresh {
                dbnum: 5052,
                base_sesno: 100,
                target_sesno: 185,
                full_refresh: true,
                degraded_reason: Some("会话不在链上".into()),
                refreshed: 4000,
                ..Default::default()
            }],
            ..Default::default()
        };
        let warning = degraded.warning(8000).unwrap();
        assert!(
            warning.contains("cata_dependency_full_refresh"),
            "{warning}"
        );
        assert!(
            warning.contains("5052") && warning.contains("100→185"),
            "{warning}"
        );
    }

    #[test]
    fn moved_catalogue_rows_are_rendered_with_replace_and_keep_the_flag() {
        let mut att = NamedAttrMap::default();
        let refno = refu(5052, 100);
        att.map
            .insert("REFNO".into(), NamedAttrValue::RefU64Type(refno));
        att.map
            .insert("OWNER".into(), NamedAttrValue::RefU64Type(refu(5052, 10)));
        att.map
            .insert("TYPE".into(), NamedAttrValue::StringType("SCOM".into()));
        att.map
            .insert("DBNUM".into(), NamedAttrValue::IntegerType(5052));
        let mut rows = CataDependencyRows::default();
        rows.by_dbnum
            .entry(5052)
            .or_default()
            .push((185, element_from_attmap(refno, att, vec![])));
        let rendered = render_dependency_transactions(&rows, &UdaKeyMap::empty(), WriteMode::Replace).unwrap();
        let sql = &rendered[0].1[0];
        assert!(
            sql.contains("type::record('SCOM', '5052_100')"),
            "旧 noun 行先删: {sql}"
        );
        assert!(
            sql.contains("ON DUPLICATE KEY UPDATE"),
            "pe 行原地替换: {sql}"
        );
        assert!(sql.contains("dependency = $input.dependency"), "{sql}");
        assert!(sql.contains("\"dependency\": true"), "{sql}");
    }

    #[test]
    fn a_quiet_dependency_refresh_says_nothing_and_a_moved_one_reports_totals_and_failures() {
        let quiet = CatalogueDependencyRefreshReport { candidates: 3, elapsed_ms: 2,..Default::default() };
        assert!(quiet.is_quiet());
        assert!(quiet.banner_line().is_none(), "候选有、没前移、没失败：不出声");
        let moved = CatalogueDependencyRefreshReport {
            candidates: 3,
            refreshed: vec![
                CatalogueRefresh {
                    dbnum: 5052,
                    base_sesno: 184,
                    target_sesno: 185,
                    changed: 4,
                    refreshed: 3,
                    tombstoned: 1,
                    ..Default::default()
                },
                CatalogueRefresh {
                    dbnum: 7000,
                    base_sesno: 100,
                    target_sesno: 263,
                    full_refresh: true,
                    degraded_reason: Some("会话不在链上".into()),
                    refreshed: 4000,
                    ..Default::default()
                },
            ],
            elapsed_ms: 40,
            ..Default::default()
        };
        let line = moved.banner_line().expect("前移了要出声");
        assert!(line.contains("3 个候选库"), "{line}");
        assert!(line.contains("[5052, 7000]"), "{line}");
        assert!(
            line.contains("刷新 4003 行") && line.contains("墓碑 1"),
            "{line}"
        );
        assert!(
            line.contains("[7000]") && line.contains("cata_dependency_full_refresh"),
            "退化库要点名: {line}"
        );
        let failed = CatalogueDependencyRefreshReport {
            candidates: 2,
            errors: vec!["7000: build CATA locator for dependency refresh: boom".into()],
            ..Default::default()
        };
        let line = failed.banner_line().expect("失败要出声");
        assert!(
            line.contains("1 个库没跑成") && line.contains("7000:") && line.contains("未知不是零"),
            "{line}"
        );
    }

    /// （启动的 `StartupReconcile`、运行期的 `/health.catalogue_reconcile`）都带上这份账。
    #[test]
    fn the_catalogue_reconcile_refreshes_dependency_rows_after_scheduling_roots_and_exposes_it() {
        // 目录版本核对自 ADR-071 S4 起住在 `model_coverage.rs`（排的是带根名单的 ModelOnly 任务，
        // 不再写 pending 行）；启动那个出口自 S5a 起住在 `startup_reconcile.rs`。
        let pending = include_str!("../model/coverage/reconcile.rs").replace("\r\n", "\n");
        let both = format!(
            "{pending}\n{}",
            include_str!("../runtime_exec/startup_reconcile.rs").replace("\r\n", "\n")
        );
        let reconcile = pending
            .split_once("async fn reconcile_catalogue_versions(")
            .expect("reconcile exists").1;
        let reconcile = &reconcile[..reconcile.find("\n}\n").expect("函数体收尾")];
        let stamps = reconcile
            .find("reconcile_published_root_stamps(increment).await")
            .expect("先做模型面那一半（点名 → 收窗 → 反查排工）");
        let refresh = reconcile
            .find("cata_dependency::refresh_dependency_rows_of_moved_catalogues(")
            .expect("再做数据面那一半");
        assert!(stamps < refresh, "排完根之后再前移依赖行");
        assert!(
            !reconcile.contains("stale") && !reconcile.contains("if "),
            "数据面那一半不看模型面的过期名单、不带条件——两半各自对文件: {reconcile}"
        );
        // 解构末尾的 `..` 是 GitHub #47 按目录文件分组时加的私有格（`unreadable_dbnums`），不上回执。
        for probe in [
            "dependency_refresh,\n            ..\n        } = reconcile;",
            "catalogue_dependency_refresh: dependency_refresh,",
            "dependency_refresh: catalogue_dependency_refresh,\n        ..\n    } = reconcile_catalogue_versions(increment).await;",
            "coverage.reconcile.catalogue_dependency_refresh = catalogue_dependency_refresh;",
            "        catalogue_cascade,\n        catalogue_dependency_refresh,\n    };",
        ] {
            // 是 `};`。现在这两行仍然相邻（startup_reconcile.rs:648-649），但后面还有
            // `generator_stale_dbnums`，所以带 `};` 的整段对不上。判据改成两者都在、且
            if probe == "        catalogue_cascade,\n        catalogue_dependency_refresh,\n    };"
            {
                let cascade = both
                    .find("        catalogue_cascade,\n")
                    .expect("运行期出口要带上目录级联那一格");
                let refresh = both
                    .find("        catalogue_dependency_refresh,\n")
                    .expect("两个出口都要带上这份账：找不到 catalogue_dependency_refresh");
                assert!(cascade < refresh, "依赖行账排在目录级联之后：cascade={cascade} refresh={refresh}");
                continue;
            }
            assert!(both.contains(probe), "两个出口都要带上这份账：找不到 {probe:?}");
        }
        assert!(
            both.contains("self.catalogue_dependency_refresh.banner_line()")
                && both.contains("catalogue_dependency_refresh.banner_line() {"),
            "运行期横幅与启动横幅都要给数据面那一半一行"
        );

        let this = include_str!("cata_dependency.rs").replace("\r\n", "\n");
        let body = this
            .split_once("pub async fn refresh_dependency_rows_of_moved_catalogues(")
            .expect("入口存在").1;
        let body = &body[..body.find("\n}\n").expect("函数体收尾")];
        assert!(
            body.contains("dependency_state_dbnums_on(&SUL_DB).await"),
            "候选来自 cata_dependency_state"
        );
        assert!(
            body.contains("refresh_moved_catalogues(project, [dbnum], &uda_keys, watch_policy).await")
                && body.contains("Err(error) => report.errors.push("),
            "逐库调用，一库失败记账、不挡别的库: {body}"
        );
    }

    /// 文件扫描出来的定位器（对拍 oracle 用）：`ref0 → dbnum` 走 e3d-io 的 `RefNo::dbno` 公式，
    /// `dbnum → (类型, 文件)` 来自 e3d-model `DirectoryDbResolver` 的扫描表；没有 SurrealDB。
    struct FileLocator {
        project: String,
        dbs: HashMap<u32, (String, std::path::PathBuf)>,
    }

    impl CataDbLocator for FileLocator {
        fn dbnum_of_ref0(&self, ref0: u32) -> Option<u32> {
            let dbnum = e3d_io::refno::RefNo::new(ref0, 0).dbno();
            self.dbs.contains_key(&dbnum).then_some(dbnum)
        }

        fn db_type_of(&self, dbnum: u32) -> Option<String> {
            self.dbs.get(&dbnum).map(|(db_type, _)| db_type.clone())
        }

        fn file_of(&self, dbnum: u32) -> Option<(String, std::path::PathBuf)> {
            self.dbs
                .get(&dbnum)
                .map(|(_, path)| (self.project.clone(), path.clone()))
        }
    }

    /// 前移刷新的候选名单从调用方给的库读：升序去重，缺 `dbnum` 的行跳过。
    #[tokio::test]
    async fn dependency_state_candidates_come_from_the_given_database() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("dep").use_db("state_candidates").await.unwrap();
        db.query(
            "CREATE cata_dependency_state:7002 SET dbnum = 7002, sesno = 5; \
             CREATE cata_dependency_state:again SET dbnum = 7002, sesno = 6; \
             CREATE cata_dependency_state:7001 SET dbnum = 7001, sesno = 3; \
             CREATE cata_dependency_state:orphan SET sesno = 1;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        assert_eq!(
            dependency_state_dbnums_on(&db).await.unwrap(),
            vec![7001, 7002]
        );
    }

    #[test]
    fn dependency_rows_resolve_against_the_given_database() {
        // 建 locator 的收尾会 flush_on 进程级解析失败账本，和 parse_error 的测试共用一把锁。
        crate::store_ops::parse_error::with_ledger_locked(async {
            let db = surrealdb::engine::any::connect("mem://").await.unwrap();
            db.use_ns("dep").use_db("rows_on").await.unwrap();
            crate::store_ops::embedded_surql::define_test_tables(&db).await;
            let mut option = DbOption::default();
            option.project_path = String::new();
            option.project_name = format!("Q5DepRowsOn{}", std::process::id());
            option.mdb_name = format!("Q5DEPROWSON-{}", std::process::id());
            option.project_dirs = None;
            let seeds = BTreeSet::from([refu(7600, 1), refu(7600, 2)]);

            let rows = resolve_dependency_rows_on(
                &db,
                &option,
                &option.project_name,
                1112,
                &seeds,
                &aios_increment::WatchPolicy::unrestricted(),
            )
            .await
            .expect("空任务库解出来是全 missing，不是错误");
            assert_eq!(rows.manifest.missing, seeds.len());
            assert!(rows.manifest.by_dbnum.is_empty());
        });
    }

    #[test]
    fn refreshing_moved_catalogues_builds_its_locator_on_the_given_database() {
        use crate::model_domain::cata_closure;
        // 建 locator 要 flush 账本，和 parse_error 的测试共用一把锁。
        crate::store_ops::parse_error::with_ledger_locked(async {
            let db = surrealdb::engine::any::connect("mem://").await.unwrap();
            db.use_ns("dep").use_db("refresh_on").await.unwrap();
            crate::store_ops::embedded_surql::define_test_tables(&db).await;
            let mut option = DbOption::default();
            option.project_path = String::new();
            option.project_name = format!("Q5DepRefreshOn{}", std::process::id());
            option.mdb_name = format!("Q5DEPREFRESHON-{}", std::process::id());
            option.project_dirs = None;

            let refreshed = refresh_moved_catalogues_on(
                &db,
                &option,
                &option.project_name,
                [7600],
                &UdaKeyMap::empty(),
                &aios_increment::WatchPolicy::unrestricted(),
            )
            .await
            .expect("空任务库上没入过依赖行，什么都不刷，不是错误");
            assert!(refreshed.is_empty());
            assert!(
                !cata_closure::project_locator_cached(&option.project_name).await,
                "任务库上建的 locator 不得写进进程级缓存"
            );
        });
    }

    async fn owner_edges_in_db(
        db: &Surreal<Any>,
        owner: RefU64,
        slot: usize,
    ) -> (i64, Option<String>) {
        #[derive(serde::Deserialize)]
        struct Count {
            n: i64,
        }
        let mut response = db
            .query(format!(
                "SELECT count() AS n FROM pe_owner:[pe:{owner}, NONE]..=[pe:{owner}, ..] GROUP ALL;\n\
                 SELECT VALUE in FROM pe_owner:[pe:{owner}, {slot}];"
            ))
            .await
            .unwrap()
            .check()
            .unwrap();
        let count: Vec<Count> = response.take_serde(0).unwrap();
        let at_slot: Vec<aios_surreal_compat::Thing> = response.take_serde(1).unwrap();
        (
            count.first().map_or(0, |row| row.n),
            at_slot.first().map(aios_surreal_compat::record_id_raw),
        )
    }

    /// gen-model #155：依赖闭包沿属主链带进来的目录属主，名下的成员比一笔事务装得下的还多（MDS 支吊架目录
    /// 7320 的 `CATE /ATTA-FT03` 有 10,920 个 `SCOM`，闭包只用到其中几个，属主却带着整份成员表）。此前这一库的行
    /// 渲不出来——`CATA 依赖闭包失败: single element 15512_5547 exceeds the data transaction limits`——设计库的
    #[tokio::test]
    async fn a_catalogue_owner_with_more_members_than_one_transaction_holds_still_lands() {
        const MEMBERS: u64 = 5_200;
        let limits = crate::options::data_tx_limits();
        if limits.max_write_rows >= MEMBERS {
            eprintln!(
                "skip: 这份配置把一笔事务的写行上限调到了 {}，{MEMBERS} 个成员的属主一笔就装得下",
                limits.max_write_rows
            );
            return;
        }
        let _guard = memo_test_guard();
        forget_persisted_catalogue_rows(ForgetScope::Everything);
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("dep").use_db("oversize_owner").await.unwrap();
        let uda_keys = UdaKeyMap::empty();
        let catalogue_element = |refno: RefU64, noun: &str, name: &str, children: Vec<RefU64>| {
            let mut att = NamedAttrMap::default();
            att.map
                .insert("REFNO".into(), NamedAttrValue::RefU64Type(refno));
            att.map
                .insert("TYPE".into(), NamedAttrValue::StringType(noun.into()));
            att.map
                .insert("NAME".into(), NamedAttrValue::StringType(name.into()));
            att.map
                .insert("DBNUM".into(), NamedAttrValue::IntegerType(7320));
            element_from_attmap(refno, att, children)
        };
        let cate = refu(15512, 5547);
        let members: Vec<RefU64> = (0..MEMBERS).map(|n| refu(15512, 100_000 + n)).collect();
        let mut rows = CataDependencyRows::default();
        rows.by_dbnum.insert(
            7320,
            vec![
                (
                    14,
                    catalogue_element(cate, "CATE", "/ATTA-FT03", members.clone()),
                ),
                (14, catalogue_element(members[0], "SCOM", "/FT03-1", vec![])),
                (14, catalogue_element(members[1], "SCOM", "/FT03-2", vec![])),
            ],
        );
        let report = land_dependency_rows_on(&db, &rows, &uda_keys)
            .await
            .expect("成员再多也只是多写几笔，不是这一库落不了的理由");
        assert_eq!(report.elements, 3);
        assert!(report.transactions >= 3, "属主的边至少分两笔，加上别的元素：{} 笔", report.transactions);
        assert_eq!(dependency_facts(&db, 7320).await, (3, 3));
        let last = MEMBERS as usize - 1;
        assert_eq!(
            owner_edges_in_db(&db, cate, last).await,
            (MEMBERS as i64, Some(members[last].to_pe_key())),
            "边一条不少，最后一个槽位上是最后一个成员"
        );
        assert_eq!(
            owner_edges_in_db(&db, cate, 0).await.1,
            Some(members[0].to_pe_key())
        );
        let again = land_dependency_rows_on(&db, &rows, &uda_keys)
            .await
            .unwrap();
        assert_eq!((again.skipped_persisted, again.transactions), (3, 0));
    }

    /// `AvevaCatalogue\acp000`；同号多份时工程目录下那份赢。与 [`live_ams_fixture`] 同一种建法。
    /// 语料或模板不在本机 → `None`。
    fn live_project_locator(
        project_dir: &std::path::Path,
    ) -> Option<(
        std::sync::Arc<e3d_model::db_discovery::DirectoryDbResolver>,
        FileLocator,
        std::path::PathBuf,
    )> {
        use std::path::Path;
        use e3d_model::db_discovery::DirectoryDbResolver;

        use crate::e3d_direct::direct_store::DirectSchema;

        if !project_dir.is_dir() {
            return None;
        }
        let template_dir = DirectSchema::template_dir_from_env().ok()?.to_path_buf();
        let mut dirs = vec![project_dir.to_path_buf()];
        if let Some(projects) = project_dir.parent().and_then(Path::parent) {
            let acp = projects.join("AvevaCatalogue").join("acp000");
            if acp.is_dir() && acp != project_dir {
                dirs.push(acp);
            }
        }
        let resolver = std::sync::Arc::new(DirectoryDbResolver::scan(&dirs, &template_dir).ok()?);
        let mut dbs: HashMap<u32, (String, std::path::PathBuf)> = HashMap::new();
        for db in resolver.discovered() {
            if db.ext_no > 1 {
                continue;
            }
            let in_project = db.file.starts_with(project_dir);
            match dbs.get(&db.dbno) {
                Some((_, existing)) if existing.starts_with(project_dir) && !in_project => {}
                _ => {
                    dbs.insert(db.dbno, (db.db_type.clone(), db.file.clone()));
                }
            }
        }
        let project = project_dir
            .parent()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        Some((resolver, FileLocator { project, dbs }, template_dir))
    }

    /// （`baseline_ingest`：每块 `seeds_from_elements`）。返回 `(dbnum, seeds, 读到的元素数, 读不出的元素数)`。
    fn live_library_seeds(
        resolver: &std::sync::Arc<e3d_model::db_discovery::DirectoryDbResolver>,
        template_dir: &std::path::Path,
        file: &std::path::Path,
    ) -> anyhow::Result<(u32, BTreeSet<RefU64>, usize, usize)> {
        use std::sync::Arc;
        use e3d_io::db_element::{DbFilePin, DbFileResolver, DbSet, template_file_for};
        use e3d_io::engine::{ReadOnlyEngine, ScanTier};
        use e3d_model::db_discovery::DirectoryDbResolver;
        use crate::e3d_direct::e3d_collector::read_ele_data;
        struct Shared(Arc<DirectoryDbResolver>);
        impl DbFileResolver for Shared {
            fn resolve(&self, dbno: u32) -> Option<DbFilePin> {
                self.0.resolve(dbno)
            }
        }
        let failed = |what: &str, error: &dyn std::fmt::Display| {
            anyhow::anyhow!("{what} {}: {error}", file.display())
        };
        let set = Arc::new(
            DbSet::with_attlib_file_and_resolver(
                template_dir.join("attlib.dat"),
                Box::new(Shared(resolver.clone())),
            )
            .map_err(|error| failed("attlib", &error))?,
        );
        let dbnum = set
            .add_db(DbFilePin {
                file: file.to_path_buf(),
                template: template_file_for(template_dir, "DESI")
                    .map_err(|error| failed("DESI template", &error))?,
                db_type: Some("DESI".into()),
                sesno: None,
            })
            .map_err(|error| failed("pin", &error))?;
        let mut engine = ReadOnlyEngine::open(file).map_err(|error| failed("open", &error))?;
        let refnos: Vec<e3d_io::refno::RefNo> = engine
            .scan_elements(ScanTier::Header)
            .map_err(|error| failed("scan", &error))?
            .filter_map(|scanned| scanned.ok())
            .map(|scanned| scanned.refno)
            .collect();
        drop(engine);
        let mut seeds = BTreeSet::new();
        let (mut read, mut unreadable) = (0usize, 0usize);
        for refno in refnos {
            match read_ele_data(&set, RefU64::from_two_nums(refno.word0, refno.word1)) {
                Ok(Some(element)) => {
                    read += 1;
                    seeds.extend(seeds_from_attmap(element.att_map()));
                }
                Ok(None) => {}
                Err(_) => unreadable += 1,
            }
        }
        Ok((dbnum, seeds, read, unreadable))
    }

    fn widest_owner(rows: &CataDependencyRows) -> Option<(RefU64, String, usize)> {
        rows.by_dbnum
            .values()
            .flatten()
            .map(|(_, element)| {
                (element.refno, element.att_map().get_type(), element.children.iter().count())
            })
            .max_by_key(|(_, _, members)| *members)
    }

    /// 真库（gen-model #155；语料或模板不在本机就跳过）：APS 支撑库 250104 的 CATA 依赖闭包照缺省上限落库。
    /// 这本库的支撑件指着 MDS 支吊架目录 7320；闭包沿属主链把 `CATE /ATTA-FT03`（15512/5547）带进来，它名下
    /// 10,920 个 `SCOM`。此前这一步渲不出来（`single element 15512_5547 exceeds the data transaction limits`），
    #[test]
    fn live_aps250104_dependency_closure_renders_under_the_default_limits() {
        live_aps250104_dependency_closure(false);
    }

    fn live_aps250104_dependency_closure(land: bool) {
        let file =
            std::path::PathBuf::from(std::env::var("AIOS_155_DESIGN_FILE").unwrap_or_else(|_| {
                r"D:\AVEVA\Projects\E3D3.1\AvevaPlantSample\aps000\aps250104_0001".into()
            }));
        let Some((resolver, locator, template_dir)) = file
            .parent()
            .filter(|_| file.is_file())
            .and_then(live_project_locator)
        else {
            eprintln!("skip: 语料或 E3D 模板不在本机（{}）", file.display());
            return;
        };
        // 闭包解析会动进程级的解析失败账本：与 parse_error 的测试共用一把锁。
        crate::store_ops::parse_error::with_ledger_locked(async {
            let started = std::time::Instant::now();
            let (design_dbnum, seeds, read, unreadable) =
                live_library_seeds(&resolver, &template_dir, &file).expect("读设计库");
            assert_eq!(unreadable, 0, "设计库里有读不出的元素");
            assert!(!seeds.is_empty(), "{read} 个元素一个目录引用都没有？");
            let seeds_ms = started.elapsed().as_millis();

            let db = surrealdb::engine::any::connect("mem://").await.unwrap();
            db.use_ns("dep").use_db("live_250104").await.unwrap();
            let rows =
                resolve_rows_with_config(&db, &locator, closure_config(Some(design_dbnum)), &seeds)
                    .await
                    .expect("resolve the dependency closure");
            let (widest, noun, members) = widest_owner(&rows).expect("闭包不空");
            let limits = aios_increment::tx_limits::DataTxLimits::default();
            assert!(
                members as u64 > limits.max_write_rows,
                "前提：这本库的闭包里有一个成员数超过缺省写行上限的属主；现在最多的是 {noun} {widest}：{members}"
            );
            let in_closure: std::collections::HashSet<RefU64> = rows
                .by_dbnum
                .values()
                .flatten()
                .map(|(_, element)| element.refno)
                .collect();
            let (mut member_edges, mut edges_to_closure_rows, mut oversize_owners) =
                (0usize, 0usize, 0usize);
            for (_, element) in rows.by_dbnum.values().flatten() {
                let count = element.children.iter().count();
                member_edges += count;
                edges_to_closure_rows += element
                    .children
                    .iter()
                    .filter(|child| in_closure.contains(*child))
                    .count();
                oversize_owners += usize::from(count as u64 + 2 > limits.max_write_rows);
            }
            let render_started = std::time::Instant::now();
            let rendered = render_dependency_transactions(&rows, &UdaKeyMap::empty(), WriteMode::Fresh)
                .expect("成员再多也渲得出来——此前就是这一步报 single element … exceeds the data transaction limits");
            let render_ms = render_started.elapsed().as_millis();
            let transactions: Vec<&String> =
                rendered.iter().flat_map(|(_, sqls)| sqls.iter()).collect();
            let largest = transactions.iter().map(|sql| sql.len()).max().unwrap_or(0);
            assert!(largest <= limits.max_bytes, "最大的一笔事务 {largest} 字节，超过上限 {}", limits.max_bytes);
            let mut by_size = transactions.clone();
            by_size.sort_by_key(|sql| std::cmp::Reverse(sql.len()));
            for sql in by_size.iter().take(3) {
                let rows_in_tx =
                    aios_increment::statement_check::estimate_write_rows(sql).unwrap();
                assert!(rows_in_tx <= limits.max_write_rows, "一笔事务 {rows_in_tx} 行，超过上限");
            }
            let rendered_edges: usize = transactions
                .iter()
                .map(|sql| sql.matches("{ id: pe_owner:[").count())
                .sum();
            assert_eq!(rendered_edges, member_edges, "渲出来的成员边条数");
            let of_widest = format!("{{ id: pe_owner:[pe:{widest}, ");
            assert_eq!(
                transactions
                    .iter()
                    .map(|sql| sql.matches(&of_widest).count())
                    .sum::<usize>(),
                members,
                "{noun} {widest} 的成员边一条不少"
            );
            let mut land_ms = 0u128;
            if land {
                let land_started = std::time::Instant::now();
                for sql in &transactions {
                    crate::e3d_direct::pe_batch::execute_on(&db, sql)
                        .await
                        .unwrap_or_else(|error| panic!("落库失败：{error:#}"));
                }
                let (ids, _) = dependency_facts(&db, design_dbnum).await;
                assert_eq!(ids, rows.elements(), "闭包里的行一行不少地进了库");
                let (edges, last) = owner_edges_in_db(&db, widest, members - 1).await;
                assert_eq!(
                    edges as usize, members,
                    "{noun} {widest} 在库里的成员边一条不少"
                );
                assert!(last.is_some(), "最后一个槽位上有成员");
                land_ms = land_started.elapsed().as_millis();
            }
            println!(
                "[#155 真库] {}：元素 {read}，seed {}，闭包 {} 行 / {} 库（缺失 {}）；自己就超过一笔事务上限的属主 {oversize_owners} 个，\
                 成员最多的 {noun} {widest}：{members} 个成员；成员边一共 {member_edges} 条，其中指着闭包里的行的 {edges_to_closure_rows} 条；\
                 {} 笔事务，最大一笔 {largest} 字节；读库取 seed {seeds_ms} ms，闭包 {} ms，渲 {render_ms} ms，落库 {land_ms} ms（{}）",
                file.file_name().unwrap().to_string_lossy(),
                seeds.len(),
                rows.elements(),
                rows.by_dbnum.len(),
                rows.manifest.missing,
                transactions.len(),
                rows.account.resolve_ms,
                if land {
                    "内存库"
                } else {
                    "这一条不落库"
                },
            );
        });
    }

    #[test]
    fn lazy_fallback_lands_rows_through_cata_dependency_and_renders_no_upsert() {
        let source = include_str!("cata_dependency.rs");
        let body = source
            .split_once("pub async fn ensure_cata_refnos_parsed(")
            .expect("lazy fallback exists")
            .1
            .split_once("#[cfg(test)]")
            .expect("lazy fallback boundary").0;
        assert!(
            body.contains("resolve_catalogue_rows_with("),
            "闭包要走 cata_dependency 的同一条路: {body}"
        );
        assert!(
            body.contains("persist_resolved_rows("),
            "落库要走 cata_dependency 的唯一出口: {body}"
        );
        assert!(
            !body.contains("UPSERT") && !body.contains("execute_model_write"),
            "惰性兜底不得自己渲染 / 直写: {body}"
        );
    }
}
