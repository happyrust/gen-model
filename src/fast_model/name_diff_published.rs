//! 名称口径的缺省入口（ADR-098，#137）：不给会话号时，以上一次提资为基准。
//!
//! - 目标一侧取这个库的应用水位（调用方读好传进来，D22）；
//! - 逐个单元找基准（D16、P7）：版本记录上的「提资时的会话号」→ 指纹里的会话号 → 都没有按修改处理；
//!   没有自己的版本记录、但同库的交付删除记录里有同名同类型、旧参考号有版本记录的，是**接替**，用旧记录的基准
//!   （多条时取最近一次提资的那条）；
//!   都没有是从未提资。基准不在会话链上按修改处理（D27）；
//! - 已提资、还在待删除列表（交付删除记录）里、现在已经不叫原来那个名称、也没有被接替的单元，旧名称出一行删除（P3）；
//!   删除已经推过、交付删除记录清掉了的旧单元不再出行；
//! - 按基准会话分组，每组做一次两会话对比（[`compare_sessions`]），再跨组对账：同一个名称只留一行、
//!   同一个单元只留一条汇总；
//! - 不出容器行、不出所在单元没有真实名字的行（D27、P1）。
//!
//! 只读：版本记录、交付删除记录由调用方读好传进来，本模块一条语句都不发。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Instant;

use e3d_io::refno::RefNo;

use crate::data_interface::db_file_header::session_chain;
use crate::data_interface::generation_root::{configured_delivery_unit_types, is_delivery_unit_noun};
use crate::fast_model::element_versions::SessionSets;
use crate::fast_model::historical_model::source_service;
use crate::fast_model::name_diff::{
    AttrValue, Category, ContentSource, DiffInput, DiffOutcome, Duplicate, Key, NameRow,
    NameRules, NoForeignNames, PureMetadata, Side, SideIndex, UnitSummary, diff_by_name,
    key_text, skipped_in_scope,
};
use crate::fast_model::name_diff_source::{
    CurrentNames, NameDiffQuery, NameDiffReport, NameDiffStats, SetContent, cap_warnings,
    compare_sessions, configured_name_rules, configured_pure_metadata, rules_echo, shape_report,
    side_index,
};
use crate::fast_model::unit_versions::{COMPUTE_BUDGET, UnitVersionsError};

/// 一条提资版本记录（`datacenter_version`，rs-server 写）里名称口径要的几样。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VersionRecord {
    pub refno: Key,
    pub status: Option<String>,
    /// 「提资时的会话号」（rs-server #99 写入，草案名 `published_sesno`）。
    pub published_sesno: Option<u32>,
    /// 指纹里的会话号（`published_fingerprint.max_sesno`）。
    pub fingerprint_sesno: Option<u32>,
}

/// 一条交付删除记录（`datacenter_delete`）里判接替要的几样。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteRef {
    pub refno: Key,
    pub name: String,
    pub noun: String,
    pub reason: String,
}

/// 缺省入口读进来的两张台账。
#[derive(Debug, Clone, Default)]
pub struct PublishedLedger {
    /// 这个库的版本记录，按参考号。
    pub versions: HashMap<Key, VersionRecord>,
    /// 这个库的交付删除记录。
    pub deletes: Vec<DeleteRef>,
}

pub const SOURCE_PUBLISHED_SESNO: &str = "published_sesno";
pub const SOURCE_FINGERPRINT_SESNO: &str = "fingerprint_sesno";
pub const SOURCE_SUPERSEDED_RECORD: &str = "superseded_record";
pub const PROBLEM_NO_BASELINE: &str = "no_baseline";
pub const PROBLEM_NOT_ON_CHAIN: &str = "baseline_not_on_chain";

/// 一条版本记录给出的基准：先用「提资时的会话号」，没有就用指纹里的（D16）。
pub fn record_baseline(record: &VersionRecord) -> Option<(u32, &'static str)> {
    record
        .published_sesno
        .map(|sesno| (sesno, SOURCE_PUBLISHED_SESNO))
        .or_else(|| {
            record
                .fingerprint_sesno
                .map(|sesno| (sesno, SOURCE_FINGERPRINT_SESNO))
        })
}

/// 目标一侧一个有真实名字的单元。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentUnit {
    pub key: Key,
    pub noun: String,
    pub name: String,
}

