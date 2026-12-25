//! 目录落款核对、窗口收拢与级联入队协调（ADR-079）。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use crate::e3d_direct::cata_cascade_window::CatalogueWindowReportExt;
use crate::model::batch_queue::BatchQueue;
use aios_increment::scope::{WATCH_CONFIG_KEY, WATCH_SWITCH};
use aios_increment::{BatchIntent, DataPhase, DiscoveredBatch, RegenRoot};
use crate::model_domain::reverse_reference::catalogue_cascade_report_from;
use aios_core::{RefnoEnum, SUL_DB};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use surrealdb::{Surreal, engine::any::Any};

/// 每个设计库的库级目录落款（`dbnum_watermark.model_catalogue_sessions`，ADR-079）：
/// `DESI dbnum → (CATA dbnum → 会话)`。没有落款的库不在里面。
/// 一条语句问完全部库的水位行（表很小，每库一行）；不逐库点查。
pub(crate) async fn library_catalogue_stamps_on(
    db: &Surreal<Any>,
) -> anyhow::Result<BTreeMap<u32, BTreeMap<u32, u32>>> {
    #[derive(Debug, Deserialize)]
    struct Row {
        dbnum: u32,
        #[serde(default)]
        model_catalogue_sessions:
            Option<Vec<crate::store_ops::dbnum_state::CatalogueStampRow>>,
        #[serde(default)]
        model_catalogue_observations: Option<Vec<crate::store_ops::dbnum_state::CatalogueStampRow>>,
    }
    let started = Instant::now();
    let mut response = db
        .query(
            "SELECT dbnum, model_catalogue_sessions, model_catalogue_observations FROM dbnum_watermark \
             WHERE array::len(model_catalogue_sessions ?? []) > 0 OR array::len(model_catalogue_observations ?? []) > 0;",
        )
        .await?
        .check()?;
    crate::model_domain::model_concurrency::record_surreal_read(started.elapsed());
    let mut out: BTreeMap<u32, BTreeMap<u32, u32>> = BTreeMap::new();
    for row in response.take::<Vec<Row>>(0)? {
        let mut stamps = row.model_catalogue_sessions.unwrap_or_default();
        stamps.extend(row.model_catalogue_observations.unwrap_or_default());
        if stamps.is_empty() {
            continue;
        }
        let entry = out.entry(row.dbnum).or_default();
        for stamp in stamps {
            entry
                .entry(stamp.dbnum)
                .and_modify(|kept| *kept = (*kept).min(stamp.session))
                .or_insert(stamp.session);
        }
    }
    Ok(out)
}

/// 已发布的模型落在哪一版目录上：`CATA dbnum → 记在案的最旧会话`（纯函数，输入是各库的落款）。
/// 同一个 CATA 库会被不同 DESI 库、不同时刻的任务记成不同会话；取**最小**那个：这里问的
/// 是「有没有库落在旧目录上」，最旧的那一版说了算。
pub(crate) fn oldest_catalogue_sessions(
    libraries: &BTreeMap<u32, BTreeMap<u32, u32>>,
) -> BTreeMap<u32, u32> {
    let mut oldest: BTreeMap<u32, u32> = BTreeMap::new();
    for stamps in libraries.values() {
        for (&dbnum, &session) in stamps {
            oldest
                .entry(dbnum)
                .and_modify(|kept| *kept = (*kept).min(session))
                .or_insert(session);
        }
    }
    oldest
}

/// 已发布的模型落在哪一版目录上：`CATA dbnum → 记在案的最旧会话`。
/// 来源是水位行上的库级目录落款（ADR-079：随 `gen_root` 退役，逐根的 `published_model_target.catalogue`
/// 收成每库一份）。这是**模型面自己**记下的「我是照哪一版目录算出来的」，不经 `pe`（ADR-056 N7 / ADR-054）。
pub(crate) async fn published_catalogue_sessions_on(
    db: &Surreal<Any>,
) -> anyhow::Result<BTreeMap<u32, u32>> {
    Ok(oldest_catalogue_sessions(
        &library_catalogue_stamps_on(db).await?,
    ))
}

/// 一组设计库共用的「目录文件宇宙」：与 MDB 声明那份**不同**的目录库 → 这组库生成真读的副本。
pub(crate) type CatalogueFileOverrides = BTreeMap<u32, PathBuf>;

/// 按目录文件把设计库分组（纯函数，GitHub #47）：库级落款记的是生成**真读的那份**文件的会话，
pub(crate) fn group_libraries_by_catalogue_files(
    libraries: &BTreeMap<u32, BTreeMap<u32, u32>>,
    file_for: impl Fn(u32, u32) -> Option<PathBuf>,
    declared: impl Fn(u32) -> Option<PathBuf>,
) -> BTreeMap<CatalogueFileOverrides, BTreeMap<u32, BTreeMap<u32, u32>>> {
    let same_file = |a: &Path, b: &Path| {
        a.to_string_lossy().to_ascii_lowercase() == b.to_string_lossy().to_ascii_lowercase()
    };
    let mut groups: BTreeMap<CatalogueFileOverrides, BTreeMap<u32, BTreeMap<u32, u32>>> =
        BTreeMap::new();
    for (&library, stamps) in libraries {
        let overrides: CatalogueFileOverrides = stamps
            .keys()
            .filter_map(|&catalogue| {
                let read = file_for(library, catalogue)?;
                let is_copy =
                    declared(catalogue).is_none_or(|declared| !same_file(&declared, &read));
                is_copy.then_some((catalogue, read))
            })
            .collect();
        groups
            .entry(overrides)
            .or_default()
            .insert(library, stamps.clone());
    }
    groups
}

/// **落款仍在旧目录上**的设计库（纯函数，ADR-079 的库级替身，原 `roots_behind_catalogue_on`）：
/// 库级落款里记着 `cata_dbnum` 且 `session < target_sesno` 的库。没有该目录落款的库不在名单上
pub(crate) fn libraries_behind_catalogue(
    libraries: &BTreeMap<u32, BTreeMap<u32, u32>>,
    cata_dbnum: u32,
    target_sesno: u32,
) -> BTreeSet<u32> {
    libraries
        .iter()
        .filter(|(_, stamps)| {
            stamps
                .get(&cata_dbnum)
                .is_some_and(|session| *session < target_sesno)
        })
        .map(|(dbnum, _)| *dbnum)
        .collect()
}

/// 库级目录落款按监听限定分成域内 / 域外两份（纯函数，GitHub #67）。
/// 目录版本核对只为**域内**的库点名 → 收窗 → 反查 → 排工：本进程的模型工作单只处理 `watch_dbnums`
/// 里的库（[`crate::runtime_exec::watch_scope`]），域外的库排了也没人跑，每拍为它收窗、点查上千次再报成
pub(crate) fn split_libraries_by_watch_scope(
    libraries: BTreeMap<u32, BTreeMap<u32, u32>>,
    admits: impl Fn(u32) -> bool,
) -> (
    BTreeMap<u32, BTreeMap<u32, u32>>,
    BTreeMap<u32, BTreeMap<u32, u32>>,
) {
    libraries.into_iter().partition(|(dbnum, _)| admits(*dbnum))
}

/// 落款落在旧目录上的设计库（纯函数，GitHub #67）：任一目录落款 `session < 文件最新` 即算，升序。
/// `None`（读不到）是**未知**，不算落后——与 [`stale_catalogue_dbnums`] 同一口径。
pub(crate) fn libraries_behind_any_catalogue(
    libraries: &BTreeMap<u32, BTreeMap<u32, u32>>,
    mut latest: impl FnMut(u32, u32) -> Option<u32>,
) -> Vec<u32> {
    libraries
        .iter()
        .filter(|(library, stamps)| {
            stamps.iter().any(|(&catalogue, &session)| {
                latest(**library, catalogue).is_some_and(|now| now > session)
            })
        })
        .map(|(&library, _)| library)
        .collect()
}

