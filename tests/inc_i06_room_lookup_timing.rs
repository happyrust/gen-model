//! INC-I06：`e3d.room.lookup` 点查 ≤ 100 ms。
//!
//! 进程内嵌 `mem://`，不连外部库、不起 HTTP 服务。数据是几百个构件、多间房、多块面板上的
//! `room_relate`（HTTP 那一半再加一棵带后代的 `inst_relate`）。计时的是生产读口本身：
//!
//! - 索引命中：[`aios_database::query_service::lookup_indexed_room_memberships`]
//!   （`e3d.room.lookup` / `POST /api/v1/query` 的 `$pe<-room_relate`）；
//! - HTTP 落盘边查询（`http_api`）：[`aios_database::web_service::lookup_durable_room_edges`]
//!   （`GET /api/v1/element/rooms` 的后代展开 + 边目标）。
//!
//! 先用别的构件把查询计划跑热，再量**另一次**点查（热计划、这份结果没被缓存）和**同一构件再查一次**
//! （热缓存）。两次都要 ≤ 100 ms，并且房间号 / 面板 / 排序与种进去的数据逐条一致——空结果或固定答案过不了。
//!
//! CI 的 `project_hd` 口径没有 `http_api`，只编、只跑索引那一半；默认特性两条都跑。

use std::str::FromStr;
use std::time::{Duration, Instant};

use aios_core::pdms_types::RefU64;
use aios_database::query_service::{IndexedRoomMembership, lookup_indexed_room_memberships};

const BUDGET: Duration = Duration::from_millis(100);
const WORD0: u32 = 24383;
const ROOMS: u32 = 8;
const PANELS_PER_ROOM: u32 = 3;
const PANELS: u32 = ROOMS * PANELS_PER_ROOM;
const ELEMENTS: u32 = 480;
const ELEMENT_BASE: u32 = 10_000;

fn slash(seq: u32) -> String {
    format!("{WORD0}/{seq}")
}

fn key(seq: u32) -> String {
    format!("{WORD0}_{seq}")
}

fn pack(seq: u32) -> u64 {
    RefU64::from_str(&slash(seq))
        .unwrap_or_else(|error| panic!("打包 {}：{error}", slash(seq)))
        .0
}

fn assert_budget(label: &str, elapsed: Duration) {
    let ms = elapsed.as_secs_f64() * 1_000.0;
    eprintln!("  {label}: {ms:.2} ms");
    assert!(
        elapsed <= BUDGET,
        "{label} 单次 {ms:.2} ms，超过 INC-I06 的 100 ms"
    );
}

fn panel_seq(element_index: u32, slot: u32) -> u32 {
    let primary = element_index % PANELS;
    let mut panel = (element_index + slot * 11) % PANELS;
    if slot == 1 && panel == primary {
        panel = (panel + 1) % PANELS;
    }
    panel
}

struct ExpectedEdge {
    panel_seq: u32,
    room_num: String,
    inside_count: u8,
    center_dist: f32,
}

fn expected_edges(element_index: u32) -> Vec<ExpectedEdge> {
    let mut edges: Vec<ExpectedEdge> = (0..2)
        .map(|slot| {
            let panel = panel_seq(element_index, slot);
            ExpectedEdge {
                panel_seq: panel,
                room_num: format!("R{}", panel / PANELS_PER_ROOM),
                inside_count: u8::try_from((element_index + slot * 3) % 9).unwrap(),
                center_dist: ((element_index + slot) % 5) as f32,
            }
        })
        .collect();
    edges.sort_by(|left, right| {
        right.inside_count.cmp(&left.inside_count).then_with(|| {
            left.center_dist
                .partial_cmp(&right.center_dist)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| left.room_num.cmp(&right.room_num))
        })
    });
    edges
}

