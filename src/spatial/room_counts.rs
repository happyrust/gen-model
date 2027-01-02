//! 每间在册房间的「归属构件数」（Spec 038 D1 / D2；`GET /api/v1/spatial/rooms?member_counts=1`）。
//! **口径**：一间房名下各面板在库里记着的成员（归属边，面板 → 构件）去重后的个数；下面四类不计，
//! 各自的合计随响应给出（`member_counts.excluded`），便于核对：
//! ① 管道分支容器——noun 属于 [`TUBE_UNIT_NOUNS`]（在房间树上它是一层分组，不是命中）；
//! ② 负实体——[`is_negative_noun`]；③ 这间房自己的面板；④ 关系还在、成员记录已经读不出 noun 的。
//! 这样数出来的数与 `rooms/{refno}/tree` 上那间房的 `count` 同一口径（样例工程 205 间逐间相等）。
//! 先按面板走图取边，再按去重的构件号批量取类型与删除标记，避免每条边重复解引用。
//! 超时、查询失败或记录号无效时返回 `failed`，仍给出清单，每间房的 `member_count` 是 `null`，
//! 原因写在 `member_counts.reason`——原因是固定的话，不带库的报错原文（里面可能有地址），原文只进日志。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

use futures::{StreamExt, TryStreamExt};

use aios_core::{RefU64, RefnoEnum};

use crate::room::model::RoomPanels;
use crate::spatial::query::is_negative_noun;
use crate::spatial::rooms::{
    count_member_metadata_sql, panel_count_edges_sql, parse_record_id, MemberCounts,
    MemberCountsExcluded, RoomsResponse,
    MEMBER_COUNTS_FAILED, MEMBER_COUNTS_READY, MEMBER_COUNTS_UNKNOWN,
};
use crate::spatial::tree_view::TUBE_UNIT_NOUNS;

/// 大批量会让一条图遍历串行读取绝大部分构件。AMS 的 229 块面板拆成 20 批。
pub(crate) const PANELS_PER_STATEMENT: usize = 12;

/// 按主键分批获取构件属性，避免一次将整个工程的记录号拼入语句。
const MEMBERS_PER_STATEMENT: usize = 4096;

/// 同时在途的语句数。单间房的成员按参考号去重，批次可乱序返回。
const STATEMENTS_IN_FLIGHT: usize = 8;

/// 读取归属关系（含等候同代统计）的时间封顶；超过就答 `failed`，不让读清单的人一直等。欠账评估与取数并行、
/// 自带 2 秒封顶，不在这份预算里。
pub(crate) const COUNT_BUDGET: Duration = Duration::from_secs(15);

const REASON_READ_THROUGH: &str = "读透形态下房间归属不落库，数不出每间房的构件数";
const REASON_QUERY_FAILED: &str = "读归属关系出错，这次没数出构件数（详情见后端日志）";

/// 一条归属边：面板 → 成员，连同成员的 noun（成员记录读不出为 `None`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MemberRow {
    pub panel: RefU64,
    pub member: RefU64,
    pub noun: Option<String>,
}

/// 逐房数出来的结果；`counts[i]` 对应传入的 `rooms[i]`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RoomMemberCounts {
    pub counts: Vec<u64>,
    pub by_dbnum: Vec<Option<BTreeMap<u32, u64>>>,
    pub excluded: MemberCountsExcluded,
}

fn is_tube_unit_noun(noun: &str) -> bool {
    let noun = noun.trim();
    TUBE_UNIT_NOUNS
        .iter()
        .any(|unit| unit.eq_ignore_ascii_case(noun))
}