/// 记在案的目录版本与此刻文件上的一比：哪些 CATA 库已经前移了，哪些说不出来。
/// 纯函数，当前会话从 `latest` 注入——真正的文件读在调用方（`spawn_blocking`），
/// 这里只负责判据，好让它单测得起来。
/// - `latest(dbnum) == Some(now)` 且 `now > 记录值` → **过期**，进第一个返回值；
/// - `latest(dbnum) == None`（不在当前 MDB / stat 不到）→ 进第二个返回值的计数：
pub(crate) fn stale_catalogue_dbnums(
    recorded: &BTreeMap<u32, u32>,
    latest: impl Fn(u32) -> Option<u32>,
) -> (Vec<u32>, usize) {
    let mut stale = Vec::new();
    let mut unreadable = 0usize;
    for (&dbnum, &recorded_session) in recorded {
        match latest(dbnum) {
            Some(now) if now > recorded_session => stale.push(dbnum),
            Some(_) => {}
            None => unreadable += 1,
        }
    }
    stale.sort_unstable();
    (stale, unreadable)
}

/// 启动路径上一个目录窗口最多逐条读多少个候选的记录头：超过就只报候选总数
const STARTUP_CATALOGUE_WINDOW_RECORD_CAP: usize = 20_000;

/// 过期目录库一窗变动目录件数超过这个数就不逐件反查，该库退化为依赖根全部过期
/// （2026-09-06 计划 P3 护栏；阈值先取 09-04 inventory §2.10 的 50）。「改一个目录件」的窗口
pub(super) const CATALOGUE_CASCADE_SEED_CAP: usize = 50;

/// 目录版本核对的结果：过期名单、未知数、每个过期库的**变动目录件窗口**，以及对这些窗口
#[derive(Debug, Default)]
pub(crate) struct CatalogueReconcile {
    /// 已确认前移的 CATA 库，升序。
    pub(crate) stale: Vec<u32>,
    /// 读不到最新会话的 CATA 库数（未知，不算过期）。
    pub(crate) unreadable: usize,
    /// 同上的库号——按目录文件分组核对（GitHub #47）之后几组并起来时去重用，不上回执。
    pub(super) unreadable_dbnums: BTreeSet<u32>,
    /// 每个过期库一条：`记在案的最旧会话 → 文件最新` 这一窗变了哪些目录件、该库有没有
    /// 反向引用表可供反查。收不了的窗口也在，带 `error`。
    pub(crate) windows: Vec<crate::e3d_direct::cata_cascade_window::CatalogueWindowReport>,
    /// P3：对上面那些窗口做的反查与排工。`None` = 没有过期库，没跑。
    pub(crate) cascade: Option<crate::model_domain::reverse_reference::CatalogueCascadeReport>,
    /// 监听限定（`watch_dbnums`）之外、库级目录落款却落在旧目录上的设计库，升序（GitHub #67）。
    /// 本进程不为它们收窗 / 反查 / 排工，`stale` 里也没有它们的目录库——这一格只把事实说出来，免得
    /// 「排 RegenRoot 0 根」被当成「没有库落后」。没限定时恒空。
    pub(crate) behind_out_of_scope: Vec<u32>,
    /// A3（2026-09-08）：数据面那一半——已入库依赖行（`pe.dependency = true` 与它们的 `ref_rev`）
    pub(crate) dependency_refresh:
        crate::model_domain::cata_dependency::CatalogueDependencyRefreshReport,
}

impl CatalogueReconcile {
    /// 按目录文件分组核对（GitHub #47）之后把一组的结果并进来：过期库号与读不到的库号取并集，
    pub(super) fn absorb(&mut self, other: CatalogueReconcile) {
        self.stale.extend(other.stale);
        self.stale.sort_unstable();
        self.stale.dedup();
        self.unreadable_dbnums.extend(other.unreadable_dbnums);
        self.unreadable = self.unreadable_dbnums.len();
        self.windows.extend(other.windows);
        self.cascade = match (self.cascade.take(), other.cascade) {
            (Some(mut mine), Some(theirs)) => {
                mine.absorb(theirs);
                Some(mine)
            }
            (mine, theirs) => mine.or(theirs),
        };
        self.behind_out_of_scope.extend(other.behind_out_of_scope);
        self.behind_out_of_scope.sort_unstable();
        self.behind_out_of_scope.dedup();
    }
}

/// 收成的一窗：回执 + 窗口本体（逐件清单是反查的种子，不上 `/health`）。
pub(super) struct StaleCatalogueWindow {
    pub(super) report: crate::e3d_direct::cata_cascade_window::CatalogueWindowReport,
    /// 收不了是 `None`，回执里带 `error`。
    pub(super) window: Option<crate::e3d_direct::cata_cascade_window::CatalogueWindow>,
}

/// 启动复核里的目录那一格（2026-09-04 启动增量审核 #4 → 2026-09-06 计划 P2 收窗 → P3 反查）。
/// 三步：**点名**（哪些 CATA 库在已发布的根落款之后前移了）→ **收窗**（每个过期库
/// **反查排工**（[`cascade_stale_catalogue_windows`]：变动目录件 → 目录侧闭包 → 设计侧引用者 →
/// 并点名 `catalogue_cascade_degraded`——宁多算不漏算）。
/// ADR-058 D2 的触发源就在这里：direct / 读透形态下目录库没有数据批次，读透形态的文件事件也
/// （external / rocksdb，需显式配置）的文件事件走的是数据面 sweep，目录库在那条路上
/// 被 `UpdateScope::admits` 挡在数据批次之外——2026-09-08 之前它们到不了这里，目录改了要等
/// 重启；现在 sweep 收尾经 [`reconcile_catalogue_versions_after_sweep`]、`/update/execute` 经
/// [`CATALOGUE_RECONCILE_SERIAL`]），免得两次核对把同一批根排两遍。
/// 只在某个 DESI 批次的闭包碰到那个目录库时才跑（ADR-064 D5 的 D7）：目录改了、设计没改，属性面板看到的
pub(crate) async fn reconcile_catalogue_versions(
    increment: &dyn BatchQueue,
) -> CatalogueReconcile {
    // 目录核对的排工串行（防两次核对把同一批根排两遍）；数据面依赖刷新与模型面
    // 互不依赖、且自带远端窗口读取——它走自己的串行闸，不占 CATALOGUE_RECONCILE_SERIAL。
    let mut reconcile = {
        let _serial = CATALOGUE_RECONCILE_SERIAL.lock().await;
        reconcile_published_root_stamps(increment).await
    };
    let project = aios_core::get_db_option().project_name.clone();
    let _dep_serial = DEPENDENCY_REFRESH_SERIAL.lock().await;
    let watch_policy = increment.watch_policy_snapshot();
    reconcile.dependency_refresh =
        crate::model_domain::cata_dependency::refresh_dependency_rows_of_moved_catalogues(
            &project,
            &watch_policy,
        )
        .await;
    reconcile
}