/// 一个单元怎么比。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// 和基准会话 `sesno` 按名称对比；`superseded` 是被它接替的旧参考号。
    Compare {
        sesno: u32,
        source: &'static str,
        superseded: Option<Key>,
    },
    /// 找不到可用的基准：按修改处理，标原因。
    Problem {
        problem: &'static str,
        sesno: Option<u32>,
        source: Option<&'static str>,
        superseded: Option<Key>,
    },
    /// 从未提资。
    NeverPublished,
}

/// 链上的位置：`chain` 是会话链（旧 → 新）。基准要在链上、而且不晚于目标。
fn usable(chain: &[u32], sesno: u32, target: u32) -> bool {
    let position = |wanted: u32| chain.iter().position(|sesno| *sesno == wanted);
    matches!((position(sesno), position(target)), (Some(base), Some(top)) if base <= top)
}

fn plan_from_record(
    record: &VersionRecord,
    superseded: Option<Key>,
    chain: &[u32],
    target: u32,
) -> Plan {
    match record_baseline(record) {
        None => Plan::Problem {
            problem: PROBLEM_NO_BASELINE,
            sesno: None,
            source: None,
            superseded,
        },
        Some((sesno, source)) => {
            let source = if superseded.is_some() {
                SOURCE_SUPERSEDED_RECORD
            } else {
                source
            };
            if usable(chain, sesno, target) {
                Plan::Compare {
                    sesno,
                    source,
                    superseded,
                }
            } else {
                Plan::Problem {
                    problem: PROBLEM_NOT_ON_CHAIN,
                    sesno: Some(sesno),
                    source: Some(source),
                    superseded,
                }
            }
        }
    }
}

/// 被 `unit` 接替的交付删除记录（P7）：旧位号等于它的名称、类型相同、旧参考号不是它、旧参考号有版本记录。
/// 原因是删除还是改名都算。多条时取最近一次提资的那条（基准是上一次提资，D6）：比各自版本记录的基准会话在
/// 链上的先后，不在链上的排在链上的后面，没有基准的排最后；一样时取参考号大的。
pub fn successor_record<'a>(
    unit: &CurrentUnit,
    ledger: &'a PublishedLedger,
    chain: &[u32],
) -> Option<&'a DeleteRef> {
    ledger
        .deletes
        .iter()
        .filter(|record| {
            record.name == unit.name
                && record.noun == unit.noun
                && record.refno != unit.key
                && ledger.versions.contains_key(&record.refno)
        })
        .max_by_key(|record| {
            let baseline = record_baseline(&ledger.versions[&record.refno]).map(|(sesno, _)| sesno);
            let position = baseline.and_then(|sesno| chain.iter().position(|at| *at == sesno));
            (position.is_some(), position, baseline.is_some(), record.refno)
        })
}

/// 逐个单元找基准（方案 §5.3 第 3 步）。
pub fn plan_units(
    units: &[CurrentUnit],
    ledger: &PublishedLedger,
    chain: &[u32],
    target: u32,
) -> Vec<(CurrentUnit, Plan)> {
    units
        .iter()
        .map(|unit| {
            let plan = if let Some(record) = ledger.versions.get(&unit.key) {
                plan_from_record(record, None, chain, target)
            } else if let Some(old) = successor_record(unit, ledger, chain) {
                plan_from_record(&ledger.versions[&old.refno], Some(old.refno), chain, target)
            } else {
                Plan::NeverPublished
            };
            (unit.clone(), plan)
        })
        .collect()
}

/// 已提资、还在待删除列表（交付删除记录）里、目标一侧不再是「有真实名字的单元」、也没有被谁接替的版本记录
/// （方案 §5.3 第 5 步）。版本记录只写不删：删除推过之后交付删除记录就清掉了，那样的旧单元不再出删除行。
pub fn gone_records<'a>(
    ledger: &'a PublishedLedger,
    current_unit_keys: &BTreeSet<Key>,
    taken_over: &BTreeSet<Key>,
) -> Vec<&'a VersionRecord> {
    let pending: BTreeSet<Key> = ledger.deletes.iter().map(|record| record.refno).collect();
    let mut gone: Vec<&VersionRecord> = ledger
        .versions
        .values()
        .filter(|record| {
            pending.contains(&record.refno)
                && !current_unit_keys.contains(&record.refno)
                && !taken_over.contains(&record.refno)
        })
        .collect();
    gone.sort_by_key(|record| record.refno);
    gone
}

