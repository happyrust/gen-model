//! 房间/区域语义原语（GitHub #177）：`room_no`、房间块、`:Firezone`、区域 SITE 发现。
//! 数据全部接房间子系统现成产物，不新造判定：
//! - **房间块**:`RoomPanelMap`（命名校验过的房间→面板）+ `GLOBAL_AABB_TREE` 里 PANE
//!   条目的世界盒并集。面板不在树里（没几何）的计入 `missing_panels`，与
//! - **物项→房间**:`ElementRoomHistory`（`room_relate` 持久化边——归属是房间子系统
//!   重算出来的事实，这里只读不判）；几何候选另走 [`RoomSemantics::candidate_rooms`]，
//!   后续 `YKSX`/`ZD_FLUID`/`INSU`/`TEMP`/`press`/`FUNCTION`/`NPHSasr` 全走它）;
//! - **区域 SITE 发现**:`DirectTreeService::search_names` + noun 过滤——`PATH` 通道、
//! 入口 `GET /api/v1/rule-check/rooms`（块表 / `?refno=` 物项视图）。

use std::collections::{BTreeSet, HashMap, HashSet};

use aios_core::room::room::GLOBAL_AABB_TREE;
use aios_core::{RefU64, RefnoEnum};
use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::math::Point;
use serde::Serialize;

use crate::types::{AabbJson, ElementAttributes, RoomPanelMap};

/// 全量枚举条目用的世界探针（与 rule_check 引擎同一个口径）。
const WORLD_EXTENT: f32 = 1.0e9;

/// 一间房的块：面板集合 + 面板世界盒的并集。
#[derive(Debug, Clone)]
pub struct RoomBlock {
    /// 房间号（命名校验过的房间 NAME 段）。
    pub room_num: String,
    /// 房间元素 refno（FRMW 下的房间对象）。
    pub room: RefnoEnum,
    pub panels: Vec<RefnoEnum>,
    /// 面板世界盒并集；一块面板都没进树时为 `None`。
    pub aabb: Option<Aabb>,
    /// 在册但树上取不到世界盒的面板数（无几何/树旧）——如实登记，不当成房小。
    pub missing_panels: usize,
}

impl RoomBlock {
    /// A partial union remains useful for inspection, never for a room verdict.
    pub(crate) fn evaluation_bounds(&self) -> Option<Aabb> {
        self.aabb.filter(|_| self.missing_panels == 0)
    }

    pub(crate) fn record_gap(&self, coverage: &mut crate::coverage::Coverage) {
        let code = if self.aabb.is_none() { "missing_room_bounds" } else { "missing_room_panels" };
        if coverage.unit == "room" {
            coverage.miss(code, 1);
        } else {
            // A missing room is not a known number of unchecked trays.
            coverage.reason(code, 1);
        }
        coverage.unchecked_rooms.push(self.room_num.clone());
    }
}

/// 房间语义视图：块表 + 面板反查。物项→房间走持久化边、不在这层判。
#[derive(Debug, Default)]
pub struct RoomSemantics {
    pub blocks: Vec<RoomBlock>,
    /// panel refno（RefnoEnum）→ room_num。
    panel_room: HashMap<RefnoEnum, String>,
    pub warnings: Vec<String>,
}

impl RoomSemantics {
    /// 从 `RoomPanelMap` + 面板 AABB 表拼块表。`panel_boxes` 键是树 refno（`RefU64`）。
    pub fn build(map: &RoomPanelMap, panel_boxes: &HashMap<RefU64, Aabb>) -> Self {
        let mut panel_room = HashMap::new();
        let mut blocks = Vec::with_capacity(map.rooms.len());
        for room in &map.rooms {
            let mut merged: Option<Aabb> = None;
            let mut missing = 0usize;
            for &panel in &room.panels {
                panel_room.insert(panel, room.room_num.clone());
                match panel_boxes.get(&panel.refno()) {
                    Some(aabb) => {
                        merged = Some(match merged {
                            Some(mut acc) => {
                                acc.merge(aabb);
                                acc
                            }
                            None => *aabb,
                        });
                    }
                    None => missing += 1,
                }
            }
            blocks.push(RoomBlock {
                room_num: room.room_num.clone(),
                room: room.room,
                panels: room.panels.clone(),
                aabb: merged,
                missing_panels: missing,
            });
        }
        blocks.sort_by(|a, b| a.room_num.cmp(&b.room_num));
        Self { blocks, panel_room, warnings: Vec::new(), }
    }