/// 模型面那一半：点名 → 收窗 → 反查排工（三步见 [`reconcile_catalogue_versions`] 的文档）。
/// **按目录文件分组**（GitHub #47）：库级落款记的是生成**真读的那份**目录文件的会话。同一个 CATA 库号在
/// 闭包里有几份文件时（AMS `/ALL` 实测：ACP 的 8 个设计库读 `acp7000`、AMS 的 20 个读 `ams7355`，MDB 声明的却是
/// `ams7000` / `aps7355`），拿 MDB 声明那份去比，比的是两份文件的会话号——判过期、收窗、盖落款全落在别的文件上。
async fn reconcile_published_root_stamps(increment: &dyn BatchQueue) -> CatalogueReconcile {
    let libraries = match library_catalogue_stamps_on(&SUL_DB).await {
        Ok(libraries) => libraries,
        Err(error) => {
            println!(
                "目录版本核对失败：读不到已发布根的目录落款，本次说不出目录有没有前移\
                 ——是未知，不是「没变」: {error:#}"
            );
            return CatalogueReconcile::default();
        }
    };
    // 监听限定（GitHub #67）：域外的库本进程不排，它们的落款不进点名 → 收窗 → 反查 → 排工——否则每一拍都为一个
    let (libraries, outside) =
        split_libraries_by_watch_scope(libraries, |dbnum| increment.watch_admits(dbnum));
    let recorded = oldest_catalogue_sessions(&libraries);
    if recorded.is_empty() && outside.is_empty() {
        return CatalogueReconcile::default();
    }
    // 选法读不到（MDB 成员名单读挂）：每个记在案的目录库这次都是未知——与此前逐库 `latest_source_version`
    let unknown = |error: String| {
        println!(
            "目录版本核对失败：读不到当前 MDB 的目录文件选法，{} 个记在案的 CATA 库这次都是未知: {error}",
            recorded.len()
        );
        CatalogueReconcile {
            unreadable: recorded.len(),
            unreadable_dbnums: recorded.keys().copied().collect(),
            ..CatalogueReconcile::default()
        }
    };
    let choice = match tokio::task::spawn_blocking(
        crate::model::service::CatalogueFileChoice::current,
    )
    .await
    {
        Ok(Ok(choice)) => Arc::new(choice),
        Ok(Err(error)) => return unknown(format!("{error:#}")),
        Err(error) => return unknown(format!("blocking task failed: {error}")),
    };
    let groups = group_libraries_by_catalogue_files(
        &libraries,
        |library, catalogue| choice.for_library(library, catalogue),
        |catalogue| choice.declared(catalogue),
    );
    let mut merged = CatalogueReconcile::default();
    for (overrides, members) in groups {
        let part = reconcile_catalogue_group(increment, choice.clone(), overrides, members).await;
        merged.absorb(part);
    }
    merged.behind_out_of_scope = libraries_behind_outside_scope(&choice, &outside).await;
    merged
}

/// 域外（`watch_dbnums` 之外）的设计库里落款落在旧目录上的那些（GitHub #67）：只读它们生成真读的那几份
/// 目录文件的头（GitHub #47 的选法，同一份文件只读一次），不收窗、不反查、不排工。读不到最新的目录库是未知，
/// 不算落后。文件 I/O，阻塞任务里做。
async fn libraries_behind_outside_scope(
    choice: &Arc<crate::model::service::CatalogueFileChoice>,
    outside: &BTreeMap<u32, BTreeMap<u32, u32>>,
) -> Vec<u32> {
    if outside.is_empty() {
        return Vec::new();
    }
    let files: BTreeMap<(u32, u32), PathBuf> = outside
        .iter()
        .flat_map(|(&library, stamps)| {
            let choice = choice.clone();
            stamps.keys().filter_map(move |&catalogue| {
                let file = choice
                    .for_library(library, catalogue)
                    .or_else(|| choice.declared(catalogue))?;
                Some(((library, catalogue), file))
            })
        })
        .collect();
    let outside = outside.clone();
    tokio::task::spawn_blocking(move || {
        use rayon::prelude::*;

        let unique_files: BTreeSet<(u32, PathBuf)> = files
            .iter()
            .map(|(&(_library, catalogue), file)| (catalogue, file.clone()))
            .collect();
        let latest_by_file: BTreeMap<(u32, PathBuf), Option<u32>> = unique_files
            .into_par_iter()
            .map(|(catalogue, file)| {
                let sesno = crate::model::source::latest_source_version_of_file(
                    catalogue, "CATA", &file,
                )
                .ok()
                .map(|version| version.sesno);
                ((catalogue, file), sesno)
            })
            .collect();
        libraries_behind_any_catalogue(&outside, |library, catalogue| {
            let file = files.get(&(library, catalogue))?;
            latest_by_file.get(&(catalogue, file.clone())).copied().flatten()
        })
    })
    .await
    .unwrap_or_default()
}

/// 一组目录文件宇宙相同的设计库走一遍点名 → 收窗 → 反查排工（GitHub #47 之前这就是整个核对）。
async fn reconcile_catalogue_group(
    increment: &dyn BatchQueue,
    choice: Arc<crate::model::service::CatalogueFileChoice>,
    overrides: CatalogueFileOverrides,
    members: BTreeMap<u32, BTreeMap<u32, u32>>,
) -> CatalogueReconcile {
    let recorded = oldest_catalogue_sessions(&members);
    if recorded.is_empty() {
        return CatalogueReconcile::default();
    }
    let files: BTreeMap<u32, Option<PathBuf>> = recorded
        .keys()
        .map(|&dbnum| {
            let file = overrides
                .get(&dbnum)
                .cloned()
                .or_else(|| choice.declared(dbnum));
            (dbnum, file)
        })
        .collect();
    let latest = {
        let files = files.clone();
        tokio::task::spawn_blocking(move || {
            use rayon::prelude::*;
            files
                .into_par_iter()
                .map(|(dbnum, file)| {
                    let sesno = file.and_then(|file| {
                        crate::model::source::latest_source_version_of_file(
                            dbnum, "CATA", &file,
                        )
                        .ok()
                        .map(|version| version.sesno)
                    });
                    (dbnum, sesno)
                })
                .collect::<BTreeMap<u32, Option<u32>>>()
        })
        .await
        .unwrap_or_default()
    };
    let (stale, unreadable) =
        stale_catalogue_dbnums(&recorded, |dbnum| latest.get(&dbnum).copied().flatten());
    if !stale.is_empty() {
        let evicted =
            crate::model::source_inputs::forget_generation_inputs_for_catalogues(&stale);
        if evicted > 0 {
            println!(
                "目录版本核对：目录库 {:?} 已前移，主动释放 {} 份引用旧目录会话的生成输入缓存",
                stale, evicted
            );
        }
    }
    let unreadable_dbnums: BTreeSet<u32> = recorded
        .keys()
        .copied()
        .filter(|dbnum| latest.get(dbnum).copied().flatten().is_none())
        .collect();
    debug_assert_eq!(unreadable, unreadable_dbnums.len());
    // 只在这组真有过期库时出声：周期复核 300 s 一拍，没事的那一拍一个字不打。
    if !overrides.is_empty() && !stale.is_empty() {
        println!(
            "目录版本核对：设计库 {:?} 读的是目录库副本 {}——这一组按副本比会话、收窗、盖落款（GitHub #47）",
            members.keys().collect::<Vec<_>>(),
            overrides
                .iter()
                .map(|(dbnum, file)| format!("{dbnum}={}", file.display()))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    // 每个过期库收一窗：S = 记在案的最旧会话，T = 这组读的那份文件最新。只读文件，阻塞任务里做。
    let spans: Vec<(u32, u32, u32, Option<PathBuf>)> = stale
        .iter()
        .filter_map(|&dbnum| {
            let base = *recorded.get(&dbnum)?;
            let target = latest.get(&dbnum).copied().flatten()?;
            Some((dbnum, base, target, files.get(&dbnum).cloned().flatten()))
        })
        .collect();
    let collected = tokio::task::spawn_blocking(move || collect_stale_catalogue_windows(&spans))
        .await
        .unwrap_or_default();
    // P3：反查 + 排工。窗口本体在这里用掉，回执留给 `/health`。
    let cascade = cascade_stale_catalogue_windows(increment, &collected, &overrides, &members).await;
    let windows = collected.into_iter().map(|item| item.report).collect();
    CatalogueReconcile {
        stale,
        unreadable,
        unreadable_dbnums,
        windows,
        cascade,
        ..CatalogueReconcile::default()
    }
}

/// 目录版本核对的三条入口（启动 / sweep / `/update/execute`）共用的串行闸。
/// 两次核对前后脚跑，第二次会把第一次刚排、还没重算完的根再排一遍（落款仍旧），
static CATALOGUE_RECONCILE_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 数据面依赖刷新自己的串行闸：它与模型面排工互不依赖，但两个刷新彼此不能并跑
/// [`CATALOGUE_RECONCILE_SERIAL`] 里拆出——它带的远端窗口读取不该压住排工闸。
static DEPENDENCY_REFRESH_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 合并后的下一轮核对请求：保留最近触发上下文与前移库号并集，避免只用布尔位丢失
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReconcileRequest {
    origin: String,
    trigger: &'static str,
    advanced: Vec<u32>,
}

impl ReconcileRequest {
    fn merge(&mut self, incoming: ReconcileRequest) {
        let mut merged: BTreeSet<u32> = self.advanced.iter().copied().collect();
        merged.extend(incoming.advanced);
        self.advanced = merged.into_iter().collect();
        // 真实目录文件前移比周期复核更具体：两轮合并时优先保留前移触发的嗓音与点名，
        if self.trigger == "periodic" || incoming.trigger == "catalogue_file_advanced" {
            self.origin = incoming.origin;
            self.trigger = incoming.trigger;
        }
    }
}

/// 另起任务的目录核对单飞状态（以同步互斥保护，避免双原子位在「清 running 与复检
#[derive(Default)]
pub(super) struct ReconcileCoordinator {
    pub(super) running: bool,
    pub(super) pending: Option<ReconcileRequest>,
}

static RECONCILE_COORDINATOR: Mutex<ReconcileCoordinator> = Mutex::new(ReconcileCoordinator {
    running: false,
    pending: None,
});

struct ReconcileRunningGuard<'a> {
    coordinator: &'a Mutex<ReconcileCoordinator>,
    active: bool,
}

impl Drop for ReconcileRunningGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut state = self
                .coordinator
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.running = false;
        }
    }
}

