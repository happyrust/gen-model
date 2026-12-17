//! 模拟数据的房间清单（Spec 038）——面板这一份。清单怎么跟着模拟的房间状态走、环境变量 `DEPLOY_DASH_MOCK_ROOMS`
//! 怎么写，见 `deploy-agent/src/mock_rooms.rs` 开头。两份在下面两行标记之间逐字相同（本文件末尾的单测盯着），只有这里
//! 引用的类型用的是面板自己的。**改一边要连另一边一起改。**

use crate::room_list::{RoomRow, RoomsRead, counts, state};

// >>> 两份相同

/// 写死的清单（房间号、编号、名称、所在库、面板数、构件数）：12 间房、40 块面板，和模拟的房间卡片上的数相符。
/// 次序是真后端给的次序（按房间号的字符串序）。特意放了：同一个房间号在两个库里各一间（B110）、没有名称的（A203）、
/// 所在库答不出的（S994）、有面板但 0 个构件的（B204）、没有面板的（T050）、构件数不知道的（C017）。
const FIXED: [(&str, &str, &str, Option<u32>, u32, Option<u64>); 12] = [
    ("A101", "17496_1021", "/1RX-RM-A101", Some(7997), 4, Some(212)),
    ("A102", "17496_1034", "/1RX-RM-A102", Some(7997), 3, Some(96)),
    ("A203", "17496_1102", "", Some(7997), 2, Some(41)),
    ("B110", "24381_230", "/2WCC-RM-B110", Some(8000), 6, Some(318)),
    ("B110", "25688_77", "/SITE-RM-B110", Some(1112), 4, Some(143)),
    ("B204", "24381_355", "/2WCC-RM-B204", Some(8000), 3, Some(0)),
    ("C001", "25688_102", "/SITE-RM-C001", Some(1112), 5, Some(187)),
    ("C017", "26034_12", "/CAB-RM-C017", Some(8012), 2, None),
    ("R101", "24381_100", "/2WCC-RM-R101", Some(8000), 6, Some(157)),
    ("R972", "17496_2210", "/1RX-RM-R972", Some(7997), 3, Some(61)),
    ("S994", "30112_8", "/TMP-RM-S994", None, 2, Some(53)),
    ("T050", "26034_40", "/CAB-RM-T050", Some(8012), 0, Some(0)),
];

/// 造多少行有上限：再多只是让模拟变慢，看不出更多东西。
const MAX_ROWS: usize = 20_000;

/// 造出来的行落在这几个库里（都在模拟的设计库清单上）。
const LIBS: [u32; 4] = [7997, 8000, 8012, 1112];

/// 模拟两个构件来源库，允许房间本身在别的库。
fn mock_breakdown(count: u64) -> std::collections::BTreeMap<String, u64> {
    [(7997, count - count / 2), (8000, count / 2)]
        .into_iter()
        .filter(|(_, n)| *n > 0)
        .map(|(dbnum, n)| (dbnum.to_string(), n))
        .collect()
}

/// 清单的行：`None` 是写死的那 12 行，`Some(n)` 是造出来的 n 行。
pub fn rows(n: Option<usize>) -> Vec<RoomRow> {
    match n {
        None => FIXED
            .iter()
            .map(|&(room_num, refno, name, dbnum, panel_count, member_count)| RoomRow {
                refno: refno.to_string(),
                room_num: room_num.to_string(),
                name: name.to_string(),
                dbnum,
                panel_count,
                panel_refnos: None,
                missing_panel_refnos: None,
                member_count,
                member_counts_by_dbnum: member_count.map(mock_breakdown),
            })
            .collect(),
        Some(n) => (0..n.min(MAX_ROWS)).map(made_row).collect(),
    }
}