    /// 一块面板所属房间号；不在册为 `None`（命名不合规房间的面板、游离 PANE）。
    pub fn room_num_of(&self, panel: RefnoEnum) -> Option<&str> { self.panel_room.get(&panel).map(String::as_str) }

    /// 与物项包围盒相交的房间块（**几何候选**，不是归属——过境件同样相交）。
    pub fn candidate_rooms(&self, aabb: &Aabb) -> Vec<&RoomBlock> {
        self.blocks
            .iter()
            .filter(|b| b.aabb.is_some_and(|ba| ba.intersects(aabb)))
            .collect()
    }

    /// 某房块内的树条目（几何相交口径）：`entries` 传规则侧已捞好的树快照，
    pub fn items_in<'a, I>(&self, room_num: &str, entries: I) -> Vec<Item>
    where
        I: Iterator<Item = &'a Item>,
    {
        let Some(block) = self.blocks.iter().find(|b| b.room_num == room_num) else {
            return Vec::new();
        };
        let Some(ba) = block.aabb else {
            return Vec::new();
        };
        entries
            .filter(|e| e.aabb.intersects(&ba))
            .cloned()
            .collect()
    }
}

/// 树快照里的一条物项（与 `rule_check::Item` 同形，独立定义免得两模块互锁）。
#[derive(Debug, Clone)]
pub struct Item {
    pub refno: RefU64,
    pub noun: String,
    pub aabb: Aabb,
}

/// 使用显式注入的 [`RuleCheckHost`] 全量建视图。
pub async fn load_with_host(host: &dyn crate::host::RuleCheckHost) -> anyhow::Result<RoomSemantics> {
    let map = host.load_room_panel_map().await?;
    let panel_set: HashSet<RefU64> = map.all_panels.iter().map(|p| p.refno()).collect();
    let mut panel_boxes: HashMap<RefU64, Aabb> = HashMap::new();
    {
        let tree = GLOBAL_AABB_TREE.read().await;
        let probe = Aabb::new(
            Point::new(-WORLD_EXTENT, -WORLD_EXTENT, -WORLD_EXTENT),
            Point::new(WORLD_EXTENT, WORLD_EXTENT, WORLD_EXTENT),
        );
        for entry in tree.locate_intersecting_bounds(&probe) {
            if !panel_set.contains(&entry.refno) {
                continue;
            }
            panel_boxes
                .entry(entry.refno)
                .and_modify(|acc: &mut Aabb| acc.merge(&entry.aabb))
                .or_insert(entry.aabb);
        }
    }
    Ok(RoomSemantics::build(&map, &panel_boxes))
}

/// 全量建视图：`load_room_panel_map` + 全局树里在册面板的世界盒（同 refno 多条并入）。
/// 房间子系统未启用（无 project 特性）或树未就绪：错误原样上抛，由上层决定重试。
pub async fn load() -> anyhow::Result<RoomSemantics> {
    load_with_host(crate::host::host().as_ref()).await
}

/// 使用显式注入的 [`RuleCheckHost`] 查询物项房间归属。
pub async fn rooms_of_with_host(
    host: &dyn crate::host::RuleCheckHost,
    elements: &[RefU64],
) -> anyhow::Result<HashMap<RefU64, BTreeSet<String>>> {
    host.load_element_rooms(elements).await
}

/// 一批物项的持久化房间归属：element → `room_num` 有序集。
/// `room_relate` 边没有元素记录 = 元素不进任何房（合法，不是错误）。
pub async fn rooms_of(elements: &[RefU64]) -> anyhow::Result<HashMap<RefU64, BTreeSet<String>>> {
    rooms_of_with_host(crate::host::host().as_ref(), elements).await
}