/// sweep / 事件快道的核对触发：至多一轮在飞，在飞期间的触发合并成「下一轮一起核」。
fn request_reconcile_run(
    increment: Arc<dyn BatchQueue>,
    origin: &str,
    trigger: &'static str,
    advanced: &[u32],
) -> bool {
    request_reconcile_run_with(
        &RECONCILE_COORDINATOR,
        origin,
        trigger,
        advanced,
        move |origin, trigger, advanced| {
            let increment = Arc::clone(&increment);
            async move {
                reconcile_catalogue_versions_now_with(&increment, &origin, trigger, &advanced)
                    .await;
            }
        },
    )
}

pub(super) fn request_reconcile_run_with<F, Fut>(
    coordinator: &'static Mutex<ReconcileCoordinator>,
    origin: &str,
    trigger: &'static str,
    advanced: &[u32],
    runner: F,
) -> bool
where
    F: Fn(String, &'static str, Vec<u32>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let req = ReconcileRequest {
        origin: origin.to_string(),
        trigger,
        advanced: advanced.to_vec(),
    };
    let mut current = {
        let mut state = coordinator
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.running {
            match &mut state.pending {
                Some(pending) => pending.merge(req),
                None => state.pending = Some(req),
            }
            return false;
        }
        state.running = true;
        req
    };
    tokio::spawn(async move {
        let mut guard = ReconcileRunningGuard {
            coordinator,
            active: true,
        };
        loop {
            runner(current.origin, current.trigger, current.advanced).await;
            let next = {
                let mut state = coordinator
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match state.pending.take() {
                    Some(next) => Some(next),
                    None => {
                        state.running = false;
                        guard.active = false;
                        None
                    }
                }
            };
            match next {
                Some(next) => current = next,
                None => break,
            }
        }
    });
    true
}

/// 运行期目录版本核对的一次回执（H1，2026-09-08）：摄入形态的 sweep 与 `/update/execute`
/// 触发的那几次；启动那一次在 `StartupReconcile`（`/health.initialization.startup.reconcile`）。
/// `/health.catalogue_reconcile` 露的就是**最近一次**。
#[derive(Debug, Clone, Serialize)]
pub struct CatalogueReconcileSnapshot {
    /// 谁触发的：sweep 的 origin（`watch` / `reconcile` / `scope-refresh`）或 `update-execute`。
    pub origin: String,
    /// `catalogue_file_advanced` = sweep 看见某个目录库文件的会话前移了；`periodic` = 周期对账
    /// 里的形状）；`requested` = 人工 `/update/execute`。
    pub trigger: &'static str,
    /// sweep 观察到前移 / 新出现的目录库号（`periodic` / `requested` 下为空）。
    pub advanced_catalogue_dbnums: Vec<u32>,
    pub at: String,
    pub elapsed_ms: u128,
    /// 已确认前移、且有已发布根落在旧目录上的 CATA 库，升序。
    pub stale_catalogue_dbnums: Vec<u32>,
    /// 记在案却读不到最新会话的 CATA 库数：未知，不算过期。
    pub unreadable_catalogue_dbnums: usize,
    /// 前移了**且**反查没能精确回答（与 `StartupReconcile` 同一语义）。
    pub catalogue_cascade_degraded: bool,
    pub catalogue_windows: Vec<crate::e3d_direct::cata_cascade_window::CatalogueWindowReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalogue_cascade: Option<crate::model_domain::reverse_reference::CatalogueCascadeReport>,
    /// 监听限定（`watch_dbnums`）之外、库级目录落款却落在旧目录上的设计库，升序（GitHub #67）。本进程
    /// 不为它们收窗 / 反查 / 排工，`stale_catalogue_dbnums` 里也没有它们的目录库；要重算得把库加进限定域或
    /// 在不限定的进程里跑。没限定时恒空。
    pub behind_out_of_scope_libraries: Vec<u32>,
    /// A3：数据面那一半——已入库依赖行随目录前移的账（候选 = 全部有 `cata_dependency_state` 行的
    pub catalogue_dependency_refresh:
        crate::model_domain::cata_dependency::CatalogueDependencyRefreshReport,
}

impl CatalogueReconcileSnapshot {
    fn from_reconcile(
        origin: &str,
        trigger: &'static str,
        advanced: &[u32],
        elapsed: std::time::Duration,
        reconcile: CatalogueReconcile,
    ) -> Self {
        let CatalogueReconcile {
            stale,
            unreadable,
            windows,
            cascade,
            behind_out_of_scope,
            dependency_refresh,
            ..
        } = reconcile;
        Self {
            origin: origin.to_string(),
            trigger,
            advanced_catalogue_dbnums: advanced.to_vec(),
            at: chrono::Local::now().to_rfc3339(),
            elapsed_ms: elapsed.as_millis(),
            stale_catalogue_dbnums: stale,
            unreadable_catalogue_dbnums: unreadable,
            catalogue_cascade_degraded: cascade
                .as_ref()
                .is_some_and(|cascade| cascade.is_degraded()),
            catalogue_windows: windows,
            catalogue_cascade: cascade,
            behind_out_of_scope_libraries: behind_out_of_scope,
            catalogue_dependency_refresh: dependency_refresh,
        }
    }

    /// 本次排了多少根（精确命中 + 退化库整份名单）。
    pub fn enqueued_roots(&self) -> usize {
        self.catalogue_cascade
            .as_ref()
            .map_or(0, |cascade| cascade.enqueued_total())
    }

    /// 控制台上的话。周期复核没发现过期库时**一个字不打**（300 s 一拍，打了就是刷屏）；
    pub fn banner_lines(&self) -> Vec<String> {
        let origin = &self.origin;
        let mut lines = Vec::new();
        if self.stale_catalogue_dbnums.is_empty() {
            if self.trigger != "periodic" {
                lines.push(format!(
                    "[{origin}] 目录版本核对（{}{}）：已发布的根没有落在旧目录上，不排模型工作{}",
                    self.trigger,
                    if self.advanced_catalogue_dbnums.is_empty() {
                        String::new()
                    } else {
                        format!("，前移的目录库 {:?}", self.advanced_catalogue_dbnums)
                    },
                    if self.unreadable_catalogue_dbnums > 0 {
                        format!(
                            "；{} 个记在案的 CATA 库读不到最新会话（未知，不算过期）",
                            self.unreadable_catalogue_dbnums
                        )
                    } else {
                        String::new()
                    }
                ));
            }
        } else {
            lines.push(format!(
                "[{origin}] 目录版本核对（{}）：{} 个 CATA 库已前移到新会话，而已发布的根还落在旧目录上 \
                 dbnum={:?}。下面每库一行是这一窗变了什么，末行是反查排了什么（2026-09-06 计划 P3）；\
                 反查没跑成 / 退化的库只剩按需 ensure 的目录落款判据兜底，或人工 \
                 POST /api/v1/dbnums/{{dbnum}}/model/rebuild：",
                self.trigger,
                self.stale_catalogue_dbnums.len(),
                self.stale_catalogue_dbnums
            ));
            for window in &self.catalogue_windows {
                lines.push(format!("  {}", window.banner_line()));
            }
            if let Some(cascade) = &self.catalogue_cascade {
                lines.push(format!("  {}", cascade.banner_line()));
            }
        }
        // 域外落后的库（GitHub #67）：周期拍只在本来就要出声时附上一句，安静的那一拍照旧不打；
        if !self.behind_out_of_scope_libraries.is_empty()
            && (self.trigger != "periodic" || !self.stale_catalogue_dbnums.is_empty())
        {
            lines.push(format!(
                "[{origin}] {}",
                behind_out_of_scope_line(&self.behind_out_of_scope_libraries)
            ));
        }
        if let Some(line) = self.catalogue_dependency_refresh.banner_line() {
            lines.push(format!("[{origin}] {line}"));
        }
        lines
    }
}