/// 计数规则（纯函数）。
/// 看的时候按这个先后归类，落进哪类就不再往下看：这间房自己的面板 → 读不出 noun → 管道分支容器 →
/// 面板不属于任何一间在册房间的行不看（取数时给的面板本来都出自 `rooms`，这是防御）。
pub(crate) fn count_room_members(rooms: &[RoomPanels], rows: &[MemberRow]) -> RoomMemberCounts {
    let mut rooms_of_panel: HashMap<RefnoEnum, Vec<usize>> = HashMap::new();
    for (room_index, room) in rooms.iter().enumerate() {
        for panel in &room.panels {
            let slots = rooms_of_panel.entry(*panel).or_default();
            if !slots.contains(&room_index) {
                slots.push(room_index);
            }
        }
    }
    let mut seen: Vec<HashSet<RefU64>> = vec![HashSet::new(); rooms.len()];
    let mut counted = RoomMemberCounts {
        counts: vec![0; rooms.len()],
        by_dbnum: vec![Some(BTreeMap::new()); rooms.len()],
        excluded: MemberCountsExcluded::default(),
    };
    for row in rows {
        let Some(room_indices) = rooms_of_panel.get(&RefnoEnum::from(row.panel)) else {
            continue;
        };
        for &room_index in room_indices {
            if !seen[room_index].insert(row.member) {
                continue;
            }
            let own_panel = rooms_of_panel
                .get(&RefnoEnum::from(row.member))
                .is_some_and(|owners| owners.contains(&room_index));
            let noun = row
                .noun
                .as_deref()
                .map(str::trim)
                .filter(|noun| !noun.is_empty());
            if own_panel {
                counted.excluded.own_panels += 1;
            } else if let Some(noun) = noun {
                if is_tube_unit_noun(noun) {
                    counted.excluded.tube_units += 1;
                } else if is_negative_noun(noun) {
                    counted.excluded.negative += 1;
                } else {
                    counted.counts[room_index] += 1;
                    // 总数已去重。库号取自成员而非房间，任一成员无法路由就不公布这间房的分库数。
                    let breakdown = &mut counted.by_dbnum[room_index];
                    if let Some(dbnum) = aios_e3d_record::refno_route::refno_dbnum(row.member) {
                        if let Some(by_dbnum) = breakdown {
                            *by_dbnum.entry(dbnum).or_default() += 1;
                        }
                    } else {
                        *breakdown = None;
                    }
                }
            } else {
                counted.excluded.missing += 1;
            }
        }
    }
    counted
}

#[derive(Debug, serde::Deserialize)]
struct MemberMetadata {
    member: String,
    noun: Option<String>,
    deleted: Option<bool>,
}

/// 图遍历只读两端的参考号。
#[derive(Debug, serde::Deserialize)]
struct RawMemberRow {
    panel: String,
    member: String,
}

/// 记录号解析不了的行返回 `None`：不能悄悄丢（丢了那间房就少数），由调用方记数并让这次结果作废。
fn member_row(raw: RawMemberRow) -> Option<MemberRow> {
    Some(MemberRow {
        panel: parse_record_id(&raw.panel)?,
        member: parse_record_id(&raw.member)?,
        noun: None,
    })
}

/// 读回来的全部边，和记录号解析不了的行数。
struct FetchedRows {
    rows: Vec<MemberRow>,
    unreadable: usize,
}

async fn fetch_member_rows(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    rooms: &[RoomPanels],
) -> anyhow::Result<FetchedRows> {
    let mut keys = rooms
        .iter()
        .flat_map(|room| room.panels.iter())
        .map(|panel| panel.to_pe_key())
        .collect::<Vec<_>>();
    keys.sort();
    keys.dedup();
    let mut fetched = FetchedRows {
        rows: Vec::new(),
        unreadable: 0,
    };
    // 每块持有自己的面板副本：借用 keys 的 future 会让 axum handler 撞上 rustc #100013（高阶生命周期）。
    let chunks: Vec<Vec<_>> = keys.chunks(PANELS_PER_STATEMENT).map(<[_]>::to_vec).collect();
    let client = db.clone();
    let mut batches = futures::stream::iter(chunks.into_iter().map(move |owned| {
        let db = client.clone();
        async move {
            let chunk = owned.as_slice();
            let sql = panel_count_edges_sql(chunk);
            let mut response = db.query(sql).await?.check()?;
            let raw: Vec<RawMemberRow> = response.take(0)?;
            anyhow::Ok(raw)
        }
    }))
    .buffer_unordered(STATEMENTS_IN_FLIGHT);
    while let Some(raw) = batches.try_next().await? {
        for row in raw {
            match member_row(row) {
                Some(row) => fetched.rows.push(row),
                None => fetched.unreadable += 1,
            }
        }
    }
    if fetched.unreadable > 0 || fetched.rows.is_empty() {
        return Ok(fetched);
    }
    let mut members = fetched.rows.iter().map(|row| row.member).collect::<Vec<_>>();
    members.sort_unstable();
    members.dedup();
    let mut metadata = HashMap::with_capacity(members.len());
    let chunks = members
        .chunks(MEMBERS_PER_STATEMENT)
        .map(<[_]>::to_vec)
        .collect::<Vec<_>>();
    let client = db.clone();
    let mut batches = futures::stream::iter(chunks.into_iter().map(move |ids| {
        let db = client.clone();
        async move {
            let sql = count_member_metadata_sql(&ids);
            let mut response = db.query(sql).await?.check()?;
            let batch: Vec<MemberMetadata> = response.take(0)?;
            anyhow::Ok(batch)
        }
    }))
    .buffer_unordered(STATEMENTS_IN_FLIGHT);
    while let Some(batch) = batches.try_next().await? {
        for item in batch {
            let Some(id) = parse_record_id(&item.member) else {
                fetched.unreadable += 1;
                continue;
            };
            metadata.insert(id, item);
        }
    }
    // 仅显式删除的行排除。找不到记录时保留归属边，按 missing 统计。
    fetched.rows.retain_mut(|row| {
        if let Some(item) = metadata.get(&row.member) {
            if item.deleted == Some(true) {
                return false;
            }
            row.noun.clone_from(&item.noun);
        }
        true
    });
    Ok(fetched)
}

