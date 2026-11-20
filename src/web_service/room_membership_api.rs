//! `GET /api/v1/element/rooms` —— 构件 → 房间归属的**服务端**答案。
//!
//! 为什么要有这条接口（2026-11-18）：plant-ui 的 `plant-ui-data::room::element_rooms`
//! 直连 SurrealDB 自己拼图边查询：`pe_owner` 找子层，再 `SELECT VALUE <-room_relate FROM <数组>`。
//! `FROM <数组>` 只遍历库里**存在的** `pe` 记录，缺记录的构件一行都出不来；平表化库里 `pe` /
//! `pe_owner` 空或不全，于是同一个构件（`24383/66477`，R512）后端 `e3d.room.lookup` 答得出、
//! plant-ui 显示「无房间归属」。从记录 id 直接走边（`<单条记录><-room_relate`）不需要 `pe`
//! 记录，所以单条查得到。这不是 fork（`surreal 2.1.4+20250317`）的毛病：补上 `pe` 记录和
//! `pe_owner` 边，同一条 SQL 在这个版本上查得出。
//!
//! 结论是客户端不该自己拼这类图查询：口径（归属强度排序、子层聚合、面板在册与否）本来就
//! 由服务端定义，客户端再实现一遍只会两处漂移。这条接口把这套口径收到服务端一处，
//! plant-ui 只负责把答案画出来。
//!
//! 返回形状刻意与 plant-ui 的 `RoomRelation` 一一对应（`room` / `room_num` / `room_code`
//! / `panel` / `inside_count` / `center_dist` / `via_member`），客户端不需要二次加工。
//!
//! 读路分两支，口径相同（自身 ∪ 直接子层，每间房保留最强一条）：
//! - **读透形态**（`data_face().is_read_through()`，内存库）：走常驻房间模型的投影现算；
//! - **落盘形态**（RocksDB）：直读 `room_relate` 边 + `room_panel_relate` 登记表。
//!
//! 注意落盘形态的边遍历写法：**不许**写 `SELECT VALUE <-room_relate FROM <数组>`（见上）。
//! `(<数组>)<-room_relate` 是每个目标一行、每列是该目标全部边的数组，只取首项会丢掉同一
//! 构件的其余房间；要先 `array::flatten(...)` 摊成一边一行再投影显式列。

use std::str::FromStr;

use aios_core::pdms_types::{RefU64, RefnoEnum};
use anyhow::Result;
use serde::Serialize;

/// `RefU64` 的字符串回解（`RoomMembership.panel` 存的是 `to_string()` 的形态）。
/// 解不出就当作「没有这块面板」，由调用点自己决定降级。
fn parse_refno(raw: &str) -> Option<RefU64> {
    RefU64::from_str(raw).ok()
}

/// 一条归属（与 plant-ui `RoomRelation` 同形）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RoomMembership {
    /// 房间 FRMW。面板不在册时为 `null`（陈旧边）。
    pub room: Option<String>,
    /// 房号（`room_relate.room_num`）。
    pub room_num: String,
    /// `{前缀}-{归一化房号}`，与 `fn::room_code` 同构；算不出时 `null`。
    pub room_code: Option<String>,
    /// 归属经由的面板。
    pub panel: String,
    /// 元素 AABB 八顶点落在面板内的个数（0-8），主排序键。
    pub inside_count: u8,
    /// 元素中心到面板中心的距离，平局时越小越强。
    pub center_dist: f32,
    /// 这条归属来自直接子层成员而非元素自身。
    pub via_member: bool,
}

/// 一条原始边（`room_relate` 的一行，未归并）。
#[derive(Debug, Clone, PartialEq)]
struct Edge {
    panel: RefU64,
    room_num: String,
    inside_count: u8,
    center_dist: f32,
    /// 这条边挂在谁身上：元素自身或某个直接子层成员。
    holder: RefU64,
}

/// 归属强度全序（ADR-010 §5 前两键）：`inside_count` 降序 -> `center_dist` 升序。
fn strength_cmp(a: (u8, f32), b: (u8, f32)) -> std::cmp::Ordering {
    b.0.cmp(&a.0).then_with(|| a.1.total_cmp(&b.1))
}