/// 空的一侧：从未提资的单元拿它当基准，所有名称都只在目标一侧。
struct Nothing;

impl ContentSource for Nothing {
    fn members(&self, _key: Key) -> Result<Vec<Key>, String> {
        Ok(Vec::new())
    }

    fn attributes(&self, _key: Key) -> Result<Vec<(String, AttrValue)>, String> {
        Ok(Vec::new())
    }
}

/// 一组：同一个基准会话下要比的单元。
#[derive(Debug, Default)]
struct Group {
    /// 两侧的范围节点（新参考号、被接替的旧参考号、消失单元的旧参考号）。
    scope: BTreeSet<Key>,
}

/// 把一组的对比结果收成本入口要的行与汇总：只留属于这一组单元的（按参考号认），不出容器行与无名单元下的行。
pub fn keep_group(outcome: DiffOutcome, keys: &BTreeSet<Key>) -> (Vec<NameRow>, Vec<UnitSummary>) {
    let units: Vec<UnitSummary> = outcome
        .units
        .into_iter()
        .filter(|unit| {
            [&unit.old_refno, &unit.new_refno]
                .into_iter()
                .flatten()
                .any(|refno| key_of_text(refno).is_some_and(|key| keys.contains(&key)))
        })
        .collect();
    let identities: BTreeSet<(String, String)> = units
        .iter()
        .map(|unit| (unit.name.clone(), unit.noun.clone()))
        .collect();
    let rows = outcome
        .rows
        .into_iter()
        .filter(|row| {
            row.unit_identity
                .as_ref()
                .is_some_and(|identity| identities.contains(identity))
                || row
                    .moved_from_unit
                    .as_ref()
                    .is_some_and(|identity| identities.contains(identity))
        })
        .collect();
    (rows, units)
}

