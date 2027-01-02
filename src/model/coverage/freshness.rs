//! 模型覆盖与目标的只读新鲜度判据（ADR-058 / ADR-079 / ADR-089）。
//! 统一回答「模型或投影回执相对当前数据与目录文件是否仍有效」，无任何写调度副作用。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use aios_increment::DataPhase;
use crate::model::service::model_file_identity_digest;
use crate::model::types::{ModelFileTarget, ModelTarget};
use aios_core::{RefnoEnum, SUL_DB};
use anyhow::Context;
use serde::Deserialize;
use surrealdb::{Surreal, engine::any::Any};

/// 一条目录落款里与凭证判据有关的两格（库级 `model_catalogue_sessions[*]`，ADR-079）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub(crate) struct CatalogueStamp {
    #[serde(default)]
    pub dbnum: Option<u32>,
    #[serde(default)]
    pub session: Option<u32>,
}

impl From<crate::store_ops::dbnum_state::CatalogueStampRow> for CatalogueStamp {
    fn from(row: crate::store_ops::dbnum_state::CatalogueStampRow) -> Self {
        Self {
            dbnum: Some(row.dbnum),
            session: Some(row.session),
        }
    }
}

/// 目录落款是否仍覆盖此刻的目录文件（纯函数，H1 (c)）。
/// 同为单调判据：ensure 用更新的目录算过、记录比文件新，不是过期）。`latest(dbnum) == None`
/// ——不在当前 MDB、stat 不到——是**未知**，不算过期，与 [`stale_catalogue_dbnums`] 同一口径：
/// 判成过期会让一个读不到的目录库把每次显示都变成重算。缺 `dbnum` / `session` 的历史落款同样放行。
pub(crate) fn catalogue_stamps_current(
    stamps: &[CatalogueStamp],
    latest: impl Fn(u32) -> Option<u32>,
) -> bool {
    stamps
        .iter()
        .all(|stamp| match (stamp.dbnum, stamp.session) {
            (Some(dbnum), Some(session)) => latest(dbnum).is_none_or(|now| session >= now),
            _ => true,
        })
}

/// 这个生成根的完成凭证是否覆盖当前生成源版本。
/// 仅有 `inst_relate` 行不构成缓存命中：它可能属于较早会话。凭证会话号**不早于**文件最新会话
pub async fn generation_root_cache_current(root_refno: &str) -> anyhow::Result<bool> {
    Ok(generation_roots_cache_current(&[root_refno.to_string()])
        .await?
        .contains(root_refno))
}

/// 库级凭证的两半（ADR-079）：这个库的模型追平到哪一版、照的是哪几版目录。`None` = 库上没有水位行。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LibraryCredential {
    /// `dbnum_watermark.model_sesno`；`0` = 从没追平过。
    pub model_sesno: i32,
    /// `dbnum_watermark.model_catalogue_sessions`。
    pub catalogue: Vec<CatalogueStamp>,
}

