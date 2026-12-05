//! 每间在册房间的「归属构件数」（Spec 038 D1 / D2；`GET /api/v1/spatial/rooms?member_counts=1`）。
//!
//! **口径**：一间房名下各面板在库里记着的成员（归属边，面板 → 构件）去重后的个数；下面四类不计，
//! 各自的合计随响应给出（`member_counts.excluded`），便于核对：
//! ① 管道分支容器——noun 属于 [`TUBE_UNIT_NOUNS`]（在房间树上它是一层分组，不是命中）；
//! ② 负实体——[`is_negative_noun`]；③ 这间房自己的面板；④ 关系还在、成员记录已经读不出 noun 的。
//! 这样数出来的数与 `rooms/{refno}/tree` 上那间房的 `count` 同一口径（样例工程 205 间逐间相等）。
//!
//! **取数**与「按房间过滤」共用同一条语句（[`panel_member_rows_sql`]：逐面板图遍历、滤掉已删构件），
//! 只多带一列成员的 noun；一条语句最多带 [`PANELS_PER_STATEMENT`] 块面板，顺序执行。
//!
//! **只读**：不拿房间串行权、不拿库任务的独占权、不动任何水位；数的是读取那一刻的关系。
//!
//! **数不出时不拿 0 充数**：读透形态（关系不落库）→ `unknown`；读库出错、超过 [`COUNT_BUDGET`]、
//! 或关系里有解析不了的记录号 → `failed`。两种情况清单照给，每间房的 `member_count` 是 `null`，
//! 原因写在 `member_counts.reason`——原因是固定的话，不带库的报错原文（里面可能有地址），原文只进日志。

use aios_core::rs_surreal::IndexedResultsSerdeExt;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use aios_core::{RefU64, RefnoEnum};

use crate::fast_model::room_model::RoomPanels;
use crate::fast_model::spatial_query::is_negative_noun;
use crate::fast_model::spatial_rooms::{
    panel_member_rows_sql, parse_record_id, MemberCounts, MemberCountsExcluded, RoomsResponse,
    MEMBER_COUNTS_FAILED, MEMBER_COUNTS_READY, MEMBER_COUNTS_UNKNOWN,
};
use crate::fast_model::spatial_tree_view::TUBE_UNIT_NOUNS;

/// 一条语句最多带多少块面板（样例工程 230 块面板 → 两条语句）。
pub(crate) const PANELS_PER_STATEMENT: usize = 200;

/// 数构件数的时间封顶（含读「欠账的库」那一步）；超过就答 `failed`，不让读清单的人一直等。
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
    pub excluded: MemberCountsExcluded,
}

fn is_tube_unit_noun(noun: &str) -> bool {
    let noun = noun.trim();
    TUBE_UNIT_NOUNS
        .iter()
        .any(|unit| unit.eq_ignore_ascii_case(noun))
}

/// 计数规则（纯函数）。
///
/// 一个成员在一间房里只看一次：挂在这间房的两块面板上算一次；挂在两间房上，两间各算一次。
/// 看的时候按这个先后归类，落进哪类就不再往下看：这间房自己的面板 → 读不出 noun → 管道分支容器 →
/// 负实体 → 计入。所以「各房构件数之和 + `excluded` 四项之和」正好是「逐房去重后的成员总数」。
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
                }
            } else {
                counted.excluded.missing += 1;
            }
        }
    }
    counted
}

/// 库里读回来的一行（[`panel_member_rows_sql`] 带 noun 的形态）。
#[derive(Debug, serde::Deserialize)]
struct RawMemberRow {
    panel: String,
    member: String,
    #[serde(default)]
    noun: Option<String>,
}

/// 记录号解析不了的行返回 `None`：不能悄悄丢（丢了那间房就少数），由调用方记数并让这次结果作废。
fn member_row(raw: RawMemberRow) -> Option<MemberRow> {
    Some(MemberRow {
        panel: parse_record_id(&raw.panel)?,
        member: parse_record_id(&raw.member)?,
        noun: raw.noun,
    })
}

/// 读回来的全部边，和记录号解析不了的行数。
struct FetchedRows {
    rows: Vec<MemberRow>,
    unreadable: usize,
}