fn assert_index_hit(label: &str, hits: &[IndexedRoomMembership], element_index: u32) {
    let expect = expected_edges(element_index);
    assert_eq!(
        hits.len(),
        expect.len(),
        "{label} 返回 {} 条，种进去的是 {} 条：{hits:?}",
        hits.len(),
        expect.len()
    );
    for (hit, edge) in hits.iter().zip(&expect) {
        let panel = RefU64::from_str(&hit.panel).unwrap_or_else(|error| {
            panic!("{label} 面板 {:?} 解不出 refno：{error}", hit.panel)
        });
        assert_eq!(
            panel.0,
            pack(edge.panel_seq),
            "{label} 面板不对：{hit:?}，期望 {}",
            key(edge.panel_seq)
        );
        assert_eq!(hit.room_num, edge.room_num, "{label} 房号不对：{hit:?}");
        assert_eq!(
            hit.inside_count, edge.inside_count,
            "{label} 强度不对：{hit:?}"
        );
        assert!(
            (hit.center_dist - edge.center_dist).abs() < 0.01,
            "{label} 距离不对：{hit:?}"
        );
    }
}

async fn mem_db() -> surrealdb::Surreal<surrealdb::engine::any::Any> {
    let db = surrealdb::engine::any::connect("mem://")
        .await
        .expect("mem:// 需要 surrealdb 的 kv-mem");
    db.use_ns("inc_i06")
        .use_db("room_lookup")
        .await
        .expect("选择 ns/db");
    db
}

async fn exec(db: &surrealdb::Surreal<surrealdb::engine::any::Any>, sql: String) {
    db.query(sql)
        .await
        .expect("surreal 查询")
        .check()
        .expect("surreal 语句");
}

async fn seed_index_corpus(db: &surrealdb::Surreal<surrealdb::engine::any::Any>) {
    let mut rows = Vec::with_capacity(ELEMENTS as usize * 2);
    for index in 0..ELEMENTS {
        let element = ELEMENT_BASE + index;
        for edge in expected_edges(index) {
            rows.push(format!(
                "{{ id: room_relate:{panel}_{element_key}, in: pe:{panel}, out: pe:{element_key}, \
                 room_num: '{room}', inside_count: {inside}, center_dist: {dist} }}",
                panel = key(edge.panel_seq),
                element_key = key(element),
                room = edge.room_num,
                inside = edge.inside_count,
                dist = edge.center_dist,
            ));
        }
    }
    assert!(
        rows.len() >= 800,
        "规模不够：{} 条边，INC-I06 要几百个构件上的多房间数据",
        rows.len()
    );
    for chunk in rows.chunks(80) {
        exec(
            db,
            format!(
                "INSERT RELATION INTO room_relate [{}] RETURN NONE;",
                chunk.join(", ")
            ),
        )
        .await;
    }
}

#[tokio::test]
async fn indexed_room_lookup_stays_under_100ms_and_matches_the_seed() {
    let db = mem_db().await;
    seed_index_corpus(&db).await;

    for index in [3_u32, 9, 21, 40, 80, 120] {
        let hits = lookup_indexed_room_memberships(&db, &key(ELEMENT_BASE + index))
            .await
            .expect("预热点查");
        assert_index_hit("预热", &hits, index);
    }

    let cold_index = 400_u32;
    let started = Instant::now();
    let cold = lookup_indexed_room_memberships(&db, &key(ELEMENT_BASE + cold_index))
        .await
        .expect("索引命中点查");
    assert_budget("索引命中（这份结果没预热过）", started.elapsed());
    assert_index_hit("索引命中", &cold, cold_index);

    let hot_index = 21_u32;
    let started = Instant::now();
    let hot = lookup_indexed_room_memberships(&db, &key(ELEMENT_BASE + hot_index))
        .await
        .expect("热缓存点查");
    assert_budget("热缓存再查同一构件", started.elapsed());
    assert_index_hit("热缓存", &hot, hot_index);

    let empty = lookup_indexed_room_memberships(&db, &key(ELEMENT_BASE + ELEMENTS + 50))
        .await
        .expect("没有边的构件");
    assert!(empty.is_empty(), "没有边的构件不该查出归属：{empty:?}");
    assert_ne!(
        cold, hot,
        "两个不同构件查出了同一份答案，点查没有按构件区分"
    );
}