/// 造出来的第 `i` 行。每 10 行的最后一行和前一行同房间号、不同库；每隔若干行有一行没有名称、所在库答不出、
/// 没有面板、0 个构件、构件数不知道。房间号随下标递增，所以造出来的次序就是真后端给的次序。
fn made_row(i: usize) -> RoomRow {
    let k = if i % 10 == 9 { i - 1 } else { i };
    let room_num = format!("{}{:03}", (b'A' + (k / 1000 % 26) as u8) as char, k % 1000);
    let panel_count = (i % 7) as u32;
    let member_count = if panel_count == 0 || i % 11 == 10 {
        Some(0)
    } else if i % 29 == 28 {
        None
    } else {
        Some((i * 37 % 900 + 1) as u64)
    };
    RoomRow {
        refno: format!("{}_{}", 20_000 + i % 4, 100 + i),
        name: if i % 13 == 12 { String::new() } else { format!("/MOCK-RM-{room_num}") },
        dbnum: (i % 17 != 16).then(|| LIBS[i % 4]),
        room_num,
        panel_count,
        panel_refnos: None,
        missing_panel_refnos: None,
        member_count,
        member_counts_by_dbnum: member_count.map(mock_breakdown),
    }
}

/// 房间模型的代号：每重新初始化一次换一个值，样子照真的来（64 位十六进制）。
/// 状态里的 `room_generation` 和清单里的 `generation` 都用它，两边才对得上。
pub fn generation(runs: u32) -> String {
    let word = 0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(u64::from(runs) + 1);
    format!("{word:016x}").repeat(4)
}

/// 环境变量里写的那几样。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    /// 造多少行；`None` 用写死的那 12 行。
    pub rows: Option<usize>,
    /// 构件数这次给成哪一种（[`counts`] 的取值）。
    pub counts: &'static str,
    /// 欠着重算的库；`None` 是读不出来。
    pub owed: Option<Vec<u32>>,
    /// 每读几次出错一次；0 是不出错。
    pub fail_every: u32,
}

impl Default for Spec {
    fn default() -> Self {
        Self { rows: None, counts: counts::READY, owed: Some(Vec::new()), fail_every: 0 }
    }
}

impl Spec {
    pub fn from_env() -> Self {
        std::env::var("DEPLOY_DASH_MOCK_ROOMS").map(|text| Self::parse(&text)).unwrap_or_default()
    }

    /// 认不出的项不理会：模拟不为一个写错的开关起不来。
    pub fn parse(text: &str) -> Self {
        let mut spec = Self::default();
        for item in text.split(',').map(str::trim).filter(|item| !item.is_empty()) {
            if let Ok(n) = item.parse::<usize>() {
                spec.rows = (n > 0).then_some(n.min(MAX_ROWS));
            } else if let Some(value) = item.strip_prefix("counts=") {
                spec.counts = match value {
                    "ready" => counts::READY,
                    "unsupported" => counts::UNSUPPORTED,
                    "failed" => counts::FAILED,
                    "unknown" => counts::UNKNOWN,
                    _ => spec.counts,
                };
            } else if let Some(value) = item.strip_prefix("owed=") {
                spec.owed = if value == "unknown" {
                    None
                } else {
                    let mut dbnums: Vec<u32> = value.split('+').filter_map(|n| n.trim().parse().ok()).collect();
                    dbnums.sort_unstable();
                    dbnums.dedup();
                    Some(dbnums)
                };
            } else if let Some(value) = item.strip_prefix("fail-every=") {
                spec.fail_every = value.parse().unwrap_or(spec.fail_every);
            }
        }
        spec
    }
}

/// 模拟的房间状态里，读清单要看的几样。
#[derive(Clone, Copy, Debug)]
pub struct Now<'a> {
    pub backend_running: bool,
    /// 模拟的房间状态：`ready` / `loading` / `blocked`。
    pub status: &'a str,
    /// 未通过时的原因。
    pub error: &'a str,
    /// 在册房间数；0 就是空清单。
    pub rooms: u32,
    /// 这个场景里触发过几次重新初始化（决定代号，见 [`generation`]）。
    pub runs: u32,
}