/// 缺省入口。`target` 是这个库的应用水位，`ledger` 是读好的两张台账。同步、重 I/O，调用方负责 `spawn_blocking`。
pub fn name_diff_published(
    dbnum: u32,
    target: u32,
    scope: &[RefNo],
    query: &NameDiffQuery,
    ledger: &PublishedLedger,
) -> Result<NameDiffReport, UnitVersionsError> {
    let started = Instant::now();
    if let Some(foreign) = scope.iter().find(|refno| refno.dbno() != dbnum) {
        return Err(UnitVersionsError::new(
            "INVALID_REFNO",
            format!(
                "refno {}/{} 属于 dbnum {}，不是请求的 dbnum {dbnum}",
                foreign.word0,
                foreign.word1,
                foreign.dbno()
            ),
        ));
    }
    let service = source_service()
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?;
    let file = service
        .source_file(dbnum)
        .map_err(|e| UnitVersionsError::new("SOURCE_NOT_FOUND", format!("{e:#}")))?
        .to_path_buf();
    let chain: Vec<u32> = session_chain(&file)
        .map_err(|e| UnitVersionsError::new("SESSION_TIME_UNAVAILABLE", format!("{e:#}")))?
        .iter()
        .map(|stamp| stamp.sesno)
        .collect();
    if !chain.contains(&target) {
        return Err(UnitVersionsError::new(
            "SESSION_NOT_FOUND",
            format!("应用水位 {target} 不在 dbnum {dbnum} 的会话链上"),
        ));
    }

    let mut warnings = Vec::new();
    let mut stats = NameDiffStats::default();
    let rules = configured_name_rules();
    let metadata = configured_pure_metadata();
    let unit_types = configured_delivery_unit_types();
    let scope: Vec<Key> = scope.iter().map(|refno| (refno.word0, refno.word1)).collect();
    let index_b = side_index(&file, dbnum, target, &mut warnings)?;
    for node in &scope {
        if index_b.header(*node).is_none() {
            return Err(UnitVersionsError::new(
                "REFNO_NOT_FOUND",
                format!("{} 在应用水位 {target} 上不存在", key_text(*node)),
            ));
        }
    }

    let selection = select_units(&index_b, &scope, &rules, &unit_types);
    let plans = plan_units(&selection.in_scope, ledger, &chain, target);
    let taken_over: BTreeSet<Key> = plans
        .iter()
        .filter_map(|(_, plan)| match plan {
            Plan::Compare { superseded, .. } | Plan::Problem { superseded, .. } => *superseded,
            Plan::NeverPublished => None,
        })
        .collect();

    let mut groups: BTreeMap<u32, Group> = BTreeMap::new();
    let mut never = Group::default();
    let mut problem_units: Vec<UnitSummary> = Vec::new();
    let mut baselines: HashMap<Key, Baseline> = HashMap::new();
    for (unit, plan) in &plans {
        match plan {
            Plan::Compare {
                sesno,
                source,
                superseded,
            } => {
                let group = groups.entry(*sesno).or_default();
                group.scope.insert(unit.key);
                group.scope.extend(*superseded);
                baselines.insert(
                    unit.key,
                    Baseline {
                        sesno: *sesno,
                        source: *source,
                        superseded: *superseded,
                    },
                );
            }
            Plan::Problem {
                problem,
                sesno,
                source,
                superseded,
            } => {
                if *problem == PROBLEM_NOT_ON_CHAIN {
                    warnings.push(format!(
                        "{} 的基准会话 {} 读不回来（不在会话链上或晚于应用水位），按修改处理",
                        unit.name,
                        sesno.unwrap_or_default()
                    ));
                }
                problem_units.push(problem_summary(unit, *sesno, *source, *problem, *superseded));
            }
            Plan::NeverPublished => {
                never.scope.insert(unit.key);
            }
        }
    }

    // 已提资、还在待删除列表里、目标一侧不再是有真实名字的单元的：在它基准那一侧确认它当时是范围里的、有真实名字的
    // 单元，归进那一组。每条要到它的基准会话取名称表，所以逐条看时间预算。
    let mut gone_without_baseline = 0usize;
    let mut gone_unchecked = 0usize;
    for record in gone_records(ledger, &selection.all_keys, &taken_over) {
        if started.elapsed() > COMPUTE_BUDGET {
            gone_unchecked += 1;
            continue;
        }
        match record_baseline(record) {
            Some((sesno, source)) if usable(&chain, sesno, target) => {
                let index_a = side_index(&file, dbnum, sesno, &mut warnings)?;
                let Some(header) = index_a.header(record.refno) else {
                    continue;
                };
                if !is_delivery_unit_noun(&header.noun, &unit_types) {
                    continue;
                }
                let in_scope = scope.is_empty()
                    || index_a.chain(record.refno).iter().any(|at| scope.contains(at));
                if rules.real_name(header.name.as_deref()).is_some() && in_scope {
                    groups.entry(sesno).or_default().scope.insert(record.refno);
                    baselines.insert(
                        record.refno,
                        Baseline {
                            sesno,
                            source,
                            superseded: None,
                        },
                    );
                }
            }
            _ => gone_without_baseline += 1,
        }
    }
    if gone_without_baseline > 0 {
        warnings.push(format!(
            "待删除列表里有 {gone_without_baseline} 个已提资的旧单元读不回它提资时的样子（版本记录上没有可用的基准会话）：\
             它们的旧名称没有出删除行，调用方按现有路径处理"
        ));
    }
    if gone_unchecked > 0 {
        warnings.push(format!(
            "核对待删除的旧单元时已超过 {} s：还有 {gone_unchecked} 个没有核对，它们的旧名称没有出删除行",
            COMPUTE_BUDGET.as_secs()
        ));
    }
    stats.non_unit_version_records += ledger
        .versions
        .keys()
        .filter(|key| {
            index_b
                .header(**key)
                .is_some_and(|header| !is_delivery_unit_noun(&header.noun, &unit_types))
        })
        .count();
    stats.baseline_groups = groups.len();

    let mut sets = SessionSets::open(&service, dbnum)?;
    let foreign = CurrentNames::new(&service);
    let mut rows: Vec<NameRow> = Vec::new();
    let mut units: Vec<UnitSummary> = Vec::new();
    let mut duplicates: Vec<Duplicate> = selection.duplicates.clone();
    for (sesno, group) in &groups {
        let scope_keys: Vec<Key> = group.scope.iter().copied().collect();
        let outcome = compare_sessions(
            &file,
            &mut sets,
            dbnum,
            *sesno,
            target,
            &scope_keys,
            &rules,
            &metadata,
            &foreign,
            &mut stats,
            &mut warnings,
            started,
        )?;
        warnings.extend(outcome.warnings.iter().cloned());
        duplicates.extend(outcome.duplicates.iter().cloned());
        let (group_rows, group_units) = keep_group(outcome, &group.scope);
        rows.extend(group_rows);
        units.extend(group_units);
    }
    if !never.scope.is_empty() {
        let empty = SideIndex::default();
        let content_b = SetContent::new(sets.at(target)?);
        let scope_keys: Vec<Key> = never.scope.iter().copied().collect();
        let outcome = diff_by_name(&DiffInput {
            dbnum,
            a: Side {
                index: &empty,
                source: &Nothing,
            },
            b: Side {
                index: &index_b,
                source: &content_b,
            },
            scope: &scope_keys,
            candidates: None,
            unit_types: &unit_types,
            rules: &rules,
            metadata: &metadata,
            foreign: &NoForeignNames,
        });
        duplicates.extend(outcome.duplicates.iter().cloned());
        let (mut never_rows, mut never_units) = keep_group(outcome, &never.scope);
        for row in &mut never_rows {
            row.never_published = true;
        }
        for unit in &mut never_units {
            unit.never_published = true;
        }
        rows.extend(never_rows);
        units.extend(never_units);
    }

    let (rows, mut units) = reconcile(rows, units);
    fill_baselines(&mut units, &baselines);
    units.extend(problem_units);
    units.sort_by(|x, y| (x.name.as_str(), x.noun.as_str()).cmp(&(y.name.as_str(), y.noun.as_str())));

    let skipped = skipped_in_scope(&index_b, &scope, &rules, &unit_types);
    duplicates.sort_by(|x, y| {
        (x.name.as_str(), x.noun.as_str(), x.side, &x.refnos).cmp(&(
            y.name.as_str(),
            y.noun.as_str(),
            y.side,
            &y.refnos,
        ))
    });
    duplicates.dedup();
    let outcome = DiffOutcome {
        rows,
        units,
        ..Default::default()
    };
    let (counts, units, rows, truncated, next_cursor) = shape_report(outcome, query);
    cap_warnings(&mut warnings);
    Ok(NameDiffReport {
        dbnum,
        baseline: "published",
        a: None,
        target_sesno: target,
        rules: rules_echo(&rules, &metadata),
        counts,
        units,
        rows,
        duplicates,
        same_name_elsewhere: Vec::new(),
        skipped,
        truncated,
        next_cursor,
        elapsed_ms: started.elapsed().as_millis(),
        stats,
        warnings,
    })
}

