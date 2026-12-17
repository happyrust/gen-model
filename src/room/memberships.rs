use serde::Deserialize;

/// `e3d.room.lookup` 读到的一条归属边。
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub(crate) struct RoomMembershipEdge {
    pub(crate) panel: String,
    pub(crate) room_num: String,
    pub(crate) inside_count: Option<u8>,
    pub(crate) center_dist: Option<f32>,
    pub(crate) relation: Option<String>,
    pub(crate) overlap_fraction: Option<f64>,
}

impl RoomMembershipEdge {
    fn strength(&self) -> super::strength::RoomStrength {
        super::strength::RoomStrength {
            inside_count: self.inside_count,
            center_dist: self.center_dist,
            overlap_fraction: self.overlap_fraction,
        }
    }

    pub(crate) fn compare(&self, other: &Self) -> std::cmp::Ordering {
        self.strength()
            .strongest_first(other.strength())
            .then_with(|| self.room_num.cmp(&other.room_num))
    }
}

/// 一个构件挂在哪些面板上：直接读 `room_relate` 边（ADR-073 D1 / D4）。
/// 房间归属由生成路径逐根写成 `panel -> room_relate -> element` 边、与该根的模型行同事务落库，
/// 库上没有别的房间结果形态——结果目录 / 分片工件与旧结果表随房间流程退役，结果版本那一格
/// 随第三枚水位退（D2）。排序为主房间口径：`overlap_fraction` 降序（缺的排最后）→ `inside_count` 降序 →
/// `center_dist` 升序 → `room_num` 升序（ADR-010 §5 前加体积比例一键），多归属时首条即主房间。
/// 边按**边目标**读（`$pe<-room_relate`，计划 `Iterate Edges`；与 `fn::room_relate_of` 同一写法，GitHub #66）：
/// 此前按 `out = $pe` 过滤 `room_relate` 表，`out` 够不着 `unique_room_relate (in, out)` 的前缀，整表扫，夹具 15.7 万条边上
/// 点查一个构件 694 ms，边目标 0.4 ms。边目标不依赖 `pe` 属性行（图键挂在顶点 id 下，`RELATE` / `INSERT RELATION` 写边时就有），
/// 读透形态没有 `pe` 行也读得到；它依赖边是按关系写的——本仓两条写路（`room_model` 整间 / 逐根）都是 `INSERT RELATION`，
pub(crate) async fn read_room_memberships(
    db: &surrealdb::Surreal<surrealdb::engine::any::Any>,
    member: &str,
) -> anyhow::Result<Vec<RoomMembershipEdge>> {
    let mut response = db
        .query(
            "LET $pe = type::thing('pe', $member);
            SELECT record::id(in) AS panel, room_num, inside_count, center_dist, relation, overlap_fraction
             FROM $pe<-room_relate WHERE out.deleted != true;",
        )
        .bind(("member", member.to_owned()))
        .await?
        .check()?;
    let mut rows: Vec<RoomMembershipEdge> = response.take(1)?;
    rows.sort_by(|a, b| a.compare(b).then_with(|| a.panel.cmp(&b.panel)));
    Ok(rows)
}