/// 域外落后的库那一句（GitHub #67），启动横幅与运行期横幅共用。必点名限定是 `watch_dbnums` /
/// `--watch-dbnum` 划的（[`crate::runtime_exec::watch_scope`] 的纪律：说不清是谁跳的就是 issue #10）。
pub(crate) fn behind_out_of_scope_line(libraries: &[u32]) -> String {
    format!(
        "目录版本核对：{} 个设计库的库级目录落款落在旧目录上，但在监听限定（{} / {}）域外，本进程不收窗、\
         不反查、不排工 {libraries:?}——要重算请把它们加进限定域，或在不限定的进程里跑（GitHub #67）",
        libraries.len(),
        WATCH_CONFIG_KEY,
        WATCH_SWITCH
    )
}

/// 进程内：最近一次运行期目录核对 + sweep 上一轮观察到的目录文件会话。
pub(super) struct CatalogueReconcileState {
    pub(super) latest: Option<CatalogueReconcileSnapshot>,
    /// `None` = 还没有任何一轮 sweep 记过观察（进程刚起）。
    pub(super) observed: Option<ObservedCatalogueFiles>,
}

static CATALOGUE_RECONCILE_STATE: Mutex<CatalogueReconcileState> =
    Mutex::new(CatalogueReconcileState {
        latest: None,
        observed: None,
    });

fn catalogue_reconcile_state() -> MutexGuard<'static, CatalogueReconcileState> {
    CATALOGUE_RECONCILE_STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `/health.catalogue_reconcile`：最近一次运行期目录核对；`None` = 本进程还没跑过
/// （启动那一次不在这里，在 `initialization.startup.reconcile`）。
pub fn catalogue_reconcile_snapshot() -> Option<CatalogueReconcileSnapshot> {
    catalogue_reconcile_state().latest.clone()
}

/// 一轮摄入形态 sweep 对目录核对的裁决。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogueSweepVerdict {
    /// 进程里第一轮 sweep：只记下观察。启动那一次核对由 `reconcile_model_coverage_at_startup`
    /// 负责（`run_cli` 里它排在 `init_watcher` 之后），这里再跑一遍就是把同一批根排两遍。
    Seeded,
    /// 与上一轮相比没有目录库前移，也不是强制复核那一拍。
    Unchanged,
    /// 要跑：`catalogue_file_advanced`（看见前移）或 `periodic`（强制）。
    Run { trigger: &'static str },
}

/// 与上一轮观察相比**前移**或**新出现**的目录库（纯函数）。
/// 而未知不触发任何工作（与 [`crate::model::coverage::stale_catalogue_dbnums`] 同一口径）。
pub(crate) fn catalogue_files_advanced<K: Ord + Clone>(
    previous: Option<&BTreeMap<K, u32>>,
    observed: &BTreeMap<K, u32>,
) -> Vec<K> {
    observed
        .iter()
        .filter(|(key, now)| {
            previous
                .and_then(|previous| previous.get(*key))
                .is_none_or(|seen| *now > seen)
        })
        .map(|(key, _)| key.clone())
        .collect()
}

/// sweep 一轮观察到的目录库文件：`(库号, 文件) → 最新会话`。按**文件**记（GitHub #47）：同号的项目副本
pub type ObservedCatalogueFiles = BTreeMap<(u32, PathBuf), u32>;

/// 这一轮 sweep 要不要跑目录核对（纯函数）：第一轮只记观察；看见前移就跑；`force`
pub(crate) fn catalogue_sweep_verdict<K: Ord + Clone>(
    previous: Option<&BTreeMap<K, u32>>,
    observed: &BTreeMap<K, u32>,
    force: bool,
) -> (CatalogueSweepVerdict, Vec<K>) {
    let Some(previous) = previous else {
        return (CatalogueSweepVerdict::Seeded, Vec::new());
    };
    let advanced = catalogue_files_advanced(Some(previous), observed);
    let verdict = if !advanced.is_empty() {
        CatalogueSweepVerdict::Run {
            trigger: "catalogue_file_advanced",
        }
    } else if force {
        CatalogueSweepVerdict::Run {
            trigger: "periodic",
        }
    } else {
        CatalogueSweepVerdict::Unchanged
    };
    (verdict, advanced)
}

/// 摄入形态 sweep 的收尾（H1 (a)）：记下这一轮在监控目录里看到的每个目录库文件的最新会话，
pub fn reconcile_catalogue_versions_after_sweep(
    increment: Arc<dyn BatchQueue>,
    origin: &str,
    observed: ObservedCatalogueFiles,
    force: bool,
) -> CatalogueSweepVerdict {
    let (verdict, advanced) = {
        let mut state = catalogue_reconcile_state();
        let (verdict, advanced) =
            catalogue_sweep_verdict(state.observed.as_ref(), &observed, force);
        state.observed = Some(observed);
        // 回执按库号点名：同一个库号两份文件都前移只记一次。
        let advanced: Vec<u32> = advanced
            .into_iter()
            .map(|(dbnum, _)| dbnum)
            .collect::<BTreeSet<u32>>()
            .into_iter()
            .collect();
        (verdict, advanced)
    };
    if let CatalogueSweepVerdict::Run { trigger } = verdict {
        request_reconcile_run(increment, origin, trigger, &advanced);
    }
    verdict
}

pub(super) fn observe_catalogue_files_in(
    state: &mut CatalogueReconcileState,
    observed: &ObservedCatalogueFiles,
) -> (CatalogueSweepVerdict, Vec<u32>) {
    let previous = state.observed.clone();
    let merged = state.observed.get_or_insert_with(BTreeMap::new);
    for (key, sesno) in observed {
        merged.insert(key.clone(), *sesno);
    }
    let Some(previous) = previous else {
        return (CatalogueSweepVerdict::Seeded, Vec::new());
    };
    // 只对「这轮快道看到的键」判前移：没扫到的库上一轮是什么还是什么。
    let advanced_keys = catalogue_files_advanced(Some(&previous), observed);
    let verdict = if !advanced_keys.is_empty() {
        CatalogueSweepVerdict::Run {
            trigger: "catalogue_file_advanced",
        }
    } else {
        CatalogueSweepVerdict::Unchanged
    };
    let advanced = advanced_keys
        .iter()
        .map(|(dbnum, _)| *dbnum)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    (verdict, advanced)
}

/// 事件快道的目录观察（[`sweep_changed_files` 的快道路径]）：只并入变了的那几份
pub fn observe_catalogue_files_partial(
    increment: Arc<dyn BatchQueue>,
    origin: &str,
    observed: &ObservedCatalogueFiles,
) -> CatalogueSweepVerdict {
    let (verdict, advanced) = {
        let mut state = catalogue_reconcile_state();
        observe_catalogue_files_in(&mut state, observed)
    };
    if let CatalogueSweepVerdict::Run { trigger } = verdict {
        request_reconcile_run(increment, origin, trigger, &advanced);
    }
    verdict
}