async fn fetch_member_rows(rooms: &[RoomPanels]) -> anyhow::Result<FetchedRows> {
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
    for chunk in keys.chunks(PANELS_PER_STATEMENT) {
        let sql = panel_member_rows_sql(chunk, true);
        let mut response = aios_core::SUL_DB.query(sql).await?.check()?;
        let raw: Vec<RawMemberRow> = response.take_serde(0)?;
        for row in raw {
            match member_row(row) {
                Some(row) => fetched.rows.push(row),
                None => fetched.unreadable += 1,
            }
        }
    }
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
///
/// `rooms` 与数的时候传给 [`count_room_members`] 的是同一份；清单按房间号排过序，所以按房间编号对回去。
/// 清单上对不回去的房间（不该有）同样是 `null`。
pub(crate) fn apply_member_counts(
    response: &mut RoomsResponse,
    rooms: &[RoomPanels],
    outcome: CountOutcome,
    owed_dbnums: Option<Vec<u32>>,
    elapsed_ms: u64,
) {
    let (status, reason, counted) = match outcome {
        CountOutcome::Ready(counted) => (MEMBER_COUNTS_READY, None, Some(counted)),
        CountOutcome::Unknown(reason) => (MEMBER_COUNTS_UNKNOWN, Some(reason), None),
        CountOutcome::Failed(reason) => (MEMBER_COUNTS_FAILED, Some(reason), None),
    };
    let count_of: HashMap<String, u64> = counted
        .as_ref()
        .map(|counted| {
            rooms
                .iter()
                .zip(&counted.counts)
                .map(|(room, count)| (room.room.refno().to_string(), *count))
                .collect()
        })
        .unwrap_or_default();
    for item in &mut response.rooms {
        item.member_count = Some(count_of.get(&item.refno).copied());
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
/// （`spatial_rooms::list_rooms_with_model` 一并给的）。
pub(crate) async fn attach_member_counts(response: &mut RoomsResponse, rooms: &[RoomPanels]) {
    let started = Instant::now();
    // 欠账的库与房间状态里「欠账 N 个库」是同一批（那一读自带 2 秒封顶）；评估不出来是 `None`，不当成没有欠账。
    let owed_dbnums = crate::data_interface::room_recompute::owed_dbnums_in_scope()
        .await
        .map(|mut dbnums| {
            dbnums.sort_unstable();
            dbnums.dedup();
            dbnums
        });
    let outcome = if crate::options::data_face().is_read_through() {
        CountOutcome::Unknown(REASON_READ_THROUGH.to_string())
    } else {
        let budget = COUNT_BUDGET.saturating_sub(started.elapsed());
        match tokio::time::timeout(budget, fetch_member_rows(rooms)).await {
            Ok(Ok(fetched)) if fetched.unreadable == 0 => {
                CountOutcome::Ready(count_room_members(rooms, &fetched.rows))
            }
            Ok(Ok(fetched)) => {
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
            Ok(Err(error)) => {
                log::warn!("数房间构件数：读归属关系失败，这次不给构件数: {error:#}");
                CountOutcome::Failed(REASON_QUERY_FAILED.to_string())
            }
            Err(_) => {
                log::warn!(
                    "数房间构件数：读归属关系超过 {} 秒，这次不给构件数",
                    COUNT_BUDGET.as_secs()
                );
                CountOutcome::Failed(format!(
                    "读归属关系超过 {} 秒，这次没数出构件数",
                    COUNT_BUDGET.as_secs()
                ))
            }
        }
    };
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    apply_member_counts(response, rooms, outcome, owed_dbnums, elapsed_ms);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_model::spatial_query::ElementAttributes;
    use crate::fast_model::spatial_rooms::{room_list_items, STATUS_READY};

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

    /// 1 号房（B202）面板 10、11；2 号房（A101）面板 20；3 号房（C303）没有面板。
    fn rooms() -> Vec<RoomPanels> {
        vec![
            room(1, "B202", &[10, 11]),
            room(2, "A101", &[20]),
            room(3, "C303", &[]),
        ]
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
            MemberCountsExcluded {
                tube_units: 2,
                ..nothing_excluded()
            },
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
            MemberCountsExcluded {
                negative: 2,
                ..nothing_excluded()
            }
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
        assert_eq!(
            counted.counts,
            vec![0, 1, 0],
            "只排除这间房自己的面板；别的房间的面板挂进来按普通成员算"
        );
        assert_eq!(
            counted.excluded,
            MemberCountsExcluded {
                own_panels: 1,
                ..nothing_excluded()
            },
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

    /// 每一对（房间，成员）恰好落进一类：构件数之和 + 四项排除之和 = 逐房去重后的成员总数。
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

    #[test]
    fn raw_rows_parse_record_ids_and_refuse_what_they_cannot_read() {
        let parsed = member_row(RawMemberRow {
            panel: "⟨4000000013_10⟩".into(),
            member: "4000000013_100".into(),
            noun: Some("PIPE".into()),
        });
        assert_eq!(parsed, Some(row(10, 100, Some("PIPE"))));
        let nounless: RawMemberRow =
            serde_json::from_str(r#"{"panel":"4000000013_10","member":"4000000013_100"}"#)
                .expect("noun 缺着也能读");
        assert_eq!(member_row(nounless), Some(row(10, 100, None)));
        let null_noun: RawMemberRow = serde_json::from_str(
            r#"{"panel":"4000000013_10","member":"4000000013_100","noun":null}"#,
        )
        .expect("noun 为 null 也能读");
        assert_eq!(member_row(null_noun), Some(row(10, 100, None)));
        for (panel, member) in [("4000000013_10", "not-a-refno"), ("", "4000000013_100")] {
            assert_eq!(
                member_row(RawMemberRow {
                    panel: panel.into(),
                    member: member.into(),
                    noun: Some("PIPE".into()),
                }),
                None,
                "解析不了的记录号不许变成一条能数的边: {panel} / {member}"
            );
        }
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
            excluded: MemberCountsExcluded {
                tube_units: 4,
                ..nothing_excluded()
            },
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
            [
                ("A101", Some(Some(3))),
                ("B202", Some(Some(7))),
                ("C303", Some(Some(0))),
            ],
            "没有面板的房间是确定的 0"
        );
        assert_eq!(
            response.member_counts,
            Some(MemberCounts {
                status: MEMBER_COUNTS_READY,
                reason: None,
                elapsed_ms: 42,
                excluded: Some(MemberCountsExcluded {
                    tube_units: 4,
                    ..nothing_excluded()
                }),
                owed_dbnums: Some(vec![7997, 8000]),
            })
        );
    }

    #[test]
    fn when_counting_did_not_happen_every_room_is_null_and_the_reason_is_given() {
        let rooms = rooms();
        for (outcome, status) in [
            (
                CountOutcome::Unknown(REASON_READ_THROUGH.to_string()),
                MEMBER_COUNTS_UNKNOWN,
            ),
            (
                CountOutcome::Failed(REASON_QUERY_FAILED.to_string()),
                MEMBER_COUNTS_FAILED,
            ),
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
            CountOutcome::Ready(RoomMemberCounts {
                counts: vec![9],
                excluded: nothing_excluded(),
            }),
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

    /// 口径与取数各只有一份实现：这份文件只许「引用」已有的规则，不许「另写一遍」。
    ///
    /// 用源码钉：取数硬编码全局库句柄，单测里搭不出等价夹具；而「用的是不是那一份」正好能从文本看出来。
    #[test]
    fn production_code_reuses_the_shared_rules_instead_of_restating_them() {
        let source = include_str!("spatial_room_counts.rs");
        let production = source
            .split_once("#[cfg(test)]")
            .expect("测试段必须存在")
            .0;
        // 只看代码，不看注释：注释里会提到被否决的写法。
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
                "panel_member_rows_sql(chunk, true)",
                "取数语句与按房间过滤共用一份（滤掉已删构件、走图遍历都钉在那边）",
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
        assert!(
            !code.to_lowercase().contains("lock"),
            "只读：数构件数不拿任何锁"
        );
        assert_eq!(PANELS_PER_STATEMENT, 200);
        assert_eq!(COUNT_BUDGET, Duration::from_secs(15));
    }
}