/// 一根的凭证判据（纯函数，ADR-079）：**库级承诺 ∨ 根级按需生成**，且这根在本进程里没有失败悬着。
///   生成的根走这一半（它照的目录版本由投影回执那一半核，`on_demand_model::memory_root_current`）；
#[cfg(test)]
pub(crate) fn root_credential_covers(
    library: Option<&LibraryCredential>,
    ledger_entry: Option<&crate::model_domain::model_root_ledger::RootEntry>,
    required_sesno: i32,
    catalogue_latest: impl Fn(u32) -> Option<u32>,
) -> bool {
    credential_state(library, ledger_entry, required_sesno, catalogue_latest)
        == CredentialState::Current
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CredentialState {
    Current,
    Missing,
    StaleCatalogue,
    Failed,
}

fn credential_state(
    library: Option<&LibraryCredential>,
    ledger_entry: Option<&crate::model_domain::model_root_ledger::RootEntry>,
    required_sesno: i32,
    catalogue_latest: impl Fn(u32) -> Option<u32>,
) -> CredentialState {
    if ledger_entry.is_some_and(|entry| !entry.is_settled()) {
        return CredentialState::Failed;
    }
    if library.is_some_and(|lib| !catalogue_stamps_current(&lib.catalogue, catalogue_latest)) {
        return CredentialState::StaleCatalogue;
    }
    if library.is_some_and(|lib| lib.model_sesno > 0 && lib.model_sesno >= required_sesno)
        || ledger_entry.is_some_and(|entry| {
            crate::model::source::credential_covers(Some(entry.source_end_sesno), required_sesno)
        })
    {
        CredentialState::Current
    } else {
        CredentialState::Missing
    }
}

/// Batch form used by subtree display: resolve file versions off-thread once,
/// 先核对设计库实际选择的目录文件。相同目录号如选中了不同路径，分别取最新会话。
pub async fn generation_roots_cache_current(
    root_refnos: &[String],
) -> anyhow::Result<HashSet<String>> {
    if root_refnos.is_empty() {
        return Ok(HashSet::new());
    }
    let requested = root_refnos.to_vec();
    let versions = tokio::task::spawn_blocking(move || {
        requested
            .into_iter()
            .map(|root_refno| {
                let root = crate::model::types::parse_refno(&root_refno)?;
                let version = crate::model::source::root_source_version(root)
                    .with_context(|| format!("生成根 {root_refno} 无法判定生成源版本"))?;
                anyhow::Ok((root_refno, version.dbnum, version.sesno as i32))
            })
            .collect::<anyhow::Result<Vec<_>>>()
    })
    .await
    .map_err(|error| anyhow::anyhow!("resolve model sources task failed: {error}"))??;

    let mut libraries: BTreeMap<u32, Option<LibraryCredential>> = BTreeMap::new();
    for dbnum in versions
        .iter()
        .map(|(_, dbnum, _)| *dbnum)
        .collect::<BTreeSet<_>>()
    {
        libraries.insert(dbnum, library_credential_on(&SUL_DB, dbnum).await?);
    }
    // 目录文件最新会话：这批库的落款提到的每个目录库问一次。读不到的留 `None`（未知）。
    let pairs = libraries
        .iter()
        .filter_map(|(&design, lib)| Some((design, lib.as_ref()?)))
        .flat_map(|(design, lib)| {
            lib.catalogue
                .iter()
                .filter_map(move |stamp| Some((design, stamp.dbnum?)))
        })
        .collect::<BTreeSet<_>>();
    let catalogue_latest = if pairs.is_empty() {
        BTreeMap::new()
    } else {
        tokio::task::spawn_blocking(move || {
            let Ok(choice) = crate::model::service::CatalogueFileChoice::current() else {
                return BTreeMap::new();
            };
            let mut cache = BTreeMap::new();
            pairs
                .into_iter()
                .map(|(design, cata)| {
                    let latest = choice
                        .for_library(design, cata)
                        .or_else(|| choice.declared(cata))
                        .and_then(|path| {
                            *cache.entry((cata, path.clone())).or_insert_with(|| {
                                crate::model::source::latest_source_version_of_file(
                                    cata, "CATA", &path,
                                )
                                .ok()
                                .map(|v| v.sesno)
                            })
                        });
                    ((design, cata), latest)
                })
                .collect()
        })
        .await
        .map_err(|error| anyhow::anyhow!("resolve catalogue versions task failed: {error}"))?
    };
    let durable_fallback_allowed = !crate::options::data_face().is_read_through()
        && crate::options::store_mode().is_durable();
    Ok(judge_generation_roots_cache_current_with(
        versions,
        &libraries,
        |design, dbnum| catalogue_latest.get(&(design, dbnum)).copied().flatten(),
        |dbnum, root| crate::model_domain::model_root_ledger::entry(dbnum, root),
        durable_fallback_allowed,
        |roots| async move { durable_roots_model_sesnos(&roots).await },
    )
    .await)
}

/// [`generation_roots_cache_current`] 的判定与持久库兜底回读本体（GitHub #146 / #168）。
pub(super) async fn judge_generation_roots_cache_current_with<L, E, F, Fut>(
    versions: Vec<(String, u32, i32)>,
    libraries: &BTreeMap<u32, Option<LibraryCredential>>,
    catalogue_latest: L,
    mut ledger_entry: E,
    durable_fallback_allowed: bool,
    fetch_durable: F,
) -> HashSet<String>
where
    L: Fn(u32, u32) -> Option<u32>,
    E: FnMut(u32, RefnoEnum) -> Option<crate::model_domain::model_root_ledger::RootEntry>,
    F: FnOnce(Vec<RefnoEnum>) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<HashMap<RefnoEnum, i64>>>,
{
    let mut current: HashSet<String> = HashSet::new();
    let mut uncovered: Vec<(String, RefnoEnum, i32)> = Vec::new();
    for (root_refno, dbnum, required_sesno) in versions {
        let parsed_root = crate::model_domain::model_root_ledger::parse_root(&root_refno);
        let entry = parsed_root.and_then(|root| ledger_entry(dbnum, root));
        match credential_state(
            libraries.get(&dbnum).and_then(Option::as_ref),
            entry.as_ref(),
            required_sesno,
            |cata| catalogue_latest(dbnum, cata),
        ) {
            CredentialState::Current => {
                current.insert(root_refno);
            }
            CredentialState::Missing => {
                if let Some(root) = parsed_root {
                    uncovered.push((root_refno, root, required_sesno));
                }
            }
            CredentialState::StaleCatalogue | CredentialState::Failed => {}
        }
    }
    if uncovered.is_empty() || !durable_fallback_allowed {
        return current;
    }
    let roots_to_query = uncovered
        .iter()
        .map(|(_, root, _)| *root)
        .collect::<Vec<_>>();
    let durable_sesnos = match fetch_durable(roots_to_query).await {
        Ok(sesnos) => sesnos,
        Err(error) => {
            log::warn!(
                "[model-coverage] 按根回读持久库 model_sesno 失败（{} 个未命中根按不当前处理）: {error:#}",
                uncovered.len()
            );
            return current;
        }
    };
    for (root_refno, root, required_sesno) in uncovered {
        if let Some(&sesno) = durable_sesnos.get(&root)
            && i32::try_from(sesno).is_ok_and(|durable_sesno| {
                crate::model::source::credential_covers(
                    Some(durable_sesno),
                    required_sesno,
                )
            })
        {
            current.insert(root_refno);
        }
    }
    current
}

/// 按根回读持久库 `model_sesno` 的单根四路查询（`inst_relate` / `tubi_relate` × `anc CONTAINS` / `in =`）。
/// 两路分开写以各自走 `idx_*_anc` 与 `idx_*_in`（合成 `OR` 会让优化器退回扫表）；每路取 `math::min`
/// 而不是无序 `LIMIT 1` 再取 `max`（GitHub #168）：`anc CONTAINS <外层根>` 同时命中子树内嵌套子根的行，
/// 子根在更新会话单独重建后 `max` 会把子根的新版本号冒充成外层旧根的版本。同根内部未触记录的旧 `model_sesno`
/// 在基线未落按需全量重算下不存在，而在已初始化库下已有 `dbnum_watermark.model_sesno` 兜底。
/// 注意 SurrealDB 2.1 对 `GROUP ALL` 不会因 `SELECT VALUE` 解包对象，故用显式别名 `AS s` 解出。
pub(crate) fn durable_root_min_sesno_queries(root: RefnoEnum) -> [String; 4] {
    let e3d_root = crate::model_domain::generation_root::refno_to_e3d(root);
    let packed = crate::model::memory_store::packed_refno(e3d_root);
    let owner = root.to_pe_key();
    [
        format!(
            "SELECT math::min(model_sesno) AS s FROM inst_relate WHERE anc CONTAINS {packed} AND model_sesno != NONE AND model_sesno > 0 GROUP ALL"
        ),
        format!(
            "SELECT math::min(model_sesno) AS s FROM inst_relate WHERE in = {owner} AND model_sesno != NONE AND model_sesno > 0 GROUP ALL"
        ),
        format!(
            "SELECT math::min(model_sesno) AS s FROM tubi_relate WHERE anc CONTAINS {packed} AND model_sesno != NONE AND model_sesno > 0 GROUP ALL"
        ),
        format!(
            "SELECT math::min(model_sesno) AS s FROM tubi_relate WHERE in = {owner} AND model_sesno != NONE AND model_sesno > 0 GROUP ALL"
        ),
    ]
}

/// 从持久库（RocksDB）按生成根批量查回已落盘的保守 `model_sesno`（2026-11-13 GitHub #146；#168 改取最小值）。
/// 未建立库级水位的库上按需生成的结果会通过 write-behind 落盘，每条 `inst_relate` / `tubi_relate`
pub async fn durable_roots_model_sesnos(
    roots: &[RefnoEnum],
) -> anyhow::Result<HashMap<RefnoEnum, i64>> {
    if roots.is_empty()
        || crate::options::data_face().is_read_through()
        || !crate::options::store_mode().is_durable()
    {
        return Ok(HashMap::new());
    }
    durable_roots_model_sesnos_on(&SUL_DB, roots).await
}

pub async fn durable_roots_model_sesnos_on(
    db: &Surreal<Any>,
    roots: &[RefnoEnum],
) -> anyhow::Result<HashMap<RefnoEnum, i64>> {
    #[derive(Deserialize)]
    struct MinSesnoRow {
        #[serde(default)]
        s: Option<i64>,
    }

    let mut unique_roots = Vec::new();
    let mut seen = HashSet::new();
    for &root in roots {
        if seen.insert(root) {
            unique_roots.push(root);
        }
    }
    let mut out = HashMap::new();
    for chunk in unique_roots.chunks(32) {
        let mut sql = String::new();
        for root in chunk {
            for query in durable_root_min_sesno_queries(*root) {
                sql.push_str(&query);
                sql.push_str(";\n");
            }
        }
        let mut response = db.query(sql).await?.check()?;
        for (idx, root) in chunk.iter().enumerate() {
            let base = idx * 4;
            let mut conservative: Option<i64> = None;
            for offset in 0..4 {
                let rows: Vec<MinSesnoRow> = response.take(base + offset)?;
                for v in rows.into_iter().filter_map(|row| row.s) {
                    if v > 0 {
                        conservative = Some(conservative.map_or(v, |prev| prev.min(v)));
                    }
                }
            }
            if let Some(sesno) = conservative {
                out.insert(*root, sesno);
            }
        }
    }
    Ok(out)
}

/// 库级凭证：这个库追平到哪一版（`dbnum_watermark.model_sesno`）、照的哪几版目录
/// （`model_catalogue_sessions`，ADR-079）。
/// 任务收尾只在这一版的根**全部**落进去时才盖水位（ADR-072 D4 / `task_end::render_task_end_tail`
/// `CompletionReceipt` 收据再交叉核验的那一路随 publish 阶段退了。`None` = 库上没有水位行。
async fn library_credential_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<Option<LibraryCredential>> {
    #[derive(Deserialize)]
    struct Row {
        #[serde(default)]
        model_sesno: Option<i32>,
        #[serde(default)]
        model_catalogue_sessions:
            Option<Vec<crate::store_ops::dbnum_state::CatalogueStampRow>>,
        #[serde(default)]
        model_catalogue_observations: Option<Vec<crate::store_ops::dbnum_state::CatalogueStampRow>>,
    }
    if std::ptr::eq(db, &*SUL_DB) {
        return Ok(crate::store_ops::dbnum_state::read(dbnum)
            .await?
            .map(|state| LibraryCredential {
                model_sesno: state.model_sesno,
                catalogue: state
                    .model_catalogue_sessions
                    .into_iter()
                    .chain(state.model_catalogue_observations)
                    .map(Into::into)
                    .collect(),
            }));
    }
    let row: Option<Row> = db
        .query(format!(
            "SELECT model_sesno, model_catalogue_sessions, model_catalogue_observations FROM ONLY dbnum_watermark:{dbnum};"
        ))
        .await?
        .check()?
        .take(0)?;
    Ok(row.map(|row| LibraryCredential {
        model_sesno: row.model_sesno.unwrap_or_default(),
        catalogue: row
            .model_catalogue_sessions
            .unwrap_or_default()
            .into_iter()
            .chain(row.model_catalogue_observations.unwrap_or_default())
            .map(Into::into)
            .collect(),
    }))
}

/// 库级模型覆盖：这个库追平到哪一版——就是 `dbnum_watermark.model_sesno`。`None` = 从没追平过。
async fn library_coverage_on(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<Option<i32>> {
    Ok(library_credential_on(db, dbnum)
        .await?
        .map(|library| library.model_sesno)
        .filter(|sesno| *sesno > 0))
}

/// ADR-079：凭证判据 = 库级承诺 ∨ 根级按需生成，账本里悬着的失败一票否决。
/// ADR-025 模型门：这个库的模型是否追平**文件最新会话**、且本进程里没有根悬着失败。
/// 标尺是文件最新，不是 `applied_sesno`（ADR-054：水位只承诺数据落库，不是生成时点；
pub async fn model_coverage_current(dbnum: u32) -> anyhow::Result<bool> {
    // Meta 库（SYST/DICT/COMM/MISC/GLB/GLOB）没有模型半边：`watch_dbnums` 收窄到
    // SYST 这类库时，MDB 成员表里没有它的库文件，`latest_source_version` 只会报
    // 「没有 dbnum N 的库文件」，空闲轮每轮刷错、模型就绪门永不过。库无模型可
    if crate::store_ops::dbnum_state::read(dbnum)
        .await?
        .is_some_and(|state| meta_library_is_vacuously_current(&state.db_type))
    {
        return Ok(true);
    }
    let target = tokio::task::spawn_blocking(move || {
        crate::model::source::latest_source_version(dbnum)
    })
    .await
    .map_err(|error| {
        anyhow::anyhow!("model coverage dbnum={dbnum} source read panicked: {error}")
    })??;
    let covered = library_coverage_on(&SUL_DB, dbnum)
        .await?
        .is_some_and(|sesno| sesno >= target.sesno as i32);
    let chasing = crate::model_domain::model_root_ledger::census(dbnum).chasing;
    Ok(covered && chasing == 0)
}

/// Meta 库没有模型半边，模型覆盖对它们恒真——与 `room_half_applies` 用同一个
/// `DataPhase` 判相（SYST/DICT/COMM/MISC/GLB/GLOB）。
pub(super) fn meta_library_is_vacuously_current(db_type: &str) -> bool {
    DataPhase::of_db_type(db_type) == DataPhase::Meta
}

/// 回执里设计项 / 目录项的会话怎么对文件最新会话（ADR-089 D1 / D5）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionRule {
    /// 回执会话 ≤ 文件最新即可：「落后」不是「过期」，中间的窗口有没有碰到这根由库级承诺回答
    NotBehind,
    /// 回执会话必须等于文件最新：没有库级承诺可听（读穿 / 只写内存形态下水位行不在或没盖到）时的退路，
    Exact,
}

/// 目标里的一项对此刻的文件（纯判据，[`target_current`] 逐项调）：身份摘要相同（冻结锚，
/// 任何窗口落地后每个未触根都被判过期、按需显示整根重算；E3D 每次登录给 DESI 写一个只有 DBMDAT 的会话，
/// 让这件事天天发生（GitHub #65，夹具 8023 `db-20261024-211524-000008` 700→701 `advance=953`）。
fn target_file_current(
    file: &ModelFileTarget,
    latest_sesno: u32,
    identity_now: &str,
    rule: SessionRule,
) -> bool {
    let session_ok = !file.session_tracked()
        || match rule {
            SessionRule::NotBehind => file.session <= latest_sesno,
            SessionRule::Exact => file.session == latest_sesno,
        };
    session_ok && identity_now == file.digest
}

// Reuse the generator's identity recipe; inspect only its recorded dependencies.
pub(crate) fn target_current(target: &ModelTarget) -> anyhow::Result<bool> {
    target_current_under(target, SessionRule::NotBehind)
}

/// [`target_current`] 的带规则版：读穿 / 只写内存形态没有库级承诺可听时传 [`SessionRule::Exact`]（ADR-089 D5）。
pub(crate) fn target_current_under(
    target: &ModelTarget,
    rule: SessionRule,
) -> anyhow::Result<bool> {
    for file in std::iter::once(&target.design).chain(target.catalogue.iter()) {
        let path = Path::new(&file.file);
        let latest =
            crate::model::source::latest_source_version_of_file(file.dbnum, &file.db_type, path)?;
        // 说清是哪一项、差在会话还是身份：此前这一句被 `unwrap_or(false)` 与「正在后台生成」
        // 盖住，日志里没有一行说得出这根的模型为什么不算新。
        let stale = |reason: String| {
            println!(
                "[模型目标核对] {} {} 已过期：{reason}（{}）",
                file.db_type, file.dbnum, file.file
            );
            Ok(false)
        };
        if file.session_tracked() && file.session > latest.sesno {
            // 回拨：文件被换回更早的世代。锚在这个会话上算不出来，先说清再返回。
            return stale(format!(
                "回执会话 {} 超前于文件最新 {}（文件被回拨）",
                file.session, latest.sesno
            ));
        }
        let identity = aios_e3d_record::frozen_source::model_file_identity(
            path,
            file.session_tracked().then_some(file.session),
        )?;
        if !target_file_current(file, latest.sesno, &identity, rule) {
            return stale(if file.session_tracked() && file.session != latest.sesno {
                format!(
                    "会话 {} → 文件最新 {}（没有库级承诺可听，按等值判）",
                    file.session, latest.sesno
                )
            } else {
                format!(
                    "身份 {} → 现算 {identity}（换了文件或同号会话内容不同）",
                    file.digest
                )
            });
        }
    }
    let attlib = crate::e3d_direct::direct_store::DirectSchema::template_dir_from_env()?.join("attlib.dat");
    let attlib_current = model_file_identity_digest(&attlib, 0)? == target.template_attlib_digest;
    if !attlib_current {
        println!(
            "[模型目标核对] 模板 attlib.dat 已换版：记摘要 {}（{}）",
            target.template_attlib_digest,
            attlib.display()
        );
    }
    Ok(attlib_current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_root_is_current_when_the_library_promise_or_its_own_ledger_entry_covers_the_file() {
        use crate::model_domain::model_root_ledger::{RootEntry, RootOutcome};
        let stamp = |dbnum: u32, session: u32| CatalogueStamp {
            dbnum: Some(dbnum),
            session: Some(session),
        };
        let latest = |dbnum: u32| (dbnum == 7000).then_some(12);
        let library = LibraryCredential {
            model_sesno: 26,
            catalogue: vec![stamp(7000, 12)],
        };
        let generated = |sesno: i32| RootEntry {
            noun: "BRAN".into(),
            outcome: RootOutcome::Generated,
            source_end_sesno: sesno,
            failure_streak: 0,
            consecutive_failures: 0,
            retry_at: None,
        };
        let failed = RootEntry {
            noun: "BRAN".into(),
            outcome: RootOutcome::Failed {
                error: "boom".into(),
            },
            source_end_sesno: 26,
            failure_streak: 1,
            consecutive_failures: 1,
            retry_at: None,
        };
        // 库追平到 26、目录落款追平：账本里没有的根命中；要求 27 就不命中。
        assert!(root_credential_covers(Some(&library), None, 26, latest));
        assert!(!root_credential_covers(Some(&library), None, 27, latest));
        // 库级不够，按需生成到了 27：根级那一半命中。
        assert!(root_credential_covers(
            Some(&library),
            Some(&generated(27)),
            27,
            latest
        ));
        assert!(!root_credential_covers(
            Some(&library),
            Some(&generated(26)),
            27,
            latest
        ));
        // 账本里悬着失败：库级承诺也救不了。
        assert!(!root_credential_covers(
            Some(&library),
            Some(&failed),
            26,
            latest
        ));
        // 账本的设计会话不足以推翻已知目录过期。
        let stale_catalogue = LibraryCredential {
            model_sesno: 26,
            catalogue: vec![stamp(7000, 11)],
        };
        assert!(!root_credential_covers(
            Some(&stale_catalogue),
            None,
            26,
            latest
        ));
        assert!(!root_credential_covers(
            Some(&stale_catalogue),
            Some(&generated(26)),
            26,
            latest
        ));
        // 没有水位行 / 从没追平：只看根级。
        assert!(!root_credential_covers(None, None, 1, latest));
        let never = LibraryCredential {
            model_sesno: 0,
            catalogue: Vec::new(),
        };
        assert!(!root_credential_covers(Some(&never), None, 1, latest));
        assert!(root_credential_covers(
            Some(&never),
            Some(&generated(1)),
            1,
            latest
        ));
    }


    #[test]
    fn catalogue_stamps_are_current_only_when_no_stamp_is_behind_its_file() {
        let stamp = |dbnum: u32, session: u32| CatalogueStamp {
            dbnum: Some(dbnum),
            session: Some(session),
        };
        let latest = |dbnum: u32| match dbnum {
            7000 => Some(12),
            5052 => Some(185),
            _ => None,
        };
        // 没有目录依赖的根（历史行 / 纯设计几何）：目录那一半恒真。
        assert!(catalogue_stamps_current(&[], latest));
        // 两个目录库都追平 → 命中；其中一个早于文件最新 → 未命中。
        assert!(catalogue_stamps_current(
            &[stamp(7000, 12), stamp(5052, 185)],
            latest
        ));
        assert!(!catalogue_stamps_current(
            &[stamp(7000, 11), stamp(5052, 185)],
            latest
        ));
        assert!(!catalogue_stamps_current(
            &[stamp(7000, 12), stamp(5052, 184)],
            latest
        ));
        // 落款比文件还新（ensure 用更新的目录算过、文件随后没变）：单调判据，仍命中。
        assert!(catalogue_stamps_current(&[stamp(7000, 13)], latest));
        // 不在当前 MDB / 读不到的目录库：未知不算过期，不许把每次显示变成重算。
        assert!(catalogue_stamps_current(&[stamp(9999, 1)], latest));
        // 历史落款缺 dbnum 或 session：同样放行。
        assert!(catalogue_stamps_current(
            &[CatalogueStamp {
                dbnum: Some(7000),
                session: None,
            }],
            latest
        ));
        assert!(catalogue_stamps_current(
            &[CatalogueStamp {
                dbnum: None,
                session: Some(1),
            }],
            latest
        ));
    }


    /// `target_current` 逐根跑（`on_demand_model::memory_root_current`），只为取一个
    /// 模板目录就重载整套 schema 会把按需生成拖垮——`DbOption` 与 schema root 在一个
    #[test]
    fn identity_checks_do_not_reload_the_schema_for_a_template_path() {
        let body = include_str!("freshness.rs")
            .split_once("pub(crate) fn target_current(")
            .expect("target_current exists")
            .1
            .split_once("\n#[cfg(test)]")
            .expect("target_current end").0;
        assert!(body.contains("template_dir_from_env()"), "{body}");
        assert!(!body.contains("open_from_env()"), "{body}");
    }

    /// 会话位 0 的项（字典库）只比身份；记了会话的项身份要对上、会话按规则对。AMS 的六本字典库文件最新
    #[test]
    fn dictionary_targets_are_judged_by_identity_alone() {
        let file = |db_type: &str, session: u32, digest: &str| ModelFileTarget {
            dbnum: 5100,
            db_type: db_type.into(),
            file: "acp5100".into(),
            session,
            digest: digest.into(),
        };
        let dict = file("DICT", 0, "d@0");
        for rule in [SessionRule::NotBehind, SessionRule::Exact] {
            assert!(target_file_current(&dict, 27, "d@0", rule), "字典库文件最新会话 27 ≠ 记的 0 不算过期");
            assert!(!target_file_current(&dict, 27, "d@1", rule), "字典库换了文件 / 走了新会话才算过期");
        }
    }

    #[test]
    fn a_receipt_behind_the_file_is_stale_only_without_a_library_promise() {
        let design = ModelFileTarget {
            dbnum: 8000,
            db_type: "DESI".into(),
            file: "ams8000_0001".into(),
            session: 11,
            digest: "anchor@11".into(),
        };
        assert!(target_file_current(
            &design,
            11,
            "anchor@11",
            SessionRule::NotBehind
        ));
        assert!(target_file_current(
            &design,
            11,
            "anchor@11",
            SessionRule::Exact
        ));
        assert!(target_file_current(&design, 12, "anchor@11", SessionRule::NotBehind), "落后不是过期（登录写的会话）");
        assert!(!target_file_current(&design, 12, "anchor@11", SessionRule::Exact), "没有库级承诺时落后就是过期");
        for rule in [SessionRule::NotBehind, SessionRule::Exact] {
            assert!(!target_file_current(&design, 10, "anchor@11", rule), "回执超前于文件（回拨）是过期");
            assert!(!target_file_current(&design, 11, "anchor@11-replaced", rule), "同号会话换了文件是过期");
            assert!(!target_file_current(&design, 12, "anchor@11-replaced", rule), "落后且换了文件是过期");
        }
    }

    #[test]
    fn library_file_identity_is_the_frozen_anchor_not_mtime() {
        let source = include_str!("freshness.rs");
        let current = source
            .split_once("pub(crate) fn target_current_under(")
            .expect("target_current_under exists")
            .1
            .split_once("\n#[cfg(test)]")
            .expect("target_current_under end").0;
        assert_eq!(
            current.matches("model_file_identity_digest(").count(),
            1,
            "只有 attlib 那一处: {current}"
        );
        assert!(
            current.contains("model_file_identity_digest(&attlib, 0)"),
            "{current}"
        );
        assert!(
            current.contains("frozen_source::model_file_identity("),
            "{current}"
        );
        let predicate = source
            .split_once("fn target_file_current(")
            .expect("target_file_current exists")
            .1
            .split_once("pub(crate) fn target_current(")
            .expect("target_file_current end").0;
        assert!(
            !predicate.contains("latest_sesno == file.session"),
            "{predicate}"
        );
        assert!(
            predicate.contains("SessionRule::NotBehind => file.session <= latest_sesno"),
            "{predicate}"
        );
    }
}

#[cfg(test)]
#[tokio::test]
async fn catalogue_staleness_disallows_design_only_fallback() {
    let library = LibraryCredential {
        model_sesno: 26,
        catalogue: vec![CatalogueStamp {
            dbnum: Some(5052),
            session: Some(11),
        }],
    };
    let libraries = BTreeMap::from([(8000, Some(library.clone()))]);
    let name = "24384/22".to_owned();
    for (allow, durable, latest, expect) in [
        (false, 26, Some(12), false),
        (true, 25, Some(12), false),
        (true, 26, Some(12), false),
        (true, 26, None, true),
    ] {
        let judged = judge_generation_roots_cache_current_with(
            vec![(name.clone(), 8000, 26)],
            &libraries,
            |_, _| latest,
            |_, _| None,
            allow,
            |roots| async move { Ok(roots.into_iter().map(|root| (root, durable)).collect()) },
        )
        .await;

        assert_eq!(judged.contains(&name), expect);
    }
}

#[cfg(test)]
#[tokio::test]
async fn stale_catalogue_overrides_equal_durable_design_session() {
    let db = crate::runtime_exec::table_parity::fresh_mem_db("inc_review", "coldrows")
        .await
        .unwrap();
    db.query(crate::model::inst_relate::INST_RELATE_INDEX_SQL)
        .await
        .unwrap()
        .check()
        .unwrap();
    let name = "24384/22".to_owned();
    let root = crate::model_domain::model_root_ledger::parse_root(&name).unwrap();
    let packed = crate::model::memory_store::packed_refno(
        crate::model_domain::generation_root::refno_to_e3d(root),
    );
    db.query(format!("CREATE dbnum_watermark:8000 SET dbnum=8000, applied_sesno=26, model_sesno=26, model_catalogue_sessions=[{{dbnum:5052,session:11}}]; INSERT INTO inst_relate [{{ id: inst_relate:⟨24384_22⟩, in: {}, anc:[{packed}], model_sesno:26 }}];",root.to_pe_key())).await.unwrap().check().unwrap();
    let library = library_credential_on(&db, 8000).await.unwrap().unwrap();
    assert!(!root_credential_covers(Some(&library), None, 26, |_| Some(
        12
    )));
    let libraries = BTreeMap::from([(8000, Some(library))]);
    let current = judge_generation_roots_cache_current_with(
        vec![(name.clone(), 8000, 26)],
        &libraries,
        |_, _| Some(12),
        |_, _| None,
        true,
        |roots| {
            let db = &db;
            async move { durable_roots_model_sesnos_on(db, &roots).await }
        },
    )
    .await;

    assert!(!current.contains(&name));
}

#[cfg(test)]
#[tokio::test]
async fn same_catalogue_number_in_two_projects_does_not_share_a_version() {
    let lib = LibraryCredential {
        model_sesno: 26,
        catalogue: vec![CatalogueStamp {
            dbnum: Some(7000),
            session: Some(11),
        }],
    };
    let libraries = BTreeMap::from([(8000, Some(lib.clone())), (8001, Some(lib))]);
    let hits = judge_generation_roots_cache_current_with(
        vec![("24384/1".into(), 8000, 26), ("24385/1".into(), 8001, 26)],
        &libraries,
        |design, cata| {
            assert_eq!(cata, 7000);
            Some(if design == 8001 { 12 } else { 11 })
        },
        |_, _| None,
        true,
        |_| async { panic!("目录已过期的根不能走持久回读") },
    )
    .await;
    assert_eq!(hits, HashSet::from(["24384/1".to_owned()]));
}
