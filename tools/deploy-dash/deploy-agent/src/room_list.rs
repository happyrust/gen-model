//! `GET /v1/rooms` 的判定与记账（纯函数，有单测）：留着的那一份能不能直接给、要不要发 `ListRooms`、
//! 结果到了怎么留、到点没等到回什么。等结果和发命令的接线在 `server.rs` 的 `h_rooms`。
//!
//! 代理只留最近一次读取结果；读清单只在有人请求时发生，结果走专用通道，不进状态快照、不动状态的 `seq`。

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use deploy_dash_proto as proto;
use proto::{RoomList, RoomsRead, rooms_state};

use crate::state::Snap;
use crate::{AGENT_VERSION, timefmt};

/// 留着的那一份读到多久之内可以直接给。
pub const REUSE_FOR: Duration = Duration::from_secs(60);
/// 发出去的 `ListRooms` 超过这么久没有结果就当它丢了，下一个请求可以再发。
pub const IN_FLIGHT_LOST_AFTER: Duration = Duration::from_secs(30);
/// 一个请求等读取结果最多等多久（缺省值，实际用 `AgentConfig::rooms_wait_max`）。
/// 要盖过后端数构件的 15 秒封顶和取数线程的 20 秒超时。
pub const WAIT_MAX: Duration = Duration::from_secs(25);

/// 留着的那一份能不能直接给：读成了（`ok`）、读到不超过一分钟、状态说后端在跑、房间模型没换代。
///
/// - `age`：读到多久了；`None` = 算不出来（时钟往回拨过），不给。
/// - `backend_running`：状态快照说后端在跑。后端停了还给一分钟前的清单，等于说它还在；
///   所以不给，让数据来源去答 `backend_down`。
/// - `status_generation`：状态里的房间模型代号；空 = 状态没报（旧后端），不比。
pub fn reusable(read: &RoomsRead, age: Option<Duration>, backend_running: bool, status_generation: &str) -> bool {
    read.is_ok() && age.is_some_and(|a| a <= REUSE_FOR) && backend_running && (status_generation.is_empty() || read.generation == status_generation)
}

/// 一个 `GET /v1/rooms` 进来时怎么办。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// 留着的那一份直接给。
    Serve,
    /// 等读取结果：`rooms_seq` 超过 `after` 就是到了。`send` = 这个请求要自己发 `ListRooms`
    /// （已有一次在飞就不发，只等）。
    Wait { after: u64, send: bool },
}

/// 判定，并在要发命令时把在飞标记立上。在 `Snap` 的写锁里调；命令由调用方在锁外发。
///
/// `fresh` = 请求带了 `fresh=1`：不用留着的那一份。还没有第一份状态时不知道后端在不在跑，不拦着。
pub fn decide(snap: &mut Snap, fresh: bool, now: Instant, wall: SystemTime) -> Decision {
    let serve = !fresh && {
        let (running, generation) = match &snap.stack {
            Some(st) => (st.backend_ok(), st.backend.as_ref().map(|b| b.room_generation.as_str()).unwrap_or("")),
            None => (true, ""),
        };
        let age = snap.rooms_at.and_then(|t| wall.duration_since(t).ok());
        snap.rooms.as_ref().is_some_and(|r| reusable(r, age, running, generation))
    };
    if serve {
        return Decision::Serve;
    }
    let in_flight = snap.rooms_in_flight.is_some_and(|t| now.saturating_duration_since(t) <= IN_FLIGHT_LOST_AFTER);
    if !in_flight {
        snap.rooms_in_flight = Some(now);
    }
    Decision::Wait { after: snap.rooms_seq, send: !in_flight }
}

/// 一份读取结果到了：留下它（更早的那一份丢掉），序号加一，在飞标记清掉。返回新的序号。
pub fn store(snap: &mut Snap, read: RoomsRead, wall: SystemTime) -> u64 {
    snap.rooms = Some(Arc::new(read));
    snap.rooms_at = Some(wall);
    snap.rooms_seq += 1;
    snap.rooms_in_flight = None;
    snap.rooms_seq
}