/// 模拟源里读清单的那一份状态：开关，和读过几次。
#[derive(Clone, Debug, Default)]
pub struct MockRooms {
    spec: Spec,
    reads: u32,
}

impl MockRooms {
    pub fn from_env() -> Self {
        Self::new(Spec::from_env())
    }

    pub fn new(spec: Spec) -> Self {
        Self { spec, reads: 0 }
    }

    /// 读一次清单。
    pub fn read(&mut self, now: Now<'_>) -> RoomsRead {
        self.reads = self.reads.wrapping_add(1);
        answer(&self.spec, self.reads, now)
    }
}

/// 第 `read_no` 次（1 起）读清单的结果。原因的措辞照本机取数（面板的 `room_list.rs`）和真后端的来。
pub fn answer(spec: &Spec, read_no: u32, now: Now<'_>) -> RoomsRead {
    if !now.backend_running {
        return RoomsRead::unavailable(state::BACKEND_DOWN, "后端没有运行");
    }
    if spec.fail_every > 0 && read_no % spec.fail_every == 0 {
        return RoomsRead::unavailable(state::ERROR, "连不上后端（模拟的读取出错）");
    }
    match now.status {
        "ready" => {}
        "loading" => return RoomsRead::unavailable(state::INITIALIZING, "房间模型正在初始化"),
        "blocked" => return RoomsRead::unavailable(state::BLOCKED, if now.error.is_empty() { "房间模型没有通过" } else { now.error }),
        other => return RoomsRead::unavailable(state::ERROR, format!("模拟的房间状态不认识：{other}")),
    }
    let mut rooms = if now.rooms == 0 { Vec::new() } else { rows(spec.rows) };
    let counts_reason = match spec.counts {
        counts::UNSUPPORTED => "后端版本较旧，不提供构件数",
        counts::FAILED => "读归属关系超过 15 秒，这次没数出构件数",
        counts::UNKNOWN => "读透形态下房间归属不落库，数不出每间房的构件数",
        _ => "",
    };
    if spec.counts != counts::READY {
        // 没数成就不留数：每间房都是「不知道」，不是 0
        for room in &mut rooms {
            room.member_count = None;
            room.member_counts_by_dbnum = None;
        }
    }
    RoomsRead {
        state: state::OK.to_string(),
        reason: String::new(),
        generation: generation(now.runs),
        counts: spec.counts.to_string(),
        counts_reason: counts_reason.to_string(),
        // 不给构件数的老后端连「欠不欠」也不给
        owed_dbnums: if spec.counts == counts::UNSUPPORTED { None } else { spec.owed.clone() },
        rooms,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const READY: Now<'static> = Now { backend_running: true, status: "ready", error: "", rooms: 12, runs: 0 };

    fn sorted_by_room_num(rows: &[RoomRow]) -> bool {
        rows.windows(2).all(|pair| pair[0].room_num <= pair[1].room_num)
    }

    #[test]
    fn the_fixed_list_has_every_kind_of_row_the_page_must_show() {
        let rows = rows(None);
        assert_eq!(rows.len(), 12);
        assert_eq!(rows.iter().map(|r| r.panel_count).sum::<u32>(), 40);
        assert_eq!(rows.iter().map(|r| r.refno.as_str()).collect::<HashSet<_>>().len(), 12, "编号整份清单里唯一");
        assert!(sorted_by_room_num(&rows), "次序是后端给的次序：按房间号的字符串序");
        let b110: Vec<Option<u32>> = rows.iter().filter(|r| r.room_num == "B110").map(|r| r.dbnum).collect();
        assert_eq!(b110, [Some(8000), Some(1112)], "同一个房间号在两个库里各一间");
        assert_eq!(rows.iter().filter(|r| r.name.is_empty()).count(), 1, "没有名称的");
        assert_eq!(rows.iter().filter(|r| r.dbnum.is_none()).count(), 1, "所在库答不出的");
        assert_eq!(rows.iter().filter(|r| r.panel_count > 0 && r.member_count == Some(0)).count(), 1, "有面板但 0 个构件的");
        assert_eq!(rows.iter().filter(|r| r.panel_count == 0 && r.member_count == Some(0)).count(), 1, "没有面板的");
        assert_eq!(rows.iter().filter(|r| r.member_count.is_none()).count(), 1, "构件数不知道的");
        let libs: HashSet<u32> = rows.iter().filter_map(|r| r.dbnum).collect();
        assert_eq!(libs, HashSet::from(LIBS), "落在模拟的那四个库里");
    }

    #[test]
    fn made_rows_are_the_same_every_time_and_cover_the_same_kinds() {
        let made = rows(Some(5000));
        assert_eq!(made.len(), 5000);
        assert_eq!(made, rows(Some(5000)), "每次造出来的都一样");
        assert_eq!(rows(Some(30)), made[..30], "行只由下标决定，和总共造多少行无关");
        assert_eq!(made.iter().map(|r| r.refno.as_str()).collect::<HashSet<_>>().len(), 5000, "编号唯一");
        assert!(sorted_by_room_num(&made), "次序是后端给的次序");
        let twins = made.windows(2).filter(|pair| pair[0].room_num == pair[1].room_num).count();
        assert_eq!(twins, 500, "每 10 行有一对同房间号的");
        assert!(made.windows(2).filter(|pair| pair[0].room_num == pair[1].room_num).all(|pair| pair[0].dbnum != pair[1].dbnum), "同房间号的两间不在同一个库");
        for (what, count) in [
            ("没有名称", made.iter().filter(|r| r.name.is_empty()).count()),
            ("所在库答不出", made.iter().filter(|r| r.dbnum.is_none()).count()),
            ("没有面板", made.iter().filter(|r| r.panel_count == 0).count()),
            ("有面板但 0 个构件", made.iter().filter(|r| r.panel_count > 0 && r.member_count == Some(0)).count()),
            ("构件数不知道", made.iter().filter(|r| r.member_count.is_none()).count()),
            ("有构件", made.iter().filter(|r| r.member_count.is_some_and(|n| n > 0)).count()),
        ] {
            assert!(count >= 100, "{what}的行太少：{count}");
        }
        assert!(made.iter().all(|r| r.panel_count > 0 || r.member_count == Some(0)), "没有面板的房间构件数是 0");
        assert_eq!(rows(Some(usize::MAX)).len(), MAX_ROWS, "行数有上限");
    }

    #[test]
    fn the_answer_follows_the_mock_room_state() {
        let spec = Spec::default();
        let ready = answer(&spec, 1, READY);
        assert_eq!((ready.state.as_str(), ready.reason.as_str(), ready.counts.as_str(), ready.counts_reason.as_str()), ("ok", "", "ready", ""));
        assert_eq!(ready.rooms, rows(None));
        assert_eq!(ready.owed_dbnums, Some(Vec::new()), "没有欠账是空表，不是「不知道」");
        assert_eq!(ready.generation, generation(0));

        let none = answer(&spec, 1, Now { rooms: 0, ..READY });
        assert_eq!((none.state.as_str(), none.counts.as_str(), none.rooms.len()), ("ok", "ready", 0), "0 间房是一份空清单，不是读不到");

        for (now, state, reason) in [
            (Now { backend_running: false, ..READY }, "backend_down", "后端没有运行"),
            (Now { backend_running: false, status: "loading", ..READY }, "backend_down", "后端没有运行"),
            (Now { status: "loading", ..READY }, "initializing", "房间模型正在初始化"),
            (Now { status: "blocked", error: "读取 7997 库的房间数据超时", ..READY }, "blocked", "读取 7997 库的房间数据超时"),
            (Now { status: "blocked", ..READY }, "blocked", "房间模型没有通过"),
            (Now { status: "asleep", ..READY }, "error", "模拟的房间状态不认识：asleep"),
        ] {
            let read = answer(&spec, 1, now);
            assert_eq!((read.state.as_str(), read.reason.as_str()), (state, reason));
            // 读不到时不带行，构件数和欠账都是「不知道」
            assert_eq!((read.rooms.len(), read.counts.as_str(), read.owed_dbnums.as_ref(), read.generation.as_str()), (0, "unknown", None, ""));
        }
    }

    #[test]
    fn every_reinit_gets_a_generation_of_its_own() {
        let seen: HashSet<String> = (0..200).map(generation).collect();
        assert_eq!(seen.len(), 200);
        assert!(seen.iter().all(|g| g.len() == 64 && g.bytes().all(|b| b.is_ascii_hexdigit())), "样子照真的来");
        assert_eq!(answer(&Spec::default(), 1, Now { runs: 3, ..READY }).generation, generation(3));
    }

    #[test]
    fn the_switches_parse_and_unknown_ones_are_ignored() {
        assert_eq!(Spec::parse(""), Spec::default());
        assert_eq!(Spec::parse(" 5000 "), Spec { rows: Some(5000), ..Spec::default() });
        assert_eq!(Spec::parse("0"), Spec::default(), "0 行当作没写");
        assert_eq!(Spec::parse("999999").rows, Some(MAX_ROWS));
        assert_eq!(
            Spec::parse("fail-every=2, owed=8000+7997+8000 ,counts=failed,300"),
            Spec { rows: Some(300), counts: counts::FAILED, owed: Some(vec![7997, 8000]), fail_every: 2 }
        );
        assert_eq!(Spec::parse("owed=unknown").owed, None);
        assert_eq!(Spec::parse("counts=unsupported").counts, counts::UNSUPPORTED);
        assert_eq!(Spec::parse("counts=unknown,counts=ready").counts, counts::READY);
        assert_eq!(Spec::parse("counts=nonsense,what=ever,fail-every=x,-3"), Spec::default());
    }

    #[test]
    fn the_switches_show_the_cases_that_do_not_come_up_by_themselves() {
        // 构件数给不出：清单照给，每间房都是「不知道」，不是 0
        for (text, counts_state, owed) in [
            ("counts=unsupported,owed=8000", "unsupported", None),
            ("counts=failed,owed=8000", "failed", Some(vec![8000])),
            ("counts=unknown", "unknown", Some(Vec::new())),
        ] {
            let read = answer(&Spec::parse(text), 1, READY);
            assert_eq!((read.state.as_str(), read.counts.as_str(), read.rooms.len()), ("ok", counts_state, 12));
            assert!(!read.counts_reason.is_empty(), "{text}：要说为什么没有构件数");
            assert!(read.rooms.iter().all(|r| r.member_count.is_none() && r.member_counts_by_dbnum.is_none()), "{text}");
            assert_eq!(read.owed_dbnums, owed, "{text}");
        }

        // 欠账：给得出就是那几个库，读不出来是「不知道」
        assert_eq!(answer(&Spec::parse("owed=8000+7997"), 1, READY).owed_dbnums, Some(vec![7997, 8000]));
        assert_eq!(answer(&Spec::parse("owed=unknown"), 1, READY).owed_dbnums, None);

        // 造 n 行；模拟里 0 间房时照样是空清单
        assert_eq!(answer(&Spec::parse("5000"), 1, READY).rooms.len(), 5000);
        assert_eq!(answer(&Spec::parse("5000"), 1, Now { rooms: 0, ..READY }).rooms.len(), 0);

        // 每读 2 次出错一次；后端没在跑时照实说没在跑，不说出错
        let mut mock = MockRooms::new(Spec::parse("fail-every=2"));
        let states: Vec<String> = (0..4).map(|_| mock.read(READY).state).collect();
        assert_eq!(states, ["ok", "error", "ok", "error"]);
        let failed = answer(&Spec::parse("fail-every=2"), 2, READY);
        assert_eq!((failed.reason.as_str(), failed.rooms.len(), failed.counts.as_str()), ("连不上后端（模拟的读取出错）", 0, "unknown"));
        assert_eq!(answer(&Spec::parse("fail-every=2"), 2, Now { backend_running: false, ..READY }).state, "backend_down");
    }
}

// <<< 两份相同

/// 这一份和 `deploy-agent` 那一份对得上。
#[cfg(test)]
mod twin {
    /// 两行标记之间的那一段（含标记行），按行取，不受行尾写法影响。
    fn shared(source: &str) -> Vec<&str> {
        let lines: Vec<&str> = source.lines().collect();
        let at = |mark: &str| lines.iter().position(|line| line.trim() == mark).unwrap_or_else(|| panic!("找不到标记行「{mark}」"));
        lines[at("// >>> 两份相同")..=at("// <<< 两份相同")].to_vec()
    }

    #[test]
    fn the_two_copies_are_word_for_word_the_same() {
        let here = shared(include_str!("mock_rooms.rs"));
        let there = shared(include_str!("../../../deploy-agent/src/mock_rooms.rs"));
        assert!(here.len() > 200, "标记之间应当是整份实现和它的单测");
        // 不直接比两份全文：不一样时只报第一处不同的行，才看得清
        let first_difference = here.iter().zip(&there).position(|(a, b)| a != b).map(|i| (i, here[i], there[i]));
        assert_eq!(first_difference, None, "两份 mock_rooms.rs 在标记之间不一样了（行号从标记行算 0；前一个是面板这份）");
        assert_eq!(here.len(), there.len(), "两份 mock_rooms.rs 在标记之间的行数不同");
    }

    /// 默认特性下面板带着 `deploy-agent`：两边各读一次，面板这份转成协议里的样子之后和那边逐行相同。
    #[cfg(feature = "remote")]
    #[test]
    fn both_mocks_give_the_same_list() {
        use super::{Now, Spec, answer, generation};
        use crate::agent_adapter::rooms_read;
        use deploy_agent::mock_rooms as theirs;

        for rows in [None, Some(5000)] {
            let mine = rooms_read(answer(&Spec { rows, ..Spec::default() }, 1, Now { backend_running: true, status: "ready", error: "", rooms: 12, runs: 2 }));
            let other = theirs::answer(
                &theirs::Spec { rows, ..theirs::Spec::default() },
                1,
                theirs::Now { backend_running: true, status: "ready", error: "", rooms: 12, runs: 2 },
            );
            assert_eq!(mine.rooms.len(), rows.unwrap_or(12));
            for (i, (a, b)) in mine.rooms.iter().zip(&other.rooms).enumerate() {
                assert_eq!(a, b, "第 {} 行", i + 1);
            }
            assert_eq!(mine, other);
        }

        // 读不到的几种、开关开着的几种，也一样
        for (text, status, backend_running) in [
            ("", "loading", true),
            ("", "blocked", true),
            ("", "ready", false),
            ("counts=unsupported", "ready", true),
            ("counts=failed,owed=8000", "ready", true),
            ("owed=unknown,fail-every=1", "ready", true),
        ] {
            let error = "读取 7997 库的房间数据超时";
            let mine = rooms_read(answer(&Spec::parse(text), 1, Now { backend_running, status, error, rooms: 12, runs: 5 }));
            let other = theirs::answer(&theirs::Spec::parse(text), 1, theirs::Now { backend_running, status, error, rooms: 12, runs: 5 });
            assert_eq!(mine, other, "{text} / {status} / {backend_running}");
        }
        assert_eq!(generation(7), theirs::generation(7));
    }
}