/// 一个单元用的基准：会话号、来源、被它接替的旧参考号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Baseline {
    pub sesno: u32,
    pub source: &'static str,
    pub superseded: Option<Key>,
}

fn key_of_text(text: &str) -> Option<Key> {
    let (word0, word1) = text.split_once('/')?;
    Some((word0.parse().ok()?, word1.parse().ok()?))
}

/// 把每个单元用的基准写到汇总上（按新参考号找，删除的按旧参考号找）；接替的单元带上被接替的旧参考号、标换号。
pub fn fill_baselines(units: &mut [UnitSummary], baselines: &HashMap<Key, Baseline>) {
    for unit in units {
        let found = [&unit.new_refno, &unit.old_refno]
            .into_iter()
            .flatten()
            .find_map(|text| key_of_text(text).and_then(|key| baselines.get(&key)));
        let Some(baseline) = found else {
            continue;
        };
        unit.baseline_sesno = Some(baseline.sesno);
        unit.baseline_source = Some(baseline.source.to_string());
        unit.superseded_refno = baseline.superseded.map(key_text);
        if let Some(old) = baseline.superseded {
            unit.old_refno = Some(key_text(old));
            unit.renumbered = unit.new_refno.as_deref() != Some(key_text(old).as_str());
        }
    }
}