/// 留着的那一份、它的收到时刻、当前序号。锁里只拷指针，清单在锁外用。
pub fn stored(snap: &Snap) -> (Option<Arc<RoomsRead>>, Option<SystemTime>, u64) {
    (snap.rooms.clone(), snap.rooms_at, snap.rooms_seq)
}

/// 拼答复：读取结果原样带上（行的次序不动），加收到时刻和序号。
pub fn answer(read: &RoomsRead, at: Option<SystemTime>, seq: u64) -> RoomList {
    RoomList { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), at: at.map(timefmt::iso), seq, read: read.clone() }
}

/// 到点没等到结果的答复：`state = error` 加一句原因；`at` 为空（这一次没有读到东西），`seq` 是当前序号。
pub fn timed_out(waited: Duration, seq: u64) -> RoomList {
    let secs = if waited.subsec_nanos() == 0 { waited.as_secs().to_string() } else { format!("{:.1}", waited.as_secs_f64()) };
    let read = RoomsRead::unavailable(rooms_state::ERROR, format!("{secs} 秒内没有读到结果"));
    RoomList { schema: proto::SCHEMA, agent_version: AGENT_VERSION.into(), at: None, seq, read }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{ServiceState, StackState};
    use proto::{ReasonCode, RoomRow, SvcName, SvcState, Urls, rooms_counts};

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn ok_read(generation: &str) -> RoomsRead {
        RoomsRead {
            state: rooms_state::OK.into(),
            generation: generation.into(),
            counts: rooms_counts::READY.into(),
            owed_dbnums: Some(Vec::new()),
            rooms: vec![
                RoomRow { refno: "24381_100".into(), room_num: "R101".into(), name: "/1RX-RM01-R101".into(), dbnum: Some(7997), panel_count: 6, panel_refnos: None, missing_panel_refnos: None, member_count: Some(482), member_counts_by_dbnum: Some([("8000".to_string(), 482)].into()) },
                RoomRow { refno: "24381_410".into(), room_num: "R2".into(), name: String::new(), dbnum: None, panel_count: 0, panel_refnos: Some(vec![]), missing_panel_refnos: None, member_count: None, member_counts_by_dbnum: None },
            ],
            ..Default::default()
        }
    }

    fn stack(backend_up: bool, generation: &str) -> StackState {
        let svc = |svc: SvcName, up: bool| ServiceState {
            svc,
            enabled: true,
            state: if up { SvcState::Ok } else { SvcState::Stopped },
            reason_code: ReasonCode::None,
            reason: String::new(),
            checked: String::new(),
            next: String::new(),
            port: 0,
            pid: 0,
            ours: up,
            started_at: None,
            version: String::new(),
            log: String::new(),
        };
        StackState {
            generated_at: SystemTime::now(),
            elapsed_ms: 0,
            stack_version: String::new(),
            first_run: false,
            name: String::new(),
            root: String::new(),
            project: None,
            urls: Urls { frontend: String::new(), backend: String::new(), ops: String::new(), rs_server: String::new() },
            lock: Default::default(),
            backend: backend_up.then(|| proto::BackendHealth { status: "ok".into(), room_generation: generation.into(), ..Default::default() }),
            backend_config_generated: true,
            drift: Vec::new(),
            guard: Default::default(),
            backend_exe_note: String::new(),
            services: vec![svc(SvcName::Database, true), svc(SvcName::Backend, backend_up), svc(SvcName::RsServer, false), svc(SvcName::Frontend, false)],
        }
    }

    #[test]
    fn reusable_needs_ok_fresh_running_and_same_generation() {
        let r = ok_read("g1");
        assert!(reusable(&r, Some(secs(0)), true, "g1"));
        assert!(reusable(&r, Some(secs(60)), true, "g1"), "正好一分钟还能给");
        assert!(!reusable(&r, Some(secs(60) + Duration::from_millis(1)), true, "g1"), "过了一分钟：重读");
        assert!(!reusable(&r, None, true, "g1"), "算不出读到多久了：不给");
        assert!(!reusable(&r, Some(secs(1)), false, "g1"), "状态说后端没在跑：不给");
        assert!(!reusable(&r, Some(secs(1)), true, "g2"), "房间模型换代了：不给");
        assert!(reusable(&r, Some(secs(1)), true, ""), "状态没报代号：不比");
        assert!(!reusable(&ok_read(""), Some(secs(1)), true, "g1"), "清单没带代号而状态有：当作对不上");
        assert!(reusable(&ok_read(""), Some(secs(1)), true, ""));
    }

    #[test]
    fn only_ok_results_are_reusable() {
        use rooms_state::*;
        for state in [BACKEND_DOWN, INITIALIZING, BLOCKED, UNSUPPORTED, DISABLED, BACKEND_TOO_OLD, NOT_PROVIDED, ERROR, "something_new", ""] {
            let r = RoomsRead::unavailable(state, "原因");
            assert!(!reusable(&r, Some(secs(0)), true, ""), "{state} 不能直接给");
        }
        let empty = RoomsRead { rooms: Vec::new(), ..ok_read("g1") };
        assert!(reusable(&empty, Some(secs(0)), true, "g1"), "读成了但 0 间房也是一份正常结果");
    }

    #[test]
    fn first_read_sends_once_and_later_ones_only_wait() {
        let mut snap = Snap::default();
        let (t0, wall) = (Instant::now(), SystemTime::now());
        assert_eq!(decide(&mut snap, false, t0, wall), Decision::Wait { after: 0, send: true });
        assert_eq!(snap.rooms_in_flight, Some(t0));
        // 已有一次在飞：后来的（带不带 fresh）都不再发，只等同一个结果
        assert_eq!(decide(&mut snap, false, t0 + secs(1), wall), Decision::Wait { after: 0, send: false });
        assert_eq!(decide(&mut snap, true, t0 + secs(2), wall), Decision::Wait { after: 0, send: false });
        assert_eq!(snap.rooms_in_flight, Some(t0), "只等的请求不动在飞标记");

        // 结果到了：序号过了 after，标记清掉；再读直接给
        assert_eq!(store(&mut snap, ok_read("g1"), wall), 1);
        assert_eq!(snap.rooms_in_flight, None);
        assert_eq!(decide(&mut snap, false, t0 + secs(3), wall + secs(3)), Decision::Serve);
        assert_eq!(snap.rooms_in_flight, None, "直接给不立标记、不发命令");
    }

    #[test]
    fn in_flight_older_than_thirty_seconds_counts_as_lost() {
        let mut snap = Snap::default();
        let (t0, wall) = (Instant::now(), SystemTime::now());
        assert_eq!(decide(&mut snap, false, t0, wall), Decision::Wait { after: 0, send: true });
        assert_eq!(decide(&mut snap, false, t0 + IN_FLIGHT_LOST_AFTER, wall), Decision::Wait { after: 0, send: false }, "正好 30 秒还算在飞");
        let later = t0 + IN_FLIGHT_LOST_AFTER + Duration::from_millis(1);
        assert_eq!(decide(&mut snap, false, later, wall), Decision::Wait { after: 0, send: true }, "超过 30 秒：当它丢了，再发");
        assert_eq!(snap.rooms_in_flight, Some(later), "标记换成新发的这一次");
        assert_eq!(decide(&mut snap, false, later + secs(1), wall), Decision::Wait { after: 0, send: false });
    }

    #[test]
    fn stored_result_is_served_unless_fresh_stale_or_not_ok() {
        let mut snap = Snap::default();
        let (t0, wall) = (Instant::now(), SystemTime::now());
        store(&mut snap, ok_read("g1"), wall);
        assert_eq!(decide(&mut snap, false, t0, wall + secs(60)), Decision::Serve);
        // fresh=1：不用留着的那一份
        assert_eq!(decide(&mut snap, true, t0, wall + secs(1)), Decision::Wait { after: 1, send: true });
        store(&mut snap, ok_read("g1"), wall + secs(2));
        // 过了一分钟
        assert_eq!(decide(&mut snap, false, t0, wall + secs(63)), Decision::Wait { after: 2, send: true });
        // 时钟往回拨了：算不出读到多久，重读
        store(&mut snap, ok_read("g1"), wall + secs(100));
        assert_eq!(decide(&mut snap, false, t0, wall), Decision::Wait { after: 3, send: true });
        // 最近一次没读成：下一次还要读
        store(&mut snap, RoomsRead::unavailable(rooms_state::INITIALIZING, "房间模型正在初始化"), wall);
        assert_eq!(decide(&mut snap, false, t0, wall), Decision::Wait { after: 4, send: true });
    }

    #[test]
    fn decision_follows_the_status_snapshot() {
        let (t0, wall) = (Instant::now(), SystemTime::now());
        let mut snap = Snap { stack: Some(stack(true, "g1")), ..Default::default() };
        store(&mut snap, ok_read("g1"), wall);
        assert_eq!(decide(&mut snap, false, t0, wall), Decision::Serve);

        // 状态里的代号变了：留着的那一份是上一代的，重读
        snap.stack = Some(stack(true, "g2"));
        assert_eq!(decide(&mut snap, false, t0, wall), Decision::Wait { after: 1, send: true });
        store(&mut snap, ok_read("g2"), wall);
        assert_eq!(decide(&mut snap, false, t0, wall), Decision::Serve);

        // 状态没报代号（旧后端）：不比
        snap.stack = Some(stack(true, ""));
        assert_eq!(decide(&mut snap, false, t0, wall), Decision::Serve);

        // 状态说后端停了：不给一分钟内的旧清单，去问数据来源（它会答 backend_down）
        snap.stack = Some(stack(false, ""));
        assert_eq!(decide(&mut snap, false, t0, wall), Decision::Wait { after: 2, send: true });
    }

    #[test]
    fn store_keeps_only_the_latest_result() {
        let mut snap = Snap::default();
        let wall = SystemTime::now();
        assert_eq!(stored(&snap), (None, None, 0));
        snap.rooms_in_flight = Some(Instant::now());
        assert_eq!(store(&mut snap, ok_read("g1"), wall), 1);
        assert_eq!(store(&mut snap, RoomsRead::unavailable(rooms_state::BACKEND_DOWN, "后端没有运行"), wall + secs(5)), 2);
        let (read, at, seq) = stored(&snap);
        let read = read.unwrap();
        assert_eq!((read.state.as_str(), read.rooms.len(), at, seq), (rooms_state::BACKEND_DOWN, 0, Some(wall + secs(5)), 2));
        assert_eq!(snap.rooms_in_flight, None);
        assert_eq!(snap.seq, 0, "读房间清单不动状态的序号");
    }

    #[test]
    fn answers_carry_the_read_unchanged_and_timeouts_say_how_long() {
        let read = ok_read("g1");
        let at = SystemTime::now();
        let a = answer(&read, Some(at), 7);
        assert_eq!((a.schema, a.agent_version.as_str(), a.seq), (proto::SCHEMA, AGENT_VERSION, 7));
        assert_eq!(a.at.as_deref(), Some(timefmt::iso(at).as_str()));
        assert_eq!(a.read, read, "读取结果原样带上，行的次序不动");

        let t = timed_out(WAIT_MAX, 3);
        assert_eq!((t.read.state.as_str(), t.read.reason.as_str()), (rooms_state::ERROR, "25 秒内没有读到结果"));
        assert_eq!((t.at, t.seq, t.read.rooms.len(), t.read.owed_dbnums.clone()), (None, 3, 0, None));
        assert_eq!(t.read.counts, rooms_counts::UNKNOWN);
        assert_eq!(timed_out(Duration::from_millis(300), 0).read.reason, "0.3 秒内没有读到结果");
    }
}