/// 人工 / 显式触发的目录版本核对（H1 (b)，`/update/execute` 的摄入分支）：跑完再回，
/// 回执同时落进 `/health.catalogue_reconcile`。
pub async fn reconcile_catalogue_versions_now(
    increment: &dyn BatchQueue,
    origin: &str,
) -> CatalogueReconcileSnapshot {
    reconcile_catalogue_versions_now_with(increment, origin, "requested", &[]).await
}

async fn reconcile_catalogue_versions_now_with(
    increment: &dyn BatchQueue,
    origin: &str,
    trigger: &'static str,
    advanced: &[u32],
) -> CatalogueReconcileSnapshot {
    let started = Instant::now();
    let reconcile = reconcile_catalogue_versions(increment).await;
    let snapshot = CatalogueReconcileSnapshot::from_reconcile(
        origin,
        trigger,
        advanced,
        started.elapsed(),
        reconcile,
    );
    for line in snapshot.banner_lines() {
        println!("{line}");
    }
    catalogue_reconcile_state().latest = Some(snapshot.clone());
    snapshot
}

/// H1 (a)：sweep 对目录核对的裁决。第一轮只记观察（启动那次核对另有人负责）；此后看见
#[cfg(test)]
#[test]
fn a_sweep_reconciles_catalogues_only_when_a_file_advanced_or_the_tick_forces_it() {
    use CatalogueSweepVerdict::{Run, Seeded, Unchanged};
    let observed = |pairs: &[(u32, u32)]| pairs.iter().copied().collect::<BTreeMap<u32, u32>>();
    let first = observed(&[(7000, 12), (5052, 185)]);
    // 进程里的第一轮：只记，不跑——即便是强制那一拍。
    assert_eq!(
        catalogue_sweep_verdict(None, &first, false),
        (Seeded, Vec::new())
    );
    assert_eq!(
        catalogue_sweep_verdict(None, &first, true),
        (Seeded, Vec::new())
    );
    // 没变、不强制：不跑。
    assert_eq!(
        catalogue_sweep_verdict(Some(&first), &first, false),
        (Unchanged, Vec::new())
    );
    // 没变、周期对账那一拍：跑，理由是 periodic，前移名单为空。
    assert_eq!(
        catalogue_sweep_verdict(Some(&first), &first, true),
        (
            Run {
                trigger: "periodic"
            },
            Vec::new()
        )
    );
    // 一个库前移：跑，点名它。
    assert_eq!(
        catalogue_sweep_verdict(Some(&first), &observed(&[(7000, 13), (5052, 185)]), false),
        (
            Run {
                trigger: "catalogue_file_advanced"
            },
            vec![7000]
        )
    );
    // 新出现一个目录库（刚进 MDB / 刚出现在监控目录）：也算前移。
    assert_eq!(
        catalogue_files_advanced(
            Some(&first),
            &observed(&[(7000, 12), (5052, 185), (7351, 3)])
        ),
        vec![7351]
    );
    // 上一轮见过、这一轮读不到头（从观察里消失）：未知，不算前移。
    assert_eq!(
        catalogue_sweep_verdict(Some(&first), &observed(&[(7000, 12)]), false),
        (Unchanged, Vec::new())
    );
    // 会话回退（文件被换回旧版）不是前移：那是数据面回退阻断管的事。
    assert_eq!(
        catalogue_files_advanced(Some(&first), &observed(&[(7000, 11), (5052, 185)])),
        Vec::<u32>::new()
    );
}

/// 周期复核没发现过期库时不许刷屏；文件前移 / 人工触发总要回一句；有过期库时逐库一行 + 反查一行。
#[cfg(test)]
#[test]
fn the_runtime_catalogue_reconcile_speaks_only_when_it_has_something_to_say() {
    let quiet = CatalogueReconcileSnapshot::from_reconcile(
        "reconcile",
        "periodic",
        &[],
        std::time::Duration::from_millis(3),
        CatalogueReconcile::default(),
    );
    assert!(quiet.banner_lines().is_empty());
    assert_eq!(quiet.enqueued_roots(), 0);

    let advanced = CatalogueReconcileSnapshot::from_reconcile(
        "watch",
        "catalogue_file_advanced",
        &[7000],
        std::time::Duration::from_millis(3),
        CatalogueReconcile {
            unreadable: 1,
            ..CatalogueReconcile::default()
        },
    );
    let lines = advanced.banner_lines();
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].contains("[watch]") && lines[0].contains("7000"),
        "{lines:?}"
    );
    assert!(lines[0].contains("没有落在旧目录上"), "{lines:?}");
    assert!(lines[0].contains("1 个记在案的 CATA 库读不到"), "{lines:?}");

    let stale = CatalogueReconcileSnapshot::from_reconcile(
        "update-execute",
        "requested",
        &[],
        std::time::Duration::from_millis(3),
        CatalogueReconcile {
            stale: vec![7000],
            windows: vec![
                crate::e3d_direct::cata_cascade_window::CatalogueWindowReport::failed(
                    7000,
                    11,
                    12,
                    "locked".into(),
                ),
            ],
            cascade: Some(
                crate::model_domain::reverse_reference::CatalogueCascadeReport::failed(
                    "open the current MDB".into(),
                ),
            ),
            ..CatalogueReconcile::default()
        },
    );
    assert!(stale.catalogue_cascade_degraded);
    let lines = stale.banner_lines();
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines[0].contains("1 个 CATA 库已前移") && lines[0].contains("requested"));

    // GitHub #67：限定域外落后的库——安静的周期拍照旧不打；人工 / 前移触发或域内真有过期库时附上一句，
    // 点名是 `watch_dbnums` 划的；`/health` 上那一格不管哪种触发都在。
    let outside_only = |trigger: &'static str| {
        CatalogueReconcileSnapshot::from_reconcile(
            "reconcile",
            trigger,
            &[],
            std::time::Duration::from_millis(3),
            CatalogueReconcile {
                behind_out_of_scope: vec![7997],
                ..CatalogueReconcile::default()
            },
        )
    };
    let quiet_outside = outside_only("periodic");
    assert!(quiet_outside.banner_lines().is_empty());
    assert_eq!(quiet_outside.behind_out_of_scope_libraries, vec![7997]);
    let json = serde_json::to_value(&quiet_outside).expect("serialises");
    assert_eq!(
        json["behind_out_of_scope_libraries"],
        serde_json::json!([7997])
    );
    let lines = outside_only("requested").banner_lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("没有落在旧目录上"), "{lines:?}");
    assert!(
        lines[1].contains("[reconcile]")
            && lines[1].contains("[7997]")
            && lines[1].contains("watch_dbnums")
            && lines[1].contains("不排工"),
        "{lines:?}"
    );
    let both = CatalogueReconcileSnapshot::from_reconcile(
        "reconcile",
        "periodic",
        &[],
        std::time::Duration::from_millis(3),
        CatalogueReconcile {
            stale: vec![7000],
            behind_out_of_scope: vec![7997],
            ..CatalogueReconcile::default()
        },
    );
    let lines = both.banner_lines();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].contains("1 个 CATA 库已前移"), "{lines:?}");
    assert!(lines[1].contains("[7997]"), "{lines:?}");
}

/// 逐个过期目录库收窗；收不了的记 `error`，**不**让一个库的失败挡住别的库。
/// 每窗收在调用方给的那份文件上（GitHub #47：这组设计库生成真读的那份，不一定是 MDB 声明那份）；
/// `None` = 当前 MDB 里没有这个库的文件。
fn collect_stale_catalogue_windows(
    spans: &[(u32, u32, u32, Option<PathBuf>)],
) -> Vec<StaleCatalogueWindow> {
    use crate::e3d_direct::cata_cascade_window::{
        CatalogueWindowReport, collect_catalogue_window_bounded,
    };
    spans
        .iter()
        .map(|(dbnum, base, target, file)| {
            let (dbnum, base, target) = (*dbnum, *base, *target);
            let failed = |error: String| StaleCatalogueWindow {
                report: CatalogueWindowReport::failed(dbnum, base, target, error),
                window: None,
            };
            let Some(file) = file else {
                return failed(format!("当前 MDB 没有 dbnum {dbnum} 的库文件"));
            };
            match collect_catalogue_window_bounded(
                dbnum,
                file,
                base,
                target,
                STARTUP_CATALOGUE_WINDOW_RECORD_CAP,
            ) {
                Ok(window) => StaleCatalogueWindow {
                    report: CatalogueWindowReport::from_window(&window),
                    window: Some(window),
                },
                Err(error) => failed(format!("{error:#}")),
            }
        })
        .collect()
}