/// 这一次数构件数的结局。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CountOutcome {
    Ready(RoomMemberCounts),
    /// 这种形态下数不出（不是出错）。
    Unknown(String),
    /// 这次没数成。
    Failed(String),
}

/// 把结局写进清单：数成了逐房填数；没数成每间都是 `null`（要了但没有，不是 0）。
/// `rooms` 与数的时候传给 [`count_room_members`] 的是同一份；清单按房间号排过序，所以按房间编号对回去。
pub(crate) fn apply_member_counts(
    response: &mut RoomsResponse,
    rooms: &[RoomPanels],
    outcome: CountOutcome,
    owed_dbnums: Option<Vec<u32>>,
    elapsed_ms: u64,
) {
    let (status, reason, mut counted) = match outcome {
        CountOutcome::Ready(counted) => (MEMBER_COUNTS_READY, None, Some(counted)),
        CountOutcome::Unknown(reason) => (MEMBER_COUNTS_UNKNOWN, Some(reason), None),
        CountOutcome::Failed(reason) => (MEMBER_COUNTS_FAILED, Some(reason), None),
    };
    let indexes: HashMap<_, _> = rooms
        .iter()
        .enumerate()
        .map(|(index, room)| (room.room.refno().to_string(), index))
        .collect();
    for item in &mut response.rooms {
        let index = indexes.get(&item.refno).copied();
        item.member_count = Some(index.and_then(|i| counted.as_ref()?.counts.get(i).copied()));
        item.member_counts_by_dbnum = index.and_then(|i| counted.as_mut()?.by_dbnum.get_mut(i)?.take());
    }
    response.member_counts = Some(MemberCounts {
        status,
        reason,
        elapsed_ms,
        excluded: counted.map(|counted| counted.excluded),
        owed_dbnums,
    });
}

/// `member_counts=1`：数一遍，把结果写进 `response`。`rooms` 是这份清单所依据的那一代模型的在册房间
/// （`spatial::rooms::list_rooms_with_model` 一并给的）。
/// 同一代房间模型、同一个房间归属版本号下数过一次就记住（单槽，只记 `Ready`）；欠账的库每次现场评估。
pub async fn attach_member_counts(response: &mut RoomsResponse, rooms: &[RoomPanels]) {
    let started = Instant::now();
    let definition_version = response.definition_version.clone();
    // 欠账的库与房间状态里「欠账 N 个库」是同一批；评估不出来是 `None`，不当成没有欠账。
    // 欠账评估与读归属关系互不依赖，并行跑；欠账那一读自带 2 秒封顶，不占 `COUNT_BUDGET`。
    let owed = crate::room::recompute::owed_dbnums_in_scope();
    let visibility = crate::room::pending::global_visibility();
    let pending = || CountOutcome::Unknown("房间归属待核对".to_owned());
    let count = async {
        if !visibility.current() {
            return pending();
        }
        if crate::options::data_face().is_read_through() {
            return CountOutcome::Unknown(REASON_READ_THROUGH.to_string());
        }
        // 房间树与浏览器可能同时打开。排队者重新核对版本并复用成功结果，
        // 一次冷读最多占用 STATEMENTS_IN_FLIGHT 个数据库请求。
        static COUNT_PERMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let _permit = COUNT_PERMIT.acquire().await.expect("计数信号量常驻");
        // 版本号必须在取数之前读：取数期间落库的写入会推进它，记下的键因此只会偏旧、不会把旧数据记在新键下。
        let stamp = match crate::spatial::member_epoch::read_room_member_epoch_stamp().await {
            Ok(stamp) => Some(stamp),
            Err(error) => {
                log::warn!("数房间构件数：读房间归属版本号失败，这次不用缓存: {error:#}");
                None
            }
        };
        let key = counts_cache_key(definition_version.as_deref(), stamp);
        if let Some(hit) = cached_counts(&counts_slot(), key.as_ref()) {
            return CountOutcome::Ready(hit);
        }
        let outcome = count_outcome(fetch_member_rows(&aios_core::SUL_DB, rooms).await, rooms);
        if let Some(entry) = cache_entry(key, &outcome) {
            *counts_slot() = Some(entry);
        }
        outcome
    };
    let (owed, outcome) = tokio::join!(owed, tokio::time::timeout(COUNT_BUDGET, count));
    let outcome = outcome.unwrap_or_else(|_| {
        log::warn!("数房间构件数：读归属关系超过 {} 秒", COUNT_BUDGET.as_secs());
        CountOutcome::Failed(format!(
            "读归属关系超过 {} 秒，这次没数出构件数",
            COUNT_BUDGET.as_secs()
        ))
    });
    let outcome = if visibility.current() { outcome } else { pending() };
    let owed_dbnums = owed
        .map(|mut dbnums| {
            dbnums.sort_unstable();
            dbnums.dedup();
            dbnums
        });
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    apply_member_counts(response, rooms, outcome, owed_dbnums, elapsed_ms);
}