fn problem_summary(
    unit: &CurrentUnit,
    sesno: Option<u32>,
    source: Option<&'static str>,
    problem: &'static str,
    superseded: Option<Key>,
) -> UnitSummary {
    UnitSummary {
        refno: key_text(unit.key),
        noun: unit.noun.clone(),
        name: unit.name.clone(),
        category: Category::Modified,
        old_refno: superseded.map(key_text),
        new_refno: Some(key_text(unit.key)),
        renumbered: superseded.is_some_and(|old| old != unit.key),
        never_published: false,
        renamed_from: None,
        renamed_to: None,
        baseline_sesno: sesno,
        baseline_source: source.map(str::to_string),
        baseline_problem: Some(problem.to_string()),
        superseded_refno: superseded.map(key_text),
        changes: vec![match problem {
            PROBLEM_NO_BASELINE => "版本记录上没有可用的基准会话号，按修改处理".to_string(),
            _ => "基准会话读不回来，按修改处理".to_string(),
        }],
        row_counts: Default::default(),
    }
}

/// 目标一侧：范围里有真实名字的单元、全库有真实名字的单元键（判「消失」用）、没有真实名字的单元数、重名。
pub struct UnitSelection {
    pub in_scope: Vec<CurrentUnit>,
    pub all_keys: BTreeSet<Key>,
    pub unnamed_units: usize,
    pub duplicates: Vec<Duplicate>,
}

pub fn select_units(
    index: &SideIndex,
    scope: &[Key],
    rules: &NameRules,
    unit_types: &[String],
) -> UnitSelection {
    let in_scope = |key: Key| scope.is_empty() || index.chain(key).iter().any(|at| scope.contains(at));
    let mut by_key: BTreeMap<(String, String), Vec<Key>> = BTreeMap::new();
    let mut unnamed_units = 0usize;
    for (key, header) in index.iter() {
        if !is_delivery_unit_noun(&header.noun, unit_types) {
            continue;
        }
        match rules.real_name(header.name.as_deref()) {
            Some(name) => by_key.entry((name, header.noun.clone())).or_default().push(*key),
            None if in_scope(*key) => unnamed_units += 1,
            None => {}
        }
    }
    let mut selection = UnitSelection {
        in_scope: Vec::new(),
        all_keys: BTreeSet::new(),
        unnamed_units,
        duplicates: Vec::new(),
    };
    for ((name, noun), mut keys) in by_key {
        keys.sort();
        selection.all_keys.extend(keys.iter().copied());
        if keys.len() > 1 {
            if keys.iter().any(|key| in_scope(*key)) {
                selection.duplicates.push(Duplicate {
                    name,
                    noun,
                    side: "target",
                    refnos: keys.iter().map(|key| key_text(*key)).collect(),
                });
            }
            continue;
        }
        let key = keys.remove(0);
        if in_scope(key) {
            selection.in_scope.push(CurrentUnit { key, noun, name });
        }
    }
    selection
}

/// 跨组对账（方案 §5.3 第 6 步）：同一个名称、类型只留一行；同一个单元（名称、类型）只留一条汇总。两处都是
/// 新增 / 删除优先于修改、修改优先于未修改，一样重时留先到的。
pub fn reconcile(rows: Vec<NameRow>, units: Vec<UnitSummary>) -> (Vec<NameRow>, Vec<UnitSummary>) {
    let mut by_row: BTreeMap<(String, String), NameRow> = BTreeMap::new();
    for row in rows {
        let key = (row.name.clone(), row.noun.clone());
        match by_row.get(&key) {
            Some(existing) if existing.category <= row.category => {}
            _ => {
                by_row.insert(key, row);
            }
        }
    }
    let mut kept_rows: Vec<NameRow> = by_row.into_values().collect();
    kept_rows.sort_by(|x, y| {
        (
            x.name.as_str(),
            x.category != Category::Deleted,
            x.category,
            x.noun.as_str(),
        )
            .cmp(&(
                y.name.as_str(),
                y.category != Category::Deleted,
                y.category,
                y.noun.as_str(),
            ))
    });
    let mut by_unit: BTreeMap<(String, String), UnitSummary> = BTreeMap::new();
    for unit in units {
        let key = (unit.name.clone(), unit.noun.clone());
        match by_unit.get(&key) {
            Some(existing) if existing.category <= unit.category => {}
            _ => {
                by_unit.insert(key, unit);
            }
        }
    }
    (kept_rows, by_unit.into_values().collect())
}

#[cfg(test)]
#[path = "name_diff_published_tests.rs"]
mod tests;