/// 把过期目录库的窗口分成**种子**与**退化库**（2026-09-06 计划 P3 护栏）：
/// - 窗口收不了（`error`）→ 退化：这一窗变了什么是未知，不是零；
/// - 导入级窗口（候选超上限、没逐件读）→ 退化：本来就不是精确反查的形状；
/// - 变动件数 > [`CATALOGUE_CASCADE_SEED_CAP`] → 退化；
pub(super) fn split_catalogue_seeds(
    collected: &[StaleCatalogueWindow],
) -> (
    Vec<crate::model_domain::reverse_reference::CatalogueSeed>,
    BTreeMap<u32, String>,
) {
    use crate::model_domain::reverse_reference::CatalogueSeed;
    let mut seeds = Vec::new();
    let mut degraded = BTreeMap::new();
    for item in collected {
        let dbnum = item.report.dbnum;
        match &item.window {
            None => {
                degraded.insert(
                    dbnum,
                    format!(
                        "目录库 {dbnum} 的窗口 {}→{} 收不了，这一窗变了什么未知：{}",
                        item.report.base_sesno,
                        item.report.target_sesno,
                        item.report.error.as_deref().unwrap_or("原因未记")
                    ),
                );
            }
            Some(window) if window.truncated_candidates.is_some() => {
                degraded.insert(
                    dbnum,
                    format!(
                        "目录库 {dbnum} 的窗口 {}→{} 索引候选 {} 个，超过逐条读记录的上限 \
                         {STARTUP_CATALOGUE_WINDOW_RECORD_CAP}（导入级窗口，不是精确反查的形状）",
                        window.base_sesno,
                        window.target_sesno,
                        window.truncated_candidates.unwrap_or_default()
                    ),
                );
            }
            Some(window) if window.changes.len() > CATALOGUE_CASCADE_SEED_CAP => {
                degraded.insert(
                    dbnum,
                    format!(
                        "目录库 {dbnum} 的窗口 {}→{} 变动目录件 {} 个，超过逐件反查的阈值 \
                         {CATALOGUE_CASCADE_SEED_CAP}",
                        window.base_sesno,
                        window.target_sesno,
                        window.changes.len()
                    ),
                );
            }
            Some(window) => {
                seeds.extend(window.changes.iter().map(|change| CatalogueSeed {
                    refno: change.refno(),
                    noun: change.noun.clone(),
                }));
            }
        }
    }
    (seeds, degraded)
}

/// P3 主体：过期目录库的窗口 → 反查 → 排工。返回回执；`None` = 没有过期库。
/// 反查在阻塞任务里（纯文件 I/O：MDB 每个 CATA / DESI 库开一次、点查反向表、设计库 owner 链
/// 上卷）。排工只对**库级落款仍在旧目录上**的设计库（ADR-079）：落款已到新目录的库不重排
pub(super) async fn cascade_stale_catalogue_windows(
    increment: &dyn BatchQueue,
    collected: &[StaleCatalogueWindow],
    overrides: &CatalogueFileOverrides,
    members: &BTreeMap<u32, BTreeMap<u32, u32>>,
) -> Option<crate::model_domain::reverse_reference::CatalogueCascadeReport> {
    use crate::model_domain::reverse_reference::CatalogueCascadeReport;
    if collected.is_empty() {
        return None;
    }
    let (seeds, window_degraded) = split_catalogue_seeds(collected);
    // 目录库钉在窗口的 T 端（= 文件最新）；设计库取最新。
    let pinned: BTreeMap<u32, u32> = collected
        .iter()
        .map(|item| (item.report.dbnum, item.report.target_sesno))
        .collect();
    let service = match crate::model::service::E3dModelService::from_current().await
    {
        Ok(service) => service,
        Err(error) => {
            return Some(CatalogueCascadeReport::failed(format!(
                "open the current MDB for root resolution: {error:#}"
            )));
        }
    };
    let catalogue_files = overrides.clone();
    let mut cascade = match tokio::task::spawn_blocking(move || {
        run_catalogue_cascade(&service, &pinned, &seeds, &catalogue_files)
    })
    .await
    {
        Ok(Ok(cascade)) => cascade,
        Ok(Err(error)) => {
            return Some(CatalogueCascadeReport::failed(format!("{error:#}")));
        }
        Err(error) => {
            return Some(CatalogueCascadeReport::failed(format!(
                "reverse cascade task failed: {error}"
            )));
        }
    };
    // 设计侧引用者在 MDB 每个设计库里找；这一组只认组里的库（GitHub #47），别组的库在别组那一遍里各算各的。
    cascade.roots.retain(|dbnum, _| members.contains_key(dbnum));
    cascade
        .dependent_referrers
        .retain(|dbnum, _| members.contains_key(dbnum));
    cascade
        .design_referrers
        .retain(|dbnum, _| members.contains_key(dbnum));
    cascade
        .unrooted
        .retain(|dbnum, _| members.contains_key(dbnum));
    let mut report = catalogue_cascade_report_from(&cascade);
    for (dbnum, reason) in window_degraded {
        report.degraded.entry(dbnum).or_insert(reason);
    }
    match enqueue_catalogue_cascade(
        increment,
        &cascade,
        &report.degraded.keys().copied().collect(),
        collected,
        members,
    )
    .await
    {
        Ok(account) => {
            report.enqueued = account.enqueued;
            report.enqueued_degraded = account.enqueued_degraded;
            report.already_current = account.already_current;
            report.stamp_only = account.stamp_only;
            report.skipped_out_of_scope = account.skipped_out_of_scope;
            report.libraries_out_of_scope = account.libraries_out_of_scope;
        }
        Err(error) => {
            report.error = Some(format!("enqueue the reverse cascade roots: {error:#}"));
        }
    }
    Some(report)
}

/// 反查本体（阻塞）：MDB 成员 → [`crate::model_domain::reverse_reference::SourceDb`]，
fn run_catalogue_cascade(
    service: &crate::model::service::E3dModelService,
    pinned: &BTreeMap<u32, u32>,
    seeds: &[crate::model_domain::reverse_reference::CatalogueSeed],
    catalogue_files: &CatalogueFileOverrides,
) -> anyhow::Result<crate::model_domain::reverse_reference::ReverseCascade> {
    use crate::model_domain::reverse_reference::{
        SourceDb, expand_reverse_cascade, resolve_root_from_set,
    };
    let (pins, _) = crate::model::source_inputs::current_mdb_sources()?;
    let sources: Vec<SourceDb> = pins
        .into_iter()
        .filter(|pin| {
            pin.db_type.eq_ignore_ascii_case("DESI") || pin.db_type.eq_ignore_ascii_case("CATA")
        })
        .map(|pin| {
            let dbnum = pin.dbnum as u32;
            let file = if pin.db_type.eq_ignore_ascii_case("CATA") {
                catalogue_files.get(&dbnum).cloned().unwrap_or(pin.file)
            } else {
                pin.file
            };
            SourceDb {
                dbnum,
                sesno: pinned.get(&dbnum).copied(),
                db_type: pin.db_type,
                file,
            }
        })
        .collect();
    let unit_types = crate::model_domain::generation_root::configured_delivery_unit_types();
    let mut set = None;
    expand_reverse_cascade(&sources, seeds, |dbnum, referrer| {
        if set.is_none() {
            set = Some(service.build_set(dbnum, None)?);
        }
        let set = set.as_ref().expect("just built");
        Ok(resolve_root_from_set(set, &unit_types, referrer))
    })
}