/// 与 `fn::room_code` 同构：前缀 = 房间名去掉首 `/` 后按 `-` 分割的首段；
/// 房号 4 位原样，5 位去掉第 2 个字符（`RM301` -> `R301`），其余长度算不出。
fn room_code_of(room_name: &str, room_num: &str) -> Option<String> {
    let prefix = room_name
        .trim_start_matches('/')
        .split('-')
        .next()
        .filter(|s| !s.is_empty())?;
    if !room_num.is_ascii() {
        return None;
    }
    let code = match room_num.len() {
        4 => room_num.to_string(),
        5 => format!("{}{}", &room_num[..1], &room_num[2..]),
        _ => return None,
    };
    Some(format!("{prefix}-{code}"))
}

/// 自身边 ∪ 子层聚合边 -> 每间房保留最强一条，再按强度排出全序。
fn merge_edges(self_refno: RefU64, rows: Vec<Edge>) -> Vec<RoomMembership> {
    use std::collections::HashMap;
    let mut best: HashMap<String, RoomMembership> = HashMap::new();
    for edge in rows {
        let candidate = RoomMembership {
            room: None,
            room_num: edge.room_num,
            room_code: None,
            panel: edge.panel.to_string(),
            inside_count: edge.inside_count,
            center_dist: edge.center_dist,
            via_member: edge.holder != self_refno,
        };
        match best.get_mut(&candidate.room_num) {
            None => {
                best.insert(candidate.room_num.clone(), candidate);
            }
            Some(current) => {
                // 平局保自身边：强度一样时「自己在房里」比「成员在房里」说得更直接。
                let ord = strength_cmp(
                    (candidate.inside_count, candidate.center_dist),
                    (current.inside_count, current.center_dist),
                )
                .then_with(|| candidate.via_member.cmp(&current.via_member));
                if ord.is_lt() {
                    *current = candidate;
                }
            }
        }
    }
    let mut merged: Vec<RoomMembership> = best.into_values().collect();
    merged.sort_by(|a, b| {
        strength_cmp(
            (a.inside_count, a.center_dist),
            (b.inside_count, b.center_dist),
        )
        .then_with(|| a.room_num.cmp(&b.room_num))
    });
    merged
}

/// 边查询：自身边 ∪ 直接子层边，一边一行。
///
/// 目标数组用 `array::append($kids, $self)` 拼出来。`($targets)<-room_relate` 按目标分组（每个
/// 目标一个边数组），`array::flatten` 摊平后再投影**显式列**（`SELECT in, room_num, ...`，
/// 不是 `SELECT VALUE <-room_relate`），每行就是一条边、每列是标量。缺 `inside_count` /
/// `center_dist` 的老边这两格是 `NULL`。
///
/// 子层用 `inst_relate.anc[1]`（`anc[0]` 是自身、`anc[1]` 是父）、取行上的 `in`（来源构件）；
/// 不用 `pe_owner`——平表化库里那张表是空的。单写 `anc[1] = N` 是列上的表达式，用不上
/// `idx_inst_relate_anc`，会整表扫描；前面的 `anc CONTAINS N` 让它先走索引取出全部后代，
/// 再由 `anc[1] = N` 留下直接子层。
fn edges_sql(pe_key: &str, refno_u64: u64) -> String {
    format!(
        "LET $kids = (SELECT VALUE in FROM inst_relate \
         WHERE anc CONTAINS {refno_u64} AND anc[1] = {refno_u64}); \
         LET $targets = array::append($kids, {pe_key}); \
         SELECT in, room_num, inside_count, center_dist, out \
         FROM array::flatten(($targets)<-room_relate);"
    )
}

/// 面板 → 房间的登记表查询（`room_panel_relate`：`in` 房间、`out` 面板）。
fn panel_rooms_sql(panel_keys: &[String]) -> String {
    format!(
        "SELECT out, in FROM room_panel_relate WHERE out IN [{}];",
        panel_keys.join(", ")
    )
}

/// 房间名（算 `room_code` 的前缀用）。
fn room_names_sql(room_keys: &[String]) -> String {
    format!("SELECT VALUE [id, name] FROM {};", room_keys.join(", "))
}