/// 落盘 HTTP 读口：问一根管子，边在后代上。`http_api` 才有这条服务路径。
#[cfg(feature = "http_api")]
#[tokio::test]
async fn http_durable_room_lookup_stays_under_100ms_and_reaches_descendants() {
    use aios_database::web_service::lookup_durable_room_edges;

    const PARENT: u32 = 50_000;
    const OTHER: u32 = 50_001;
    const CHILD_BASE: u32 = 20_000;
    const CHILDREN: u32 = 360;
    const OTHER_BASE: u32 = 30_000;
    const OTHER_CHILDREN: u32 = 120;

    let db = mem_db().await;
    let parent_pack = pack(PARENT);
    let other_pack = pack(OTHER);

    let mut insts = Vec::new();
    let mut edges = Vec::new();
    let push_branch = |insts: &mut Vec<String>,
                       edges: &mut Vec<String>,
                       parent: u64,
                       base: u32,
                       count: u32| {
        for offset in 0..count {
            let seq = base + offset;
            let child = pack(seq);
            let child_key = key(seq);
            insts.push(format!(
                "{{ id: type::thing('inst_relate', '{child_key}'), in: type::thing('pe', '{child_key}'), \
                 out: type::thing('inst_info', '{child_key}'), anc: [{child}, {parent}] }}"
            ));
            let panel = offset % PANELS;
            edges.push(format!(
                "{{ id: room_relate:{panel_key}_{child_key}, in: pe:{panel_key}, out: pe:{child_key}, \
                 room_num: 'R{room}', inside_count: 8, center_dist: 1.0 }}",
                panel_key = key(panel),
                room = panel / PANELS_PER_ROOM,
            ));
        }
    };
    push_branch(&mut insts, &mut edges, parent_pack, CHILD_BASE, CHILDREN);
    push_branch(
        &mut insts,
        &mut edges,
        other_pack,
        OTHER_BASE,
        OTHER_CHILDREN,
    );
    assert_eq!(insts.len(), (CHILDREN + OTHER_CHILDREN) as usize);
    for chunk in insts.chunks(60) {
        exec(
            &db,
            format!(
                "INSERT RELATION INTO inst_relate [{}] RETURN NONE;",
                chunk.join(", ")
            ),
        )
        .await;
    }
    for chunk in edges.chunks(80) {
        exec(
            &db,
            format!(
                "INSERT RELATION INTO room_relate [{}] RETURN NONE;",
                chunk.join(", ")
            ),
        )
        .await;
    }

    let other = lookup_durable_room_edges(&db, &slash(OTHER))
        .await
        .expect("预热另一根");
    assert_eq!(other.len(), OTHER_CHILDREN as usize, "隔壁分支的边丢了");

    let started = Instant::now();
    let hits = lookup_durable_room_edges(&db, &slash(PARENT))
        .await
        .expect("HTTP 落盘点查");
    assert_budget("HTTP 落盘边查询（计划已热、这根没查过）", started.elapsed());
    assert_eq!(hits.len(), CHILDREN as usize, "后代房间边条数不对");
    assert!(
        hits.iter().all(|hit| {
            let seq = hit
                .holder
                .rsplit('_')
                .next()
                .and_then(|text| text.parse::<u32>().ok())
                .unwrap_or(0);
            (CHILD_BASE..CHILD_BASE + CHILDREN).contains(&seq)
        }),
        "点查混进了别的分支：{hits:?}"
    );
    let sample_seq = CHILD_BASE + 7;
    let sample = hits
        .iter()
        .find(|hit| hit.holder == key(sample_seq))
        .unwrap_or_else(|| panic!("没有后代 {} 的边", key(sample_seq)));
    let sample_panel = 7 % PANELS;
    assert_eq!(sample.room_num, format!("R{}", sample_panel / PANELS_PER_ROOM));
    assert_eq!(
        RefU64::from_str(&sample.panel).expect("面板").0,
        pack(sample_panel)
    );

    let started = Instant::now();
    let again = lookup_durable_room_edges(&db, &slash(PARENT))
        .await
        .expect("HTTP 热缓存点查");
    assert_budget("HTTP 落盘边查询热缓存", started.elapsed());
    assert_eq!(again.len(), hits.len());
    assert_eq!(again[0].room_num, hits[0].room_num);
}