/// 物项的树快照条目：全局树全扫一遍后按 `refno` 过滤（rstar 无 refno 索引，
pub async fn element_items(refno: RefU64) -> Vec<Item> {
    let tree = GLOBAL_AABB_TREE.read().await;
    let probe = Aabb::new(
        Point::new(-WORLD_EXTENT, -WORLD_EXTENT, -WORLD_EXTENT),
        Point::new(WORLD_EXTENT, WORLD_EXTENT, WORLD_EXTENT),
    );
    tree.locate_intersecting_bounds(&probe)
        .filter(|e| e.refno == refno)
        .map(|e| Item {
            refno: e.refno,
            noun: e.noun.clone(),
            aabb: e.aabb,
        })
        .collect()
}

/// 物项的世界盒：树快照里同 refno 条目并集（一条都没有 → `None`）。
/// 房间候选/相交判定的几何输入；不在树里的元素如实 `None`。
pub fn element_aabb(refno: RefU64, entries: &[Item]) -> Option<Aabb> {
    entries
        .iter()
        .filter(|e| e.refno == refno)
        .fold(None, |acc, e| {
            Some(match acc {
                Some(mut a) => {
                    a.merge(&e.aabb);
                    a
                }
                None => e.aabb,
            })
        })
}

/// 解析后的 `:Firezone` 防火分区信息（GitHub #177：末位字母为安全序列）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FirezoneInfo {
    /// 规范化后的防火分区原文（去首尾空白）。
    pub code: String,
    /// 末位 ASCII 字母大写（如 `FZ-01A` → `Some('A')`；非字母结尾为 `None`）。
    pub safety_train: Option<char>,
}

/// 解析 `:Firezone` 编号并提取末位安全序列字母（空串返回 `None`）。
pub fn parse_firezone(raw: &str) -> Option<FirezoneInfo> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let safety_train = trimmed
        .chars()
        .last()
        .filter(|c| c.is_ascii_alphabetic())
        .map(|c| c.to_ascii_uppercase());
    Some(FirezoneInfo { code: trimmed.to_string(), safety_train, })
}

/// 物项的 `:Firezone` 原文（通用属性口的一个特例；别的 UDA 直接调 `attr_string_of`）。
pub fn firezone_of(attrs: &dyn ElementAttributes, refno: RefU64) -> Option<String> {
    attrs.attr_string_of(refno, ":Firezone")
}

/// 按名找 SITE 容器（`PATH` 通道、预留空间区域的原语）：`search_names` 命中里 noun==SITE 的。
/// 返回 `(refno, name)`；服务侧 `search_names` 是全名表扫描，调用方按需用、别放热循环。
pub fn filter_site_hits<F>(hits: Vec<(String, RefU64)>, mut noun_of: F) -> Vec<(RefU64, String)>
where
    F: FnMut(RefU64) -> Option<String>,
{
    hits.into_iter()
        .filter_map(|(name, refno)| {
            (noun_of(refno).as_deref() == Some("SITE")).then_some((refno, name))
        })
        .collect()
}

// 自检视图 JSON（`/api/v1/rule-check/rooms`）

#[derive(Debug, Serialize)]
pub struct RoomBlockJson {
    pub room_num: String,
    /// `a_b`
    pub room: String,
    pub panel_count: usize,
    /// 在册但树上无盒的面板数。
    pub missing_panels: usize,
    pub aabb: Option<AabbJson>,
}