/// [`enqueue_catalogue_cascade`] 的账。
#[derive(Debug, Default)]
struct CatalogueCascadeEnqueue {
    enqueued: BTreeMap<u32, usize>,
    enqueued_degraded: BTreeMap<u32, usize>,
    already_current: usize,
    stamp_only: Vec<u32>,
    skipped_out_of_scope: usize,
    libraries_out_of_scope: Vec<u32>,
}

/// 把反查命中的根与退化库排成**带明确根名单与库级目录落款的 ModelOnly 任务**（每个设计库一条）。
/// 「落款仍在旧目录上」是**库级**判据（ADR-079：随 `gen_root` 退役，逐根落款收成每库一份
/// `dbnum_watermark.model_catalogue_sessions`）：逐个过期目录库 `X → T_X` 问一次
/// - 退化的目录库（窗口收不了 / 导入级 / 超阈 / 反查自己判的）→ 落款仍旧的库把 `DbSet@T` 上的
/// [`DiscoveredBatch::regen_roots`] 进队列行、随冻结进任务，任务体并进自己的工作单——目录级联与
/// 别的模型工作一样，是一个 dbnum 任务的事，不是第二条队列。
async fn enqueue_catalogue_cascade(
    increment: &dyn BatchQueue,
    cascade: &crate::model_domain::reverse_reference::ReverseCascade,
    degraded: &BTreeSet<u32>,
    collected: &[StaleCatalogueWindow],
    libraries: &BTreeMap<u32, BTreeMap<u32, u32>>,
) -> anyhow::Result<CatalogueCascadeEnqueue> {
    let mut account = CatalogueCascadeEnqueue::default();
    // `libraries` = 这一组设计库的库级落款（GitHub #47：按目录文件分组，窗口的 `T_X` 是这组读的那份文件上的）。
    let mut behind: BTreeMap<u32, BTreeMap<u32, u32>> = BTreeMap::new();
    let mut behind_degraded: BTreeSet<u32> = BTreeSet::new();
    for item in collected {
        let (cata, target) = (item.report.dbnum, item.report.target_sesno);
        for dbnum in libraries_behind_catalogue(libraries, cata, target) {
            behind.entry(dbnum).or_default().insert(cata, target);
            if degraded.contains(&cata) {
                behind_degraded.insert(dbnum);
            }
        }
    }
    let in_scope = |dbnum: u32| increment.watch_admits(dbnum);
    // 设计库 → （文件最新版本，要重算的根 refno → noun）。
    let mut planned: BTreeMap<
        u32,
        (
            crate::model::source::SourceVersion,
            BTreeMap<String, String>,
        ),
    > = BTreeMap::new();
    let mut versions: BTreeMap<u32, Option<crate::model::source::SourceVersion>> =
        BTreeMap::new();
    // 1. 反查命中的根：所在库落款仍旧的排；库落款已到 T 的算「已重算过」。
    for (dbnum, roots) in &cascade.roots {
        if !in_scope(*dbnum) {
            account.skipped_out_of_scope += roots.len();
            continue;
        }
        if !behind.contains_key(dbnum) {
            account.already_current += roots.len();
            continue;
        }
        let version = latest_design_version(&mut versions, *dbnum)
            .await
            .with_context(|| format!("dbnum {dbnum} 取不到文件最新会话，命中的根排不了"))?;
        let bucket = &mut planned
            .entry(*dbnum)
            .or_insert_with(|| (version, BTreeMap::new()))
            .1;
        for root in roots {
            if bucket
                .insert(root.refno.clone(), root.noun.clone())
                .is_none()
            {
                *account.enqueued.entry(*dbnum).or_default() += 1;
            }
        }
    }
    // 2. 退化目录库：落款仍旧的库把 `DbSet@T` 上的全部根都排（已在 1 里排过的不重复计）。
    for dbnum in behind_degraded {
        if !in_scope(dbnum) {
            account.skipped_out_of_scope += 1;
            continue;
        }
        let version = latest_design_version(&mut versions, dbnum)
            .await
            .with_context(|| format!("dbnum {dbnum} 取不到文件最新会话，退化库的根排不了"))?;
        let roots =
            crate::model::window_root_plan::enumerate_target_roots(dbnum, version.sesno)
                .await
                .with_context(|| {
                    format!("dbnum {dbnum} 枚举不出 DbSet@{} 的生成根", version.sesno)
                })?;
        let bucket = &mut planned
            .entry(dbnum)
            .or_insert_with(|| (version, BTreeMap::new()))
            .1;
        for root in roots {
            if bucket
                .insert(root.root.to_pdms_str(), root.noun.clone())
                .is_none()
            {
                *account.enqueued_degraded.entry(dbnum).or_default() += 1;
            }
        }
    }
    // 3. 落款仍旧、却一根都没排的库：只为盖落款排一条空名单任务。被监听限定挡掉的库记下来、横幅点名：
    //    静默 `continue` 就是 GitHub #67 的形状（核对已先按限定域分过一次，这里本该恒空，留作护栏）。
    for dbnum in behind.keys().copied() {
        if planned.contains_key(&dbnum) {
            continue;
        }
        if !in_scope(dbnum) {
            account.libraries_out_of_scope.push(dbnum);
            continue;
        }
        let Ok(version) = latest_design_version(&mut versions, dbnum).await else {
            continue;
        };
        planned.insert(dbnum, (version, BTreeMap::new()));
        account.stamp_only.push(dbnum);
    }
    // 4. 每个设计库一条 ModelOnly 任务，名单与落款随行。已有排队行就并进去（名单取并集、落款取
    let project = aios_core::get_db_option().project_name.clone();
    for (dbnum, (version, roots)) in planned {
        let latest = version.sesno as i32;
        // 模型阶段关闭时不消费目录级联。保留旧落款，属性依赖刷新仍可独立运行。
        if !crate::options::model_incremental() {
            continue;
        }
        if crate::model_domain::model_type_scope::still_deferred(dbnum, latest)
            && roots.values().any(|noun| {
                noun.trim().is_empty() || !crate::model_domain::model_type_scope::admits(noun)
            })
        {
            // 该会话已试过同一份类型名单，等名单或输入变化。未完成的级联仍由旧落款驱动。
            continue;
        }
        let found = DiscoveredBatch {
            project: project.clone(),
            dbnum,
            db_type: version.db_type.clone(),
            phase: DataPhase::Design,
            epoch_id: 0,
            intent: BatchIntent::ModelOnly,
            // 下限 = 目标：规划器不开窗（模型水位等于右端即追平），进工作单的只有名单与账本里还欠着的根。
            model_start_sesno: Some(latest),
            file_name: version
                .file
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            path: version.file.clone(),
            applied_sesno: latest,
            file_latest_sesno: latest,
            previous_observed_sesno: latest,
            first_pending_sesno_time: None,
            file_latest_sesno_time: version.session_time.clone(),
            reinit_requested: false,
            regen_roots: roots
                .into_iter()
                .map(|(refno, noun)| RegenRoot { refno, noun })
                .collect(),
            catalogue_stamps: behind.get(&dbnum).cloned().unwrap_or_default(),
        };
        let outcome = increment.enqueue(&found, false);
        println!(
            "目录级联已排 ModelOnly 任务 dbnum={dbnum} roots={} stamps={:?} target={latest} outcome={:?} task={}",
            found.regen_roots.len(),
            found.catalogue_stamps,
            outcome.outcome,
            outcome.info.task_id
        );
    }
    Ok(account)
}
/// 设计库文件最新会话，同一库只问一次（`latest_source_version` 自己还有按文件戳的缓存）。
async fn latest_design_version(
    versions: &mut BTreeMap<u32, Option<crate::model::source::SourceVersion>>,
    dbnum: u32,
) -> anyhow::Result<crate::model::source::SourceVersion> {
    if !versions.contains_key(&dbnum) {
        let version = tokio::task::spawn_blocking(move || {
            crate::model::source::latest_source_version(dbnum)
        })
        .await
        .ok()
        .and_then(Result::ok);
        versions.insert(dbnum, version);
    }
    versions[&dbnum]
        .clone()
        .ok_or_else(|| anyhow::anyhow!("no readable latest session for dbnum {dbnum}"))
}