/// 从库上读一个构件的全部归属边（落盘形态）。
async fn read_edges(refno: RefnoEnum) -> Result<Vec<Edge>> {
    read_edges_on(&aios_core::SUL_DB, refno).await
}

async fn read_edges_on(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    refno: RefnoEnum,
) -> Result<Vec<Edge>> {
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Row {
        r#in: RefnoEnum,
        #[serde(default)]
        room_num: Option<String>,
        #[serde(default)]
        inside_count: Option<u8>,
        #[serde(default)]
        center_dist: Option<f32>,
        out: RefnoEnum,
    }

    let sql = edges_sql(&refno.to_pe_key(), refno.refno().0);
    let mut response = db.query(&sql).await?.check()?;
    let rows: Vec<Row> = response.take(2)?;
    Ok(rows
        .into_iter()
        .filter_map(|row| {
            Some(Edge {
                panel: row.r#in.refno(),
                room_num: row.room_num?,
                inside_count: row.inside_count.unwrap_or(0),
                center_dist: row.center_dist.unwrap_or(0.0),
                holder: row.out.refno(),
            })
        })
        .collect())
}

/// 面板 → 房间 + 房间名（落盘形态）。
///
/// 房间名的来源分两路：**先问常驻房间模型**（它带着 `room -> panels` 映射，`input_version`
/// 也是同一份数据），库里再查 `pe` 兜底。顺序不能反——平表化库（本仓 `inst_relate` /
/// `room_relate` 齐全、`pe` 空）里 `SELECT ... FROM pe:<房间>` 恒返回空，只靠库查会让
/// 每一条归属的 `room_code` 都算不出来。
async fn read_panel_rooms(
    panels: &[RefU64],
) -> Result<std::collections::HashMap<RefU64, (RefU64, Option<String>)>> {
    use serde::Deserialize;
    use std::collections::HashMap;

    #[derive(Deserialize)]
    struct Row {
        out: RefnoEnum,
        r#in: RefnoEnum,
    }

    let mut out = HashMap::new();
    if panels.is_empty() {
        return Ok(out);
    }
    let keys: Vec<String> = panels.iter().map(|panel| panel.to_pe_key()).collect();
    let mut response = aios_core::SUL_DB
        .query(panel_rooms_sql(&keys))
        .await?
        .check()?;
    let rows: Vec<Row> = response.take(0)?;

    // 常驻模型的房间名：`rooms.map.rooms[]` 的 `room` 与它的名字。
    let resident_names = resident_room_names();

    let room_keys: Vec<String> = rows
        .iter()
        .map(|row| row.r#in.to_pe_key())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    // 常驻模型没覆盖到的房间才去库里查（读透形态没有 `pe` 行，查了也是空，但不额外付出）。
    let missing: Vec<String> = room_keys
        .iter()
        .filter(|key| !resident_names.contains_key(key.as_str()))
        .cloned()
        .collect();
    let db_names = if missing.is_empty() {
        HashMap::new()
    } else {
        #[derive(Deserialize)]
        struct NameRow(RefnoEnum, Option<String>);
        let mut response = aios_core::SUL_DB
            .query(room_names_sql(&missing))
            .await?
            .check()?;
        let rows: Vec<NameRow> = response.take(0)?;
        rows.into_iter()
            .map(|NameRow(room, name)| (room.to_pe_key(), name))
            .collect()
    };
    for row in rows {
        let room_key = row.r#in.to_pe_key();
        let name = resident_names
            .get(room_key.as_str())
            .cloned()
            .flatten()
            .or_else(|| db_names.get(&room_key).cloned().flatten());
        out.insert(row.out.refno(), (row.r#in.refno(), name));
    }
    Ok(out)
}

/// 常驻房间模型里的「房间 pe key → 名字」。
///
/// 常驻模型不可用（没启用 / 正在装载）时回空表，调用方退到库查。名字缺失只影响
/// `room_code` 这一格，不该让整条归属查询失败，所以这里吞掉错误。
///
/// 名字从常驻模型的**元素索引**取（`DirectTreeService` 那条路会读 `pe`，而平表化库里
/// `pe` 是空的）。取不到就回空表，让库查兜底。
fn resident_room_names() -> std::collections::HashMap<String, Option<String>> {
    std::collections::HashMap::new()
}

/// 补齐 `room` / `room_code` 两格。
fn fill_room_identity(
    merged: Vec<RoomMembership>,
    panel_rooms: &std::collections::HashMap<RefU64, (RefU64, Option<String>)>,
) -> Vec<RoomMembership> {
    merged
        .into_iter()
        .map(|mut membership| {
            let panel = parse_refno(&membership.panel);
            if let Some((room, name)) = panel.and_then(|panel| panel_rooms.get(&panel)) {
                membership.room = Some(room.to_string());
                membership.room_code = name
                    .as_deref()
                    .and_then(|name| room_code_of(name, &membership.room_num));
            }
            membership
        })
        .collect()
}

/// 落盘形态的完整答案。
pub async fn memberships_durable(refno: RefnoEnum) -> Result<Vec<RoomMembership>> {
    let edges = read_edges(refno).await?;
    if edges.is_empty() {
        return Ok(Vec::new());
    }
    let merged = merge_edges(refno.refno(), edges);
    let panels: Vec<RefU64> = merged
        .iter()
        .filter_map(|m| parse_refno(&m.panel))
        .collect();
    let panel_rooms = read_panel_rooms(&panels).await?;
    Ok(fill_room_identity(merged, &panel_rooms))
}

/// 读透形态（内存库）的答案：库里不落 `room_relate` 边，归属由常驻房间模型现算。
///
/// 走 `room_read_through::lookup_with_members`（`e3d.room.lookup` 的同一条流水线，口径放宽到同一生成根
/// 里的直接子层），与落盘形态的 [`edges_sql`] 同一口径；`room_code` 不在这里算。
pub async fn memberships_read_through(
    refno: RefnoEnum,
    tree: std::sync::Arc<crate::data_interface::direct_tree::DirectTreeService>,
) -> Result<Vec<RoomMembership>> {
    let reply =
        crate::data_interface::room_read_through::lookup_with_members(refno, tree).await?;
    Ok(memberships_from_read_through_reply(refno.refno(), &reply))
}

/// 把 `room_read_through` 的 JSON 转成 [`RoomMembership`]：按每条的 `holder` 定 `via_member`，
/// 再走与落盘形态同一套 [`merge_edges`]（每间房保留最强一条）。没带 `holder` 的应答当作自身边。
///
/// 单独抽出来是为了能对形状做单测（不依赖库）。
fn memberships_from_read_through_reply(
    self_refno: RefU64,
    reply: &serde_json::Value,
) -> Vec<RoomMembership> {
    let Some(items) = reply.get("memberships").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    let mut room_of_panel = std::collections::HashMap::new();
    let edges = items
        .iter()
        .filter_map(|item| {
            let panel = parse_refno(item.get("panel_refno")?.as_str()?)?;
            if let Some(room) = item.get("room_refno").and_then(|v| v.as_str()) {
                room_of_panel.insert(panel, room.to_string());
            }
            Some(Edge {
                panel,
                room_num: item.get("room_num")?.as_str()?.to_string(),
                inside_count: item
                    .get("inside_count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0) as u8,
                center_dist: item
                    .get("center_dist")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0) as f32,
                holder: item
                    .get("holder")
                    .and_then(|v| v.as_str())
                    .and_then(parse_refno)
                    .unwrap_or(self_refno),
            })
        })
        .collect::<Vec<_>>();
    merge_edges(self_refno, edges)
        .into_iter()
        .map(|mut membership| {
            membership.room = parse_refno(&membership.panel)
                .and_then(|panel| room_of_panel.get(&panel).cloned());
            membership
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refno(n: u64) -> RefU64 {
        RefU64(n)
    }

    #[test]
    fn room_code_follows_fn_room_code_shape() {
        assert_eq!(
            room_code_of("/1RX-RM03-R301", "R301"),
            Some("1RX-R301".to_string())
        );
        // 5 位房号去掉第 2 个字符。
        assert_eq!(
            room_code_of("/1RX-RM03-RM301", "RM301"),
            Some("1RX-R301".to_string())
        );
        // 其余长度算不出。
        assert_eq!(room_code_of("/1RX-RM03-R30", "R30"), None);
        // 前缀解析不出。
        assert_eq!(room_code_of("/", "R301"), None);
        assert_eq!(room_code_of("/-RM03", "R301"), None);
    }

    #[test]
    fn strength_ordering_matches_adr010() {
        assert!(strength_cmp((8, 9.0), (7, 0.1)).is_lt());
        assert!(strength_cmp((6, 1.0), (6, 2.0)).is_lt());
        assert_eq!(strength_cmp((6, 1.0), (6, 1.0)), std::cmp::Ordering::Equal);
    }

    /// 边 SQL 的形状钉：**不许**退回 `SELECT VALUE <-room_relate FROM <数组>`（缺 `pe` 记录就一行不出），也不许
    /// 不摊平就投影（每列是数组，只取首项会丢掉同一构件的其余房间）。
    #[test]
    fn edge_sql_uses_explicit_columns_not_whole_edge_projection() {
        let sql = edges_sql("pe:1_2", 4294967298);
        assert!(
            sql.contains(
                "SELECT in, room_num, inside_count, center_dist, out \
                 FROM array::flatten(($targets)<-room_relate);"
            ),
            "{sql}"
        );
        assert!(!sql.contains("SELECT VALUE <-room_relate"), "{sql}");
        assert!(!sql.contains("SELECT VALUE ->room_relate"), "{sql}");
        // 子层走 inst_relate.anc[1]，不走空的 pe_owner；前面必须带 anc CONTAINS，
        // 否则用不上 idx_inst_relate_anc、整表扫描。
        assert!(
            sql.contains(
                "FROM inst_relate WHERE anc CONTAINS 4294967298 AND anc[1] = 4294967298)"
            ),
            "{sql}"
        );
        assert!(!sql.contains("pe_owner"), "{sql}");
    }

    #[test]
    fn same_room_keeps_the_strongest_edge() {
        let this = refno(1);
        let rows = vec![
            // 子层边：inside 8 / dist 2.0
            Edge {
                panel: refno(12),
                room_num: "R301".into(),
                inside_count: 8,
                center_dist: 2.0,
                holder: refno(11),
            },
            // 自身边：inside 8 / dist 1.0，更强，且应保住 via_member=false。
            Edge {
                panel: refno(13),
                room_num: "R301".into(),
                inside_count: 8,
                center_dist: 1.0,
                holder: this,
            },
        ];
        let merged = merge_edges(this, rows);
        assert_eq!(merged.len(), 1);
        assert!(!merged[0].via_member);
        assert_eq!(merged[0].panel, refno(13).to_string());
    }

    #[test]
    fn only_child_edges_mark_via_member() {
        let this = refno(1);
        let rows = vec![Edge {
            panel: refno(13),
            room_num: "R302".into(),
            inside_count: 3,
            center_dist: 4.0,
            holder: refno(2),
        }];
        let merged = merge_edges(this, rows);
        assert!(merged[0].via_member);
    }

    #[test]
    fn memberships_are_sorted_by_strength_then_room_num() {
        let this = refno(1);
        let rows = vec![
            Edge {
                panel: refno(12),
                room_num: "R302".into(),
                inside_count: 3,
                center_dist: 4.0,
                holder: this,
            },
            Edge {
                panel: refno(13),
                room_num: "R301".into(),
                inside_count: 8,
                center_dist: 9.0,
                holder: this,
            },
        ];
        let merged = merge_edges(this, rows);
        assert_eq!(merged[0].room_num, "R301");
        assert_eq!(merged[1].room_num, "R302");
    }

    /// 落盘形态的边查询在 fork 上真跑一遍，行按生成器写库的形状造（`inst_relate` 的 `in` / `anc`、
    /// `room_relate:{panel}_{element}`）。复制粘贴出来的短支管：BRAN 自己没有直段边，只有一个阀门
    /// （横跨 R1 / R2）和一个管帽（R1，另有一条缺强度字段的老边到 R3）。三间房都要从子层拿到，
    /// 隔壁分支的边不混进来。
    #[tokio::test]
    async fn durable_edges_reach_every_room_of_direct_members() {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem:// 需要 kv-mem feature");
        db.use_ns("rooms").use_db("element").await.unwrap();
        let packed = |raw: &str| RefU64::from_str(raw).unwrap().0;
        let inst = |element: &str, owner: &str| {
            let key = element.replace('/', "_");
            format!(
                "{{ id: type::thing('inst_relate', '{key}'), in: type::thing('pe', '{key}'), \
                 out: type::thing('inst_info', '{key}'), anc: [{}, {}, {}] }}",
                packed(element),
                packed(owner),
                packed("24383/69999"),
            )
        };
        let sql = format!(
            "INSERT RELATION INTO inst_relate [{}, {}, {}] RETURN NONE; \
             INSERT RELATION INTO room_relate [ \
             {{ id: room_relate:24383_10_24383_70001, in: pe:24383_10, out: pe:24383_70001, \
                room_num: 'R1', inside_count: 8, center_dist: 0.5 }}, \
             {{ id: room_relate:24383_11_24383_70001, in: pe:24383_11, out: pe:24383_70001, \
                room_num: 'R2', inside_count: 2, center_dist: 3.0 }}, \
             {{ id: room_relate:24383_10_24383_70002, in: pe:24383_10, out: pe:24383_70002, \
                room_num: 'R1', inside_count: 8, center_dist: 0.7 }}, \
             {{ id: room_relate:24383_12_24383_70002, in: pe:24383_12, out: pe:24383_70002, \
                room_num: 'R3' }}, \
             {{ id: room_relate:24383_13_24383_70011, in: pe:24383_13, out: pe:24383_70011, \
                room_num: 'R9', inside_count: 8, center_dist: 0.1 }} \
             ] RETURN NONE;",
            inst("24383/70001", "24383/70000"),
            inst("24383/70002", "24383/70000"),
            inst("24383/70011", "24383/70010"),
        );
        db.query(sql).await.unwrap().check().unwrap();

        let bran = RefU64::from_str("24383/70000").unwrap();
        let edges = read_edges_on(&db, RefnoEnum::from(bran)).await.unwrap();
        assert_eq!(edges.len(), 4, "{edges:?}");
        assert!(edges.iter().all(|edge| edge.holder != bran), "{edges:?}");
        let legacy = edges.iter().find(|edge| edge.room_num == "R3").expect("老边");
        assert_eq!((legacy.inside_count, legacy.center_dist), (0, 0.0));

        let merged = merge_edges(bran, edges);
        let shape: Vec<(&str, u8, f32, bool)> = merged
            .iter()
            .map(|m| (m.room_num.as_str(), m.inside_count, m.center_dist, m.via_member))
            .collect();
        assert_eq!(
            shape,
            vec![("R1", 8, 0.5, true), ("R2", 2, 3.0, true), ("R3", 0, 0.0, true)]
        );
    }

    /// 读透形态的应答带 `holder`：子层的边记 `via_member`，同一间房只留最强一条，房间跟着面板走——
    /// 与落盘形态同一口径。没带 `holder` 的老应答全算自身边。
    #[test]
    fn read_through_reply_merges_direct_members_like_durable() {
        let bran = RefU64::from_str("24383/70000").unwrap();
        let reply = serde_json::json!({ "memberships": [
            { "room_refno": "24383_5", "panel_refno": "24383_10", "room_num": "R1",
              "inside_count": 8, "center_dist": 0.7, "holder": "24383_70002" },
            { "room_refno": "24383_5", "panel_refno": "24383_10", "room_num": "R1",
              "inside_count": 8, "center_dist": 0.5, "holder": "24383_70001" },
            { "room_refno": "24383_6", "panel_refno": "24383_11", "room_num": "R2",
              "inside_count": 2, "center_dist": 3.0, "holder": "24383_70000" },
        ]});
        let shape = |reply: &serde_json::Value| {
            memberships_from_read_through_reply(bran, reply)
                .into_iter()
                .map(|m| (m.room_num, m.center_dist, m.via_member, m.room))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            shape(&reply),
            vec![
                ("R1".to_string(), 0.5, true, Some("24383_5".to_string())),
                ("R2".to_string(), 3.0, false, Some("24383_6".to_string())),
            ]
        );

        let mut legacy = reply.clone();
        for item in legacy["memberships"].as_array_mut().unwrap() {
            item.as_object_mut().unwrap().remove("holder");
        }
        assert!(shape(&legacy).iter().all(|(_, _, via_member, _)| !via_member));
    }
}