/// 缓存键：清单所依据的常驻房间模型那一代，加房间归属版本号的 `(value, updated_at)`。
/// `updated_at` 一并入键：版本号记录被整表清掉后从 0 重新计数，单看值会撞上旧键。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CountsCacheKey {
    input_version: String,
    epoch: u64,
    updated_at: String,
}

type CountsSlot = Option<(CountsCacheKey, RoomMemberCounts)>;

static COUNTS_CACHE: std::sync::Mutex<CountsSlot> = std::sync::Mutex::new(None);

fn counts_slot() -> std::sync::MutexGuard<'static, CountsSlot> {
    COUNTS_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 模型那一代或版本号缺一样就没有键：这次不读也不写缓存。
pub(crate) fn counts_cache_key(
    input_version: Option<&str>,
    stamp: Option<(u64, String)>,
) -> Option<CountsCacheKey> {
    let (epoch, updated_at) = stamp?;
    Some(CountsCacheKey {
        input_version: input_version?.to_string(),
        epoch,
        updated_at,
    })
}

pub(crate) fn cached_counts(slot: &CountsSlot, key: Option<&CountsCacheKey>) -> Option<RoomMemberCounts> {
    let key = key?;
    slot.as_ref()
        .filter(|(cached, _)| cached == key)
        .map(|(_, counts)| counts.clone())
}

/// 只记 `Ready`：没数成的结局下次要重数，不能被记住。
pub(crate) fn cache_entry(
    key: Option<CountsCacheKey>,
    outcome: &CountOutcome,
) -> Option<(CountsCacheKey, RoomMemberCounts)> {
    match outcome {
        CountOutcome::Ready(counts) => Some((key?, counts.clone())),
        CountOutcome::Unknown(_) | CountOutcome::Failed(_) => None,
    }
}