#[derive(Debug, Serialize)]
pub struct RoomsJson {
    pub room_count: usize,
    pub rooms: Vec<RoomBlockJson>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct RoomsResponse {
    /// 房间块表（`?refno=` 也给——上下文一并返回）。
    pub rooms: RoomsJson,
    /// `?refno=<a_b>` 时的物项视图。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub element: Option<ElementRoomJson>,
}

#[derive(Debug, Serialize)]
pub struct ElementRoomJson {
    /// `a_b`
    pub refno: String,
    /// 物项世界盒（树里取不到为 `None`）。
    pub aabb: Option<AabbJson>,
    /// 持久化归属（`room_relate` 边）的 room_num 集。
    pub rooms: Vec<String>,
    /// 几何相交的房间号（含归属的；超集口径）。
    pub candidate_rooms: Vec<String>,
    /// `:Firezone` 原文。
    pub firezone: Option<String>,
    /// 从 `:Firezone` 末位字母提取的安全序列（如 `FZ-01A` → `Some('A')`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub firezone_safety_train: Option<char>,
    pub warnings: Vec<String>,
}

impl RoomSemantics {
    pub fn rooms_json(&self) -> RoomsJson {
        RoomsJson {
            room_count: self.blocks.len(),
            rooms: self
                .blocks
                .iter()
                .map(|b| RoomBlockJson {
                    room_num: b.room_num.clone(),
                    room: b.room.refno().to_pdms_str(),
                    panel_count: b.panels.len(),
                    missing_panels: b.missing_panels,
                    aabb: b.aabb.as_ref().map(Into::into),
                })
                .collect(),
            warnings: self.warnings.clone(),
        }
    }
}

// 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{RoomPanelMap, RoomPanels};
    use parry3d::bounding_volume::Aabb;

    fn panel_map(pairs: &[(&str, RefnoEnum, &[u64])]) -> RoomPanelMap {
        let mut map = RoomPanelMap::default();
        for (num, room, panels) in pairs {
            map.rooms.push(RoomPanels {
                room: *room,
                room_num: num.to_string(),
                panels: panels.iter().map(|&p| RefnoEnum::from(RefU64(p))).collect(),
            });
            map.all_panels
                .extend(panels.iter().map(|&p| RefnoEnum::from(RefU64(p))));
        }
        map
    }

    fn boxes(pairs: &[(u64, [f32; 6])]) -> HashMap<RefU64, Aabb> {
        pairs
            .iter()
            .map(|&(r, b)| {
                (RefU64(r), Aabb::new(Point::new(b[0], b[1], b[2]), Point::new(b[3], b[4], b[5])))
            })
            .collect()
    }

    #[test]
    fn build_merges_panel_boxes_and_counts_missing() {
        let map = panel_map(&[("R-101", RefnoEnum::from(RefU64(9)), &[11, 12, 13])]);
        let pboxes = boxes(&[(11, [0.0, 0.0, 0.0, 10.0, 10.0, 10.0]), (12, [10.0, 0.0, 0.0, 20.0, 10.0, 10.0]),]);
        let sem = RoomSemantics::build(&map, &pboxes);
        assert_eq!(sem.blocks.len(), 1);
        let block = &sem.blocks[0];
        assert_eq!(block.missing_panels, 1);
        let aabb = block.aabb.unwrap();
        assert_eq!(aabb.mins.x, 0.0);
        assert_eq!(aabb.maxs.x, 20.0);
        assert_eq!(sem.room_num_of(RefnoEnum::from(RefU64(11))), Some("R-101"));
        assert_eq!(sem.room_num_of(RefnoEnum::from(RefU64(99))), None);
    }

    #[test]
    fn candidate_rooms_are_geometric_not_membership() {
        let map = panel_map(&[("R-1", RefnoEnum::from(RefU64(1)), &[101]), ("R-2", RefnoEnum::from(RefU64(2)), &[102]),]);
        let pboxes = boxes(&[(101, [0.0, 0.0, 0.0, 10.0, 10.0, 10.0]), (102, [20.0, 0.0, 0.0, 30.0, 10.0, 10.0]),]);
        let sem = RoomSemantics::build(&map, &pboxes);
        let crossing = Aabb::new(Point::new(5.0, 5.0, 5.0), Point::new(25.0, 6.0, 6.0));
        let hits: Vec<&str> = sem
            .candidate_rooms(&crossing)
            .iter()
            .map(|b| b.room_num.as_str())
            .collect();
        assert_eq!(hits, ["R-1", "R-2"]);
        let outside = Aabb::new(Point::new(50.0, 0.0, 0.0), Point::new(60.0, 1.0, 1.0));
        assert!(sem.candidate_rooms(&outside).is_empty());
    }