fn count_outcome(fetched: anyhow::Result<FetchedRows>, rooms: &[RoomPanels]) -> CountOutcome {
    match fetched {
        Ok(fetched) if fetched.unreadable == 0 => {
            CountOutcome::Ready(count_room_members(rooms, &fetched.rows))
        }
        Ok(fetched) => {
            log::warn!(
                "数房间构件数：归属关系里有 {} 条记录号解析不了（共读回 {} 条），这次不给构件数",
                fetched.unreadable,
                fetched.rows.len() + fetched.unreadable
            );
            CountOutcome::Failed(format!(
                "归属关系里有 {} 条记录号解析不了，这次不给构件数",
                fetched.unreadable
            ))
        }
        Err(error) => {
            log::warn!("数房间构件数：读归属关系失败，这次不给构件数: {error:#}");
            CountOutcome::Failed(REASON_QUERY_FAILED.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spatial::query::ElementAttributes;
    use crate::spatial::rooms::{room_list_items, STATUS_READY};

    fn refno(seq: u32) -> RefU64 {
        RefU64::from_two_nums(4_000_000_013, seq)
    }

    fn room(seq: u32, room_num: &str, panels: &[u32]) -> RoomPanels {
        RoomPanels {
            room: RefnoEnum::from(refno(seq)),
            room_num: room_num.into(),
            panels: panels
                .iter()
                .map(|panel| RefnoEnum::from(refno(*panel)))
                .collect(),
        }
    }

    fn row(panel: u32, member: u32, noun: Option<&str>) -> MemberRow {
        MemberRow {
            panel: refno(panel),
            member: refno(member),
            noun: noun.map(str::to_string),
        }
    }

    fn rooms() -> Vec<RoomPanels> {
        vec![room(1, "B202", &[10, 11]), room(2, "A101", &[20]), room(3, "C303", &[]),]
    }

    fn nothing_excluded() -> MemberCountsExcluded {
        MemberCountsExcluded::default()
    }

    #[test]
    fn a_member_on_two_panels_of_one_room_counts_once() {
        let counted = count_room_members(
            &rooms(),
            &[
                row(10, 100, Some("PIPE")),
                row(11, 100, Some("PIPE")),
                row(11, 101, Some("EQUI")),
            ],
        );
        assert_eq!(counted.counts, vec![2, 0, 0]);
        assert_eq!(counted.excluded, nothing_excluded());
    }

    #[test]
    fn breakdown_routes_unique_members_and_never_publishes_a_partial_map() {
        let member = |panel, word, noun| MemberRow {
            member: RefU64::from_two_nums(word, 1),
            ..row(panel, 1, Some(noun))
        };
        let counted = count_room_members(&rooms(), &[
            member(10, 16_191, "VALV"),
            member(11, 16_191, "VALV"),
            member(11, 24_383, "ELBO"),
            member(11, 24_572, "EQUI"),
            member(11, 32_575, TUBE_UNIT_NOUNS[0]),
            member(20, 16_191, "VALV"),
            member(20, 0, "EQUI"),
        ]);
        assert_eq!(counted.counts, vec![3, 2, 0]);
        assert_eq!(counted.by_dbnum, vec![
            Some(BTreeMap::from([(7999, 2), (8188, 1)])),
            None,
            Some(BTreeMap::new()),
        ]);
        let mut response = listed(&rooms());
        apply_member_counts(&mut response, &rooms(), CountOutcome::Ready(counted), None, 0);
        let json = serde_json::to_value(&response).unwrap();
        let rows = &json["rooms"];
        assert!(rows[0].get("member_counts_by_dbnum").is_none());
        assert_eq!(rows[1]["member_counts_by_dbnum"], serde_json::json!({"7999": 2, "8188": 1}));
        assert_eq!(rows[2]["member_counts_by_dbnum"], serde_json::json!({}));
    }

    #[test]
    fn a_member_of_two_rooms_counts_in_each() {
        let counted = count_room_members(
            &rooms(),
            &[row(10, 100, Some("VALV")), row(20, 100, Some("VALV"))],
        );
        assert_eq!(counted.counts, vec![1, 1, 0]);
        assert_eq!(counted.excluded, nothing_excluded());
    }

    #[test]
    fn tube_unit_containers_are_not_counted_whatever_the_case_or_padding() {
        let unit = TUBE_UNIT_NOUNS[0];
        let padded_lowercase = format!(" {} ", unit.to_lowercase());
        let counted = count_room_members(
            &rooms(),
            &[
                row(10, 100, Some(unit)),
                row(11, 100, Some(unit)),
                row(20, 100, Some(padded_lowercase.as_str())),
                row(10, 101, Some("ELBO")),
            ],
        );
        assert_eq!(counted.counts, vec![1, 0, 0], "分支容器不计，分支下的管件照计");
        assert_eq!(
            counted.excluded,
            MemberCountsExcluded { tube_units: 2,..nothing_excluded() },
            "同一间房两块面板记一次，另一间房再记一次"
        );
        for unit in TUBE_UNIT_NOUNS {
            assert!(is_tube_unit_noun(unit), "{unit}");
        }
        assert!(!is_tube_unit_noun("PIPE"));
    }

    #[test]
    fn negative_entities_are_not_counted() {
        let negative = aios_core::pdms_types::TOTAL_NEG_NOUN_NAMES[0];
        assert!(is_negative_noun(negative), "夹具前提：{negative} 是负实体");
        let lowercase = negative.to_lowercase();
        let counted = count_room_members(
            &rooms(),
            &[
                row(10, 100, Some(negative)),
                row(10, 101, Some(lowercase.as_str())),
                row(10, 102, Some("BOX")),
            ],
        );
        assert!(
            !is_negative_noun("BOX"),
            "夹具前提：BOX 不是负实体"
        );
        assert_eq!(counted.counts, vec![1, 0, 0]);
        assert_eq!(
            counted.excluded,
            MemberCountsExcluded { negative: 2,..nothing_excluded() }
        );
    }

    #[test]
    fn a_rooms_own_panel_is_not_its_member() {
        let counted = count_room_members(
            &rooms(),
            &[
                row(10, 11, None),
                row(11, 11, Some("PANE")),
                row(20, 11, Some("PANE")),
            ],
        );
        assert_eq!(counted.counts, vec![0, 1, 0], "只排除这间房自己的面板；别的房间的面板挂进来按普通成员算");
        assert_eq!(
            counted.excluded,
            MemberCountsExcluded { own_panels: 1,..nothing_excluded() },
            "自己的面板先于「读不出 noun」归类，且一间房里只记一次"
        );
    }

    #[test]
    fn members_whose_record_cannot_be_read_are_not_counted_but_are_reported() {
        let counted = count_room_members(
            &rooms(),
            &[
                row(10, 100, None),
                row(10, 101, Some("  ")),
                row(10, 102, Some("PIPE")),
            ],
        );
        assert_eq!(counted.counts, vec![1, 0, 0]);
        assert_eq!(
            counted.excluded,
            MemberCountsExcluded {
                missing: 2,
                ..nothing_excluded()
            }
        );
    }

    #[test]
    fn a_room_without_panels_has_exactly_zero_members() {
        let counted = count_room_members(&rooms(), &[row(10, 100, Some("PIPE"))]);
        assert_eq!(counted.counts[2], 0);
        let nothing = count_room_members(&rooms(), &[]);
        assert_eq!(nothing.counts, vec![0, 0, 0]);
        assert_eq!(nothing.excluded, nothing_excluded());
        let no_rooms = count_room_members(&[], &[row(10, 100, Some("PIPE"))]);
        assert!(no_rooms.counts.is_empty());
    }

    #[test]
    fn rows_whose_panel_belongs_to_no_room_are_ignored() {
        let counted = count_room_members(
            &rooms(),
            &[row(99, 100, Some("PIPE")), row(99, 101, None)],
        );
        assert_eq!(counted.counts, vec![0, 0, 0]);
        assert_eq!(counted.excluded, nothing_excluded());
    }

    #[test]
    fn a_panel_shared_by_two_rooms_gives_its_members_to_both() {
        let shared = vec![room(1, "A101", &[10]), room(2, "A102", &[10, 20])];
        let counted = count_room_members(
            &shared,
            &[row(10, 100, Some("PIPE")), row(20, 100, Some("PIPE"))],
        );
        assert_eq!(counted.counts, vec![1, 1]);
    }

    #[test]
    fn every_room_member_pair_lands_in_exactly_one_bucket() {
        let negative = aios_core::pdms_types::TOTAL_NEG_NOUN_NAMES[0];
        let rows = [
            row(10, 100, Some("PIPE")),
            row(11, 100, Some("PIPE")),
            row(10, 101, Some(TUBE_UNIT_NOUNS[0])),
            row(11, 102, Some(negative)),
            row(10, 11, Some("PANE")),
            row(11, 103, None),
            row(20, 100, Some("PIPE")),
            row(20, 101, Some(TUBE_UNIT_NOUNS[0])),
            row(99, 104, Some("PIPE")),
        ];
        let counted = count_room_members(&rooms(), &rows);
        assert_eq!(counted.counts, vec![1, 1, 0]);
        assert_eq!(
            counted.excluded,
            MemberCountsExcluded {
                tube_units: 2,
                negative: 1,
                own_panels: 1,
                missing: 1,
            }
        );
        let distinct_pairs = 5 + 2;
        let excluded = counted.excluded;
        assert_eq!(
            counted.counts.iter().sum::<u64>()
                + excluded.tube_units
                + excluded.negative
                + excluded.own_panels
                + excluded.missing,
            distinct_pairs
        );
    }

    #[tokio::test]
    async fn batches_cover_the_tail_deduplicate_and_skip_soft_deletes() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("room_count_batches").await.unwrap();
        let pe = |n| RefnoEnum::from(refno(n)).to_pe_key();
        let panels = (100..100 + (PANELS_PER_STATEMENT * STATEMENTS_IN_FLIGHT) as u32 + 1)
            .collect::<Vec<_>>();
        let last = *panels.last().unwrap();
        let rooms = vec![room(1, "A101", &panels), room(2, "B201", &[last])];
        db.query(format!(
            "CREATE {part} SET noun='PIPE'; CREATE {tail} SET noun='EQUI', deleted=false;
             CREATE {deleted} SET noun='PIPE', deleted=true; CREATE {bran} SET noun='BRAN';
             RELATE {first}->room_relate->{part}; RELATE {end}->room_relate->{part};
             RELATE {end}->room_relate->{tail}; RELATE {end}->room_relate->{deleted};
             RELATE {first}->room_relate->{bran};",
            part = pe(10), tail = pe(11), deleted = pe(12), bran = pe(13),
            first = pe(panels[0]), end = pe(last)
        )).await.unwrap().check().unwrap();
        let fetched = fetch_member_rows(&db, &rooms).await.unwrap();
        assert_eq!(fetched.unreadable, 0);
        assert_eq!(fetched.rows.len(), 4);
        let counted = count_room_members(&rooms, &fetched.rows);
        assert_eq!(counted.counts, [2, 2]);
        assert_eq!(counted.excluded.tube_units, 1);
    }

    #[test]
    fn failures_never_publish_partial_counts() {
        let partial = FetchedRows { rows: vec![row(10, 101, Some("PIPE"))], unreadable: 1 };
        for result in [Ok(partial), Err(anyhow::anyhow!("fixture"))] {
            let outcome = count_outcome(result, &rooms());
            assert!(matches!(outcome, CountOutcome::Failed(_)));
            assert!(cache_entry(key("sample", 1), &outcome).is_none());
        }
    }

    #[test]
    fn raw_rows_parse_record_ids_and_refuse_what_they_cannot_read() {
        let edge = |a: &str, b: &str| member_row(RawMemberRow {
            panel: a.into(),
            member: b.into(),
        });
        assert_eq!(edge("⟨4000000013_10⟩", "4000000013_100"), Some(row(10, 100, None)));
        assert!(edge("4000000013_10", "not-a-refno").is_none());
        assert!(edge("", "4000000013_100").is_none());
    }

    struct NoAttrs;

    impl ElementAttributes for NoAttrs {
        fn dbnum_of(&self, _refno: RefU64) -> Option<u32> {
            None
        }
        fn name_of(&self, _refno: RefU64) -> Option<String> {
            None
        }
    }

    fn listed(rooms: &[RoomPanels]) -> RoomsResponse {
        RoomsResponse {
            status: STATUS_READY,
            reason: None,
            definition_version: Some("gen-1".into()),
            member_counts: None,
            rooms: room_list_items(rooms, &NoAttrs),
        }
    }

    #[test]
    fn counts_go_to_the_right_room_although_the_list_is_sorted_differently() {
        let rooms = rooms();
        let mut response = listed(&rooms);
        assert_eq!(
            response
                .rooms
                .iter()
                .map(|item| item.room_num.as_str())
                .collect::<Vec<_>>(),
            ["A101", "B202", "C303"],
            "夹具前提：清单的次序与 rooms 不同"
        );
        let counted = RoomMemberCounts {
            counts: vec![7, 3, 0],
            by_dbnum: vec![Some(BTreeMap::from([(7997, 7)])), Some(BTreeMap::from([(8000, 3)])), Some(BTreeMap::new())],
            excluded: MemberCountsExcluded { tube_units: 4,..nothing_excluded() },
        };
        apply_member_counts(
            &mut response,
            &rooms,
            CountOutcome::Ready(counted),
            Some(vec![7997, 8000]),
            42,
        );
        assert_eq!(
            response
                .rooms
                .iter()
                .map(|item| (item.room_num.as_str(), item.member_count))
                .collect::<Vec<_>>(),
            [("A101", Some(Some(3))), ("B202", Some(Some(7))), ("C303", Some(Some(0))),],
            "没有面板的房间是确定的 0"
        );
        assert_eq!(
            response.rooms[0].member_counts_by_dbnum,
            Some(BTreeMap::from([(8000, 3)]))
        );
        assert_eq!(
            response.member_counts,
            Some(MemberCounts {
                status: MEMBER_COUNTS_READY,
                reason: None,
                elapsed_ms: 42,
                excluded: Some(MemberCountsExcluded { tube_units: 4,..nothing_excluded() }),
                owed_dbnums: Some(vec![7997, 8000]),
            })
        );
    }

    #[test]
    fn when_counting_did_not_happen_every_room_is_null_and_the_reason_is_given() {
        let rooms = rooms();
        for (outcome, status) in [
            (CountOutcome::Unknown(REASON_READ_THROUGH.to_string()), MEMBER_COUNTS_UNKNOWN),
            (CountOutcome::Failed(REASON_QUERY_FAILED.to_string()), MEMBER_COUNTS_FAILED),
        ] {
            let mut response = listed(&rooms);
            apply_member_counts(&mut response, &rooms, outcome, None, 5);
            assert!(
                response
                    .rooms
                    .iter()
                    .all(|item| item.member_count == Some(None)),
                "{status}：每间房都是 null，不是 0、也不是缺键"
            );
            let block = response.member_counts.expect("member_counts 要在");
            assert_eq!(block.status, status);
            assert!(block.reason.is_some_and(|reason| !reason.is_empty()));
            assert_eq!(block.excluded, None, "没数成就没有排除项的合计（不拿 0 充数）");
            assert_eq!(block.owed_dbnums, None, "评估不出来是 null，不是 []");
        }
    }

    #[test]
    fn a_listed_room_the_count_does_not_cover_is_null_not_zero() {
        let all = rooms();
        let mut response = listed(&all);
        let counted_rooms = &all[..1];
        apply_member_counts(
            &mut response,
            counted_rooms,
            CountOutcome::Ready(RoomMemberCounts { counts: vec![9], ..Default::default() }),
            Some(Vec::new()),
            1,
        );
        assert_eq!(
            response
                .rooms
                .iter()
                .map(|item| (item.room_num.as_str(), item.member_count))
                .collect::<Vec<_>>(),
            [
                ("A101", Some(None)),
                ("B202", Some(Some(9))),
                ("C303", Some(None)),
            ]
        );
    }

    #[test]
    fn production_code_reuses_the_shared_rules_instead_of_restating_them() {
        let source = include_str!("room_counts.rs");
        let production = source
            .split_once("#[cfg(test)]")
            .expect("测试段必须存在").0;
        let code = production
            .lines()
            .map(str::trim_start)
            .filter(|line| !line.starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for (needed, why) in [
            ("TUBE_UNIT_NOUNS", "管道分支容器按房间树的那份名单判"),
            ("is_negative_noun(", "负实体按空间查询的那份判据判"),
            (
                "panel_count_edges_sql(chunk)",
                "面板图遍历在 rooms 中统一构造",
            ),
            (
                "count_member_metadata_sql(&ids)",
                "按不同构件的主键取类型和软删除状态",
            ),
            (
                "keys.chunks(PANELS_PER_STATEMENT)",
                "一条语句带的面板数有上限",
            ),
            (".check()", "语句级的错误不许被吞掉"),
            ("tokio::time::timeout(", "读库有时间封顶"),
            ("is_read_through()", "读透形态下说数不出，而不是去读一张空表"),
            ("owed_dbnums_in_scope()", "欠账的库与房间状态用同一份评估"),
        ] {
            assert!(code.contains(needed), "生产段必须有 `{needed}`：{why}");
        }
        for (banned, why) in [
            ("\"BRAN\"", "管道分支的类别名不许在这里再写一遍"),
            ("room_relate", "不许在这里另拼一份取数语句"),
            ("SELECT ", "不许在这里另拼一份取数语句"),
            ("FROM ", "不许在这里另拼一份取数语句"),
        ] {
            assert!(!code.contains(banned), "生产段不许有 `{banned}`：{why}");
        }
        // 进程内缓存槽自带一把短锁；这里钉住的是不拿数据库 / 房间体制 / 空间树的锁。
        for banned in [
            "lock_spatial_serial",
            "GLOBAL_AABB_TREE",
            "DATA_COMMIT_SERIAL",
            "DBNUM_STATE_WRITE_GATE",
            "lock_db_generation",
            "try_lock_dbnum_task",
            "commit_locks",
            ".write().await",
        ] {
            assert!(!code.contains(banned), "只读：数构件数不拿 `{banned}`");
        }
        assert_eq!(code.matches(".lock()").count(), 1, "只有缓存槽那一把");
        assert!(229_usize.div_ceil(PANELS_PER_STATEMENT) >= STATEMENTS_IN_FLIGHT);
        assert!(code.contains(".buffer_unordered(STATEMENTS_IN_FLIGHT)"));
        assert_eq!(COUNT_BUDGET, Duration::from_secs(15));
    }

    fn ready(n: u64) -> CountOutcome {
        CountOutcome::Ready(RoomMemberCounts { counts: vec![n], ..Default::default() })
    }

    fn key(version: &str, epoch: u64) -> Option<CountsCacheKey> {
        counts_cache_key(Some(version), Some((epoch, "t1".into())))
    }

    #[test]
    fn same_model_and_epoch_hits_the_cache() {
        let slot = cache_entry(key("v1", 3), &ready(7));
        let hit = cached_counts(&slot, key("v1", 3).as_ref()).expect("命中");
        assert_eq!(hit.counts, vec![7]);
    }

    #[test]
    fn a_new_model_generation_recounts() {
        let slot = cache_entry(key("v1", 3), &ready(7));
        assert_eq!(cached_counts(&slot, key("v2", 3).as_ref()), None);
    }

    #[test]
    fn a_new_member_epoch_recounts() {
        let slot = cache_entry(key("v1", 3), &ready(7));
        assert_eq!(cached_counts(&slot, key("v1", 4).as_ref()), None);
        let reset = counts_cache_key(Some("v1"), Some((3, "t2".into())));
        assert_eq!(cached_counts(&slot, reset.as_ref()), None, "版本号记录重建后同值不同时刻");
    }

    #[test]
    fn failed_and_unknown_outcomes_are_not_cached() {
        assert_eq!(cache_entry(key("v1", 3), &CountOutcome::Failed("x".into())), None);
        assert_eq!(cache_entry(key("v1", 3), &CountOutcome::Unknown("x".into())), None);
    }

    #[test]
    fn without_an_epoch_stamp_the_cache_is_neither_read_nor_written() {
        let slot = cache_entry(key("v1", 3), &ready(7));
        let no_key = counts_cache_key(Some("v1"), None);
        assert_eq!(no_key, None);
        assert_eq!(cached_counts(&slot, no_key.as_ref()), None);
        assert_eq!(cache_entry(no_key, &ready(7)), None);
        assert_eq!(counts_cache_key(None, Some((3, "t1".into()))), None);
    }
}