    #[test]
    fn items_in_room_filters_by_block_intersection() {
        let map = panel_map(&[("R-1", RefnoEnum::from(RefU64(1)), &[101])]);
        let pboxes = boxes(&[(101, [0.0, 0.0, 0.0, 10.0, 10.0, 10.0])]);
        let sem = RoomSemantics::build(&map, &pboxes);
        let entries = vec![
            Item {
                refno: RefU64(1),
                noun: "TUBE".into(),
                aabb: Aabb::new(Point::new(5.0, 5.0, 5.0), Point::new(6.0, 6.0, 6.0)),
            },
            Item {
                refno: RefU64(2),
                noun: "TUBE".into(),
                aabb: Aabb::new(Point::new(50.0, 0.0, 0.0), Point::new(60.0, 1.0, 1.0)),
            },
        ];
        let inside = sem.items_in("R-1", entries.iter());
        assert_eq!(inside.len(), 1);
        assert_eq!(inside[0].refno, RefU64(1));
        assert!(sem.items_in("R-none", entries.iter()).is_empty());
    }

    #[test]
    fn element_aabb_unions_same_refno() {
        let entries = vec![
            Item {
                refno: RefU64(1),
                noun: "PANE".into(),
                aabb: Aabb::new(Point::new(0.0, 0.0, 0.0), Point::new(10.0, 1.0, 1.0)),
            },
            Item {
                refno: RefU64(1),
                noun: "PANE".into(),
                aabb: Aabb::new(Point::new(0.0, 5.0, 0.0), Point::new(10.0, 6.0, 1.0)),
            },
        ];
        let aabb = element_aabb(RefU64(1), &entries).unwrap();
        assert_eq!(aabb.maxs.y, 6.0);
        assert!(element_aabb(RefU64(9), &entries).is_none());
    }

    #[test]
    fn parse_firezone_extracts_trailing_safety_train_letter() {
        assert_eq!(
            parse_firezone(" FZ-102a "),
            Some(FirezoneInfo { code: "FZ-102a".to_string(), safety_train: Some('A'), })
        );
        assert_eq!(
            parse_firezone("FZ-102B"),
            Some(FirezoneInfo { code: "FZ-102B".to_string(), safety_train: Some('B'), })
        );
        assert_eq!(
            parse_firezone("FZ-102"),
            Some(FirezoneInfo { code: "FZ-102".to_string(), safety_train: None, })
        );
        assert_eq!(parse_firezone("   "), None);
    }

    #[tokio::test]
    async fn load_and_rooms_of_work_through_injected_host_without_global_registration() {
        use crate::host::test_support::InMemoryRuleCheckHost;
        use crate::types::RoomPanels;

        let panel = RefnoEnum::from(RefU64(100));
        let elem = RefU64(200);
        let host = InMemoryRuleCheckHost {
            room_panel_map: RoomPanelMap {
                rooms: vec![RoomPanels {
                    room: RefnoEnum::from(RefU64(10)),
                    room_num: "R-101".to_string(),
                    panels: vec![panel],
                }],
                all_panels: HashSet::from([panel]),
            },
            element_rooms: HashMap::from([(elem, BTreeSet::from(["R-101".to_string()]))]),
            ..Default::default()
        };

        let sem = load_with_host(&host).await.unwrap();
        assert_eq!(sem.blocks.len(), 1);
        assert_eq!(sem.blocks[0].room_num, "R-101");

        let rooms = rooms_of_with_host(&host, &[elem, RefU64(999)]).await.unwrap();
        assert_eq!(rooms[&elem], BTreeSet::from(["R-101".to_string()]));
        assert!(rooms[&RefU64(999)].is_empty());
    }
}
