use aios_core::accel_tree::acceleration_tree::RStarBoundingBox;
use aios_core::room::room::GLOBAL_AABB_TREE;
use aios_core::{RefU64, RefnoEnum, gen_bytes_hash, get_inst_relate_keys};
use bevy_transform::prelude::Transform;
use dashmap::DashMap;
use parry3d::bounding_volume::{Aabb, BoundingVolume};
use parry3d::math::Point;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use surrealdb::sql::Thing;

use crate::fast_model::utils;
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct QueryAabbParam {
    pub id: Thing,
    pub refno: RefnoEnum,
    pub noun: String,
    pub geo_aabbs: Vec<GeoAabbTrans>,
    #[serde(deserialize_with = "deserialize_transform_flexible")]
    pub world_trans: Transform,
    /// 更新前已存在的包围盒。`rstar` 的 `remove` 按整值相等匹配，拿新值删不掉旧条目，
    #[serde(default, deserialize_with = "deserialize_optional_aabb_flexible")]
    pub old_aabb: Option<Aabb>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) struct GeoAabbTrans {
    #[serde(deserialize_with = "deserialize_transform_flexible")]
    pub trans: Transform,
    #[serde(deserialize_with = "deserialize_aabb_flexible")]
    pub aabb: Aabb,
    /// `PrimLoft` 圆弧扫掠角（弧度）。直线扫掠 / 非 loft 为 none，走盒子 8 角变换。
    #[serde(default, deserialize_with = "deserialize_optional_f32_flexible")]
    pub revolve_sweep: Option<f32>,
    /// 直线扫掠时 Surreal 把缺失的 `SpineArc.clock_wise` 填成 null，不能当 `bool`。
    #[serde(default, deserialize_with = "deserialize_optional_bool")]
    pub revolve_cw: bool,
}

/// SurrealDB preserves the numeric kind of stored array members. Geometry
/// records written with an integral coordinate therefore come back as `i64`,
/// finite JSON/Surreal numeric representation at this database boundary and
#[derive(Debug, Clone, Copy)]
struct FlexibleF32(f32);

impl<'de> serde::Deserialize<'de> for FlexibleF32 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;

        impl serde::de::Visitor<'_> for Visitor {
            type Value = FlexibleF32;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an integer or floating-point coordinate")
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(FlexibleF32(value as f32))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(FlexibleF32(value as f32))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(FlexibleF32(value as f32))
            }

            fn visit_f32<E>(self, value: f32) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                Ok(FlexibleF32(value))
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

#[derive(serde::Deserialize)]
struct AabbWire {
    mins: [FlexibleF32; 3],
    maxs: [FlexibleF32; 3],
}

impl AabbWire {
    fn into_aabb(self) -> Aabb {
        let [min_x, min_y, min_z] = self.mins;
        let [max_x, max_y, max_z] = self.maxs;
        Aabb::new(
            Point::new(min_x.0, min_y.0, min_z.0),
            Point::new(max_x.0, max_y.0, max_z.0),
        )
    }
}

#[derive(serde::Deserialize)]
struct TransformWire {
    translation: [FlexibleF32; 3],
    rotation: [FlexibleF32; 4],
    scale: [FlexibleF32; 3],
}

impl TransformWire {
    fn into_transform(self) -> Transform {
        let [tx, ty, tz] = self.translation;
        let [rx, ry, rz, rw] = self.rotation;
        let [sx, sy, sz] = self.scale;
        Transform {
            translation: glam::Vec3::new(tx.0, ty.0, tz.0),
            rotation: glam::Quat::from_array([rx.0, ry.0, rz.0, rw.0]),
            scale: glam::Vec3::new(sx.0, sy.0, sz.0),
        }
    }
}

pub(crate) fn deserialize_aabb_flexible<'de, D>(deserializer: D) -> Result<Aabb, D::Error>
where
    D: serde::Deserializer<'de>,
{
    <AabbWire as serde::Deserialize>::deserialize(deserializer).map(AabbWire::into_aabb)
}

fn deserialize_optional_aabb_flexible<'de, D>(deserializer: D) -> Result<Option<Aabb>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    <Option<AabbWire> as serde::Deserialize>::deserialize(deserializer)
        .map(|value| value.map(AabbWire::into_aabb))
}

fn deserialize_optional_f32_flexible<'de, D>(deserializer: D) -> Result<Option<f32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    <Option<FlexibleF32> as serde::Deserialize>::deserialize(deserializer)
        .map(|value| value.map(|v| v.0))
}

fn deserialize_optional_bool<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(<Option<bool> as serde::Deserialize>::deserialize(deserializer)?.unwrap_or(false))
}

pub(crate) fn deserialize_transform_flexible<'de, D>(deserializer: D) -> Result<Transform, D::Error>
where
    D: serde::Deserializer<'de>,
{
    <TransformWire as serde::Deserialize>::deserialize(deserializer)
        .map(TransformWire::into_transform)
}

/// 一个元素的包围盒确实变了。
/// `noun` 决定它进哪条房间分支（ADR-010 §2）：PANE 自己一动，整间房的成员全变，
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AabbChange {
    pub refno: RefnoEnum,
    pub noun: String,
}

/// Return explicit targets that currently have a usable AABB.
/// A post-regeneration action cannot use `GLOBAL_AABB_TREE` as its old baseline:
pub async fn existing_geometric_aabb_changes(
    refnos: &[RefnoEnum],
) -> anyhow::Result<Vec<AabbChange>> {
    #[derive(serde::Deserialize)]
    struct Row {
        refno: RefnoEnum,
        noun: String,
    }

    let mut changes = Vec::new();
    for chunk in refnos.chunks(100) {
        if chunk.is_empty() {
            continue;
        }
        let keys = get_inst_relate_keys(chunk);
        let mut response = crate::data_interface::staging::active_data_db()
            .query(format!(
                "SELECT in AS refno, in.noun AS noun FROM {keys} WHERE aabb.d != NONE;"
            ))
            .await?
            .check()?;
        changes.extend(
            response
                .take::<Vec<Row>>(0)?
                .into_iter()
                .map(|row| AabbChange {
                    refno: row.refno,
                    noun: row.noun,
                }),
        );
    }
    changes.sort_by_key(|change| change.refno);
    changes.dedup_by_key(|change| change.refno);
    Ok(changes)
}

///刷新inst_relate 的 aabb
/// 更新实例关联的包围盒数据
/// 以指针值为准——隐含直管段（TUBI/BOXI）的 aabb 由生成层在插入时算好，geo 侧的
pub async fn update_inst_relate_aabbs_by_refnos(
    refnos: &[RefnoEnum],
    replace_exist: bool,
) -> anyhow::Result<Vec<AabbChange>> {
    update_inst_relate_aabbs_by_refnos_mode(refnos, replace_exist, false).await
}

/// 定向增量刷新入口。
/// 那个事务——全量生成本来就以 `build_room_relations` 的整体重建收尾，逐元素排房间
/// `GLOBAL_AABB_TREE`、锁跨 [判定 → 事务 → 同步]）不因入口而异。暂存路径一律不提前
pub async fn update_inst_relate_aabbs_by_refnos_incremental(
    refnos: &[RefnoEnum],
    replace_exist: bool,
) -> anyhow::Result<Vec<AabbChange>> {
    update_inst_relate_aabbs_by_refnos_mode(refnos, replace_exist, true).await
}

/// 根生成成功后，把被改判的原始位姿目标（BRAN/HANG 里的位姿目标，规划器判成整根重算、
/// 而根生成器的最终 AABB 刷新集又漏掉了它们）送回统一 AABB 变更链（`PostRegenAabb`）。
pub async fn refresh_post_regen_aabbs(refnos: &[RefnoEnum]) -> anyhow::Result<usize> {
    if refnos.is_empty() {
        return Ok(0);
    }
    update_inst_relate_aabbs_by_refnos_incremental(refnos, true).await?;
    let changes = existing_geometric_aabb_changes(refnos).await?;
    Ok(changes.len())
}

static STALE_LOOKUP_MICROS: AtomicU64 = AtomicU64::new(0);
static STALE_LOOKUP_CALLS: AtomicU64 = AtomicU64::new(0);
static STALE_LOOKUP_MAX_TREE: AtomicU64 = AtomicU64::new(0);

fn note_stale_lookup(elapsed: std::time::Duration, tree_entries: usize) {
    STALE_LOOKUP_MICROS.fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed);
    STALE_LOOKUP_CALLS.fetch_add(1, Ordering::Relaxed);
    STALE_LOOKUP_MAX_TREE.fetch_max(tree_entries as u64, Ordering::Relaxed);
}

async fn update_inst_relate_aabbs_by_refnos_mode(
    refnos: &[RefnoEnum],
    replace_exist: bool,
    durable_room_trigger: bool,
) -> anyhow::Result<Vec<AabbChange>> {
    const CHUNK: usize = 100;
    let mut changes = Vec::new();
    for chunk in refnos.chunks(CHUNK) {
        if chunk.is_empty() {
            continue;
        }
        // The durable direct path must serialize before it reads the geometry /
        // transform inputs. Taking the lock only after `new_boxes` was computed
        // allowed two refreshes of the same refno to calculate A then B, acquire
        // the lock in reverse order, and publish stale A last. The plain direct
        // path takes the same locks further down, once the expensive input read
        // is behind it.
        // 锁序（一致性闭环方案 D6）：SPATIAL_STATE_SERIAL → GLOBAL_AABB_TREE。
        let mut _direct_serial = None;
        let mut direct_tree = None;
        if durable_room_trigger {
            _direct_serial = Some(crate::fast_model::spatial_state::lock_spatial_serial().await);
            direct_tree = Some(GLOBAL_AABB_TREE.write().await);
        }
        let mut rstar_objs = Vec::new();
        let inst_keys = get_inst_relate_keys(chunk);
        let mut sql = format!(
            r#"select id, in as refno, world_trans.d as world_trans, in.noun as noun, aabb.d as old_aabb,
            (select out.aabb.d as aabb, (transform ?? trans.d) as trans,
             out.param.PrimLoft.path.SpineArc.angle as revolve_sweep,
             out.param.PrimLoft.path.SpineArc.clock_wise as revolve_cw
             from out->geo_relate where out.aabb.d != none and (transform ?? trans.d) != none)
            as geo_aabbs from {inst_keys} where world_trans.d != none"#,
        );
        //替换所有的aabb
        if !replace_exist {
            sql.push_str(" and aabb=none");
        }
        // 失败即中止，整批上抛（与 persist_latest_main_data 同一纪律）：本函数所有写入
        // 失败静默 continue——传输抖动直接 panic（同款 panic 在生产日志有实证，os error
        // 10054），坏一块就无声丢掉 100 个元素的包围盒与房间触发。
        let db = crate::data_interface::staging::active_data_db();
        let mut response = db
            .query(sql)
            .await
            .map_err(|e| anyhow::anyhow!("查询 inst_relate 包围盒输入失败: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("查询 inst_relate 包围盒输入语句失败: {e}"))?;
        let result: Vec<QueryAabbParam> = response
            .take(0)
            .map_err(|e| anyhow::anyhow!("解析 inst_relate 包围盒输入失败: {e}"))?;
        let chunk_aabbs: DashMap<String, Aabb> = DashMap::new();
        let mut update_sql = String::new();
        // 本块每行的「当前真值」，树同步与变更判定共用。
        let mut new_boxes: Vec<(RefnoEnum, String, Aabb)> = Vec::new();
        for r in result {
            let mut computed = Aabb::new_invalid();
            for g in r.geo_aabbs {
                let t = r.world_trans * g.trans;
                let tmp_aabb = if let Some(sweep) = g.revolve_sweep.filter(|s| s.abs() > 1e-6) {
                    crate::fast_model::shared::aabb_z_revolve_apply_transform(
                        &g.aabb,
                        &t,
                        sweep,
                        g.revolve_cw,
                    )
                } else {
                    crate::fast_model::shared::aabb_apply_transform(&g.aabb, &t)
                };
                computed.merge(&tmp_aabb);
            }
            let magnitude = computed.extents().magnitude();
            let new_box = if magnitude.is_nan() || magnitude.is_infinite() {
                // geo 侧重算不出。有既有指针的（隐含直管段这类插入时写死 aabb 的行）
                match r.old_aabb {
                    Some(existing) => existing,
                    None => {
                        #[cfg(feature = "debug_model")]
                        dbg!("Found nan aabb");
                        continue;
                    }
                }
            } else {
                // 只有重算出来的值需要写库；指针回退的那条本来就是库里现值
                let aabb_hash = gen_bytes_hash::<_, 64>(&computed).to_string();
                let aabb_json = serde_json::to_string(&computed)
                    .map_err(|e| anyhow::anyhow!("序列化 Aabb 失败: {e}"))?;
                chunk_aabbs.entry(aabb_hash.clone()).or_insert(computed);
                update_sql.push_str(&format!(
                    "update {} set aabb = aabb:⟨{}⟩, aabb_d = {};",
                    r.refno.to_inst_relate_key(),
                    aabb_hash,
                    aabb_json,
                ));
                computed
            };
            rstar_objs.push(RStarBoundingBox::new(new_box, r.refno, r.noun.clone()));
            new_boxes.push((r.refno, r.noun, new_box));
        }
        // 变更必须在任何指针写入、内存树推进之前按旧树判定。直写事务若随后失败，
        let target_refnos = new_boxes
            .iter()
            .map(|(refno, _, _)| refno.refno())
            .collect::<HashSet<_>>();
        // 普通直写分支在这里补上写锁，跨度是 [变更判定 → 事务 → 树同步]。空闲轮否则
        if direct_tree.is_none() {
            _direct_serial = Some(crate::fast_model::spatial_state::lock_spatial_serial().await);
            direct_tree = Some(GLOBAL_AABB_TREE.write().await);
        }
        let t_stale = std::time::Instant::now();
        let (stale_by_refno, stale_tree_entries) = {
            let tree = direct_tree.as_ref().expect("两条分支到这里都已持有树写锁");
            let mut stale = HashMap::<RefU64, Vec<Aabb>>::new();
            for old in tree.iter().filter(|old| target_refnos.contains(&old.refno)) {
                stale.entry(old.refno).or_default().push(old.aabb);
            }
            (stale, tree.size())
        };
        note_stale_lookup(t_stale.elapsed(), stale_tree_entries);
        let mut aabb_change_count = 0usize;
        let chunk_changes = new_boxes
            .iter()
            .filter_map(|(refno, noun, new_box)| {
                let olds = stale_by_refno
                    .get(&refno.refno())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let aabb_changed = tree_box_changed(olds, new_box);
                aabb_change_count += usize::from(aabb_changed);
                room_target_required(aabb_changed, durable_room_trigger).then(|| AabbChange {
                    refno: *refno,
                    noun: noun.clone(),
                })
            })
            .collect::<Vec<_>>();
        // 定向增量的输入已经是本次真正重写/变换的目标，不是全库候选。房间判定消费
        let same_aabb_geometry = chunk_changes.len().saturating_sub(aabb_change_count);
        if same_aabb_geometry > 0 {
            println!(
                "[房间增量] 本块 {} 个定向几何目标 AABB 未变，仍保守排入房间重算并推进空间 epoch",
                same_aabb_geometry
            );
        }

        // aabb 记录先落库、指针后落库（与 trans 记录同一条 D9 教训，方向不能反）：
        utils::save_aabb_to_surreal(&chunk_aabbs).await?;

        if !chunk_changes.is_empty() {
            // 本块确有包围盒变化或定向几何变化 → 指针写与 epoch bump 必须同事务。
            let mut statements = Vec::with_capacity(2);
            if !update_sql.is_empty() {
                statements.push(update_sql.clone());
            }
            statements.push(crate::fast_model::aabb_tree::render_spatial_epoch_bump());
            let transaction =
                crate::data_interface::increment_pipeline::wrap_in_transaction(&statements)
                    .expect("直写 AABB 事务至少包含 epoch bump");
            crate::surreal_retry::execute_surreal_checked(
                &transaction,
                "update inst_relate aabb pointers with spatial epoch bump",
            )
            .await?;
        } else if !update_sql.is_empty() {
            // 普通（非定向）重刷且盒子逐位相等：库侧「树应有内容」没变，不 bump。
            crate::surreal_retry::execute_model_write(
                &update_sql,
                "update inst_relate aabb pointers",
            )
            .await?;
        }

        // 崩溃窗口 ①（一致性闭环方案 §8）：DB 事务已提交、内存树未同步。epoch 已
        crate::fast_model::spatial_state::failpoint("spatial_direct_after_db_commit");

        // 内存树只在本块 DB 写入全部成功后才动：失败块不留「树新库旧」的半掺状态。
        {
            let tree = direct_tree
                .as_mut()
                .expect("直写分支必须持有写锁直到树同步结束");
            tree.sync_refnos(rstar_objs.clone());
            if !rstar_objs.is_empty() || !stale_by_refno.is_empty() {
                crate::fast_model::aabb_tree::mark_aabb_tree_dirty();
            }
        }
        drop(direct_tree);
        changes.extend(chunk_changes);
    }

    // aabb 一到位，行才够格进 insts_flat 清扫（谓词含 `aabb.d != none`）：置脏，
    crate::fast_model::pdms_inst::mark_insts_flat_dirty();

    Ok(changes)
}

/// 「这个元素的包围盒相对房间系统上一次看到的状态变了吗」的唯一判据（纯函数）。
pub(crate) fn tree_box_changed(old_entries: &[Aabb], new_box: &Aabb) -> bool {
    !(old_entries.len() == 1 && old_entries[0] == *new_box)
}

/// 定向增量已经由工作计划把范围缩到真实重写目标，因此它的几何变化不能再由 AABB
pub(crate) fn room_target_required(aabb_changed: bool, durable_incremental: bool) -> bool {
    aabb_changed || durable_incremental
}

/// `GLOBAL_AABB_TREE` 直写刷新的源码钉。`aabb_tree.rs` 的写点白名单只认「配了源码钉
/// 的文件」——这一组就是本文件的那份钉，随函数体一起从 `mesh_generate.rs` 搬过来
#[cfg(test)]
mod aabb_write_order_tests {
    fn refresh_body() -> &'static str {
        include_str!("aabb_refresh.rs")
            .split_once("async fn update_inst_relate_aabbs_by_refnos_mode(")
            .expect("update_inst_relate_aabbs_by_refnos_mode must exist")
            .1
            .split_once("\npub(crate) fn tree_box_changed(")
            .expect("tree_box_changed must directly follow the refresh body")
            .0
    }

    #[test]
    fn targeted_geometry_remains_a_room_target_when_aabb_is_identical() {
        assert!(super::room_target_required(false, true));
        assert!(super::room_target_required(true, true));
        assert!(super::room_target_required(true, false));
        assert!(
            !super::room_target_required(false, false),
            "普通全量/维护重刷不得按处理集制造全库房间任务"
        );
    }

    /// `aabb:⟨hash⟩` 记录必须先于 `inst_relate.aabb` 指针落库（与 `trans` 记录同一条
    #[test]
    fn aabb_records_persist_before_the_pointers_that_reference_them() {
        let body = refresh_body();
        assert!(
            body.contains("aabb_z_revolve_apply_transform"),
            "SpineArc 世界包围盒必须按环扇取样，不能退回盒子 8 角变换"
        );
        assert!(
            body.contains("SpineArc.angle as revolve_sweep"),
            "AABB 输入查询必须带上 PrimLoft SpineArc 扫掠角"
        );
        let records_at = body
            .find("save_aabb_to_surreal(&chunk_aabbs)")
            .expect("per-chunk aabb record insert missing");
        let pointers_at = body
            .find("update inst_relate aabb pointers")
            .expect("pointer update missing");
        let tree_at = body
            .find("tree.sync_refnos(rstar_objs.clone())")
            .expect("tree update missing");
        assert!(records_at < pointers_at, "aabb 记录必须先于指针落库，否则指针会指向缺位记录");
        assert!(pointers_at < tree_at, "内存树必须在本块 DB 写入全部成功之后才动，失败块不得留下树新库旧的半掺状态");
    }

    #[test]
    fn direct_increment_publishes_pointer_room_trigger_and_epoch_before_tree_sync() {
        let body = refresh_body();
        let classify_at = body
            .find("let chunk_changes =")
            .expect("old-tree change classification missing");
        let lock_at = body
            .find("Some(GLOBAL_AABB_TREE.write().await)")
            .expect("direct tree lock missing");
        let input_at = body
            .find("查询 inst_relate 包围盒输入失败")
            .expect("aabb input query missing");
        let records_at = body
            .find("save_aabb_to_surreal(&chunk_aabbs)")
            .expect("aabb record insert missing");
        let pointer_at = body
            .find("statements.push(update_sql.clone())")
            .expect("pointer statement is not part of the direct transaction");
        for retired in ["render_room_recalc_upserts", "room_upserts"] {
            assert!(!body.contains(retired), "房间重算行不得回到直写事务 `{retired}`: {body}");
        }
        let epoch_at = body
            .find("render_spatial_epoch_bump")
            .expect("spatial epoch bump missing");
        let commit_at = body
            .find("execute_surreal_checked(")
            .expect("direct transaction execution missing");
        let tree_at = body
            .find("tree.sync_refnos(rstar_objs.clone())")
            .expect("tree sync missing");
        assert!(
            lock_at < input_at,
            "直写锁必须先于本块输入查询，禁止提交陈旧快照"
        );
        assert!(classify_at < records_at, "变化判定必须发生在任何持久写之前");
        assert!(records_at < pointer_at, "AABB 内容记录必须先于指针事务");
        assert!(pointer_at < epoch_at, "指针、epoch 顺序漂移");
        assert!(epoch_at < commit_at && commit_at < tree_at, "事务成功之前不得推进内存树");
        assert!(body.contains("wrap_in_transaction(&statements)"));
    }

    /// 门控一旦退回 `durable_room_trigger && ...`，全量生成与 `manual_update_aabbs`
    #[test]
    fn every_direct_box_change_bumps_the_spatial_epoch_in_the_same_transaction() {
        let body = refresh_body();
        assert!(
            !body.contains("durable_room_trigger && !chunk_changes.is_empty()"),
            "事务与 bump 不得再由 durable_room_trigger 门控: {body}"
        );
        assert!(
            body.contains("if !chunk_changes.is_empty() {"),
            "本块确有包围盒变化就必须走事务 + bump: {body}"
        );
        // durable_room_trigger 从此只决定「定向目标要不要保守算进变更集」；房间任务行
        assert!(
            !body.contains("durable_room_trigger && crate::options::room_incremental()"),
            "房间重算行的门控不得回来: {body}"
        );
        let bump_at = body
            .find("render_spatial_epoch_bump")
            .expect("spatial epoch bump missing");
        let plain_at = body
            .find("} else if !update_sql.is_empty() {")
            .expect("无变化的普通写分支必须存在");
        assert!(bump_at < plain_at, "唯一允许不 bump 的直写是「重算值与树上旧值逐位相等」那一支: {body}");
    }

    #[test]
    fn the_plain_direct_branch_holds_the_tree_lock_across_its_transaction() {
        let body = refresh_body();

        let lock_at = body
            .find("direct_tree = Some(GLOBAL_AABB_TREE.write().await)")
            .expect("普通直写分支必须补上写锁");
        let classify_at = body
            .find("let chunk_changes =")
            .expect("old-tree change classification missing");
        let commit_at = body
            .find("execute_surreal_checked(")
            .expect("direct transaction execution missing");
        let sync_at = body
            .find("tree.sync_refnos(rstar_objs.clone())")
            .expect("tree sync missing");

        assert!(lock_at < classify_at, "变更判定必须在锁下: {body}");
        assert!(classify_at < commit_at && commit_at < sync_at, "判定 / 事务 / 同步的次序漂移: {body}");
        assert!(
            !body.contains("let mut tree = GLOBAL_AABB_TREE.write().await;"),
            "同步时才临时取锁等于把锁纪律退回原样: {body}"
        );
    }

    /// 锁序（一致性闭环方案 D6）：`SPATIAL_STATE_SERIAL` 必须先于 `GLOBAL_AABB_TREE`
    #[test]
    fn direct_paths_take_the_spatial_serial_lock_before_the_tree_lock() {
        let body = refresh_body();
        let mut cursor = 0usize;
        let mut lock_pairs = 0usize;
        while let Some(offset) =
            body[cursor..].find("direct_tree = Some(GLOBAL_AABB_TREE.write().await)")
        {
            let tree_at = cursor + offset;
            assert!(
                body[cursor..tree_at].contains("lock_spatial_serial().await"),
                "第 {} 个树写锁获取点之前必须先取空间串行锁: {body}",
                lock_pairs + 1
            );
            lock_pairs += 1;
            cursor = tree_at + 1;
        }
        assert_eq!(lock_pairs, 2, "durable 与普通直写应各有一个取锁点: {body}");

        let commit_at = body
            .find("execute_surreal_checked(")
            .expect("direct transaction execution missing");
        let fail_at = body
            .find("failpoint(\"spatial_direct_after_db_commit\")")
            .expect("崩溃窗口 ① 注入点缺失");
        let sync_at = body
            .find("tree.sync_refnos(rstar_objs.clone())")
            .expect("tree sync missing");
        assert!(commit_at < fail_at && fail_at < sync_at, "崩溃注入点必须落在事务提交后、树同步前: {body}");
    }

}

#[cfg(test)]
mod aabb_change_tests {
    use super::tree_box_changed;
    use parry3d::bounding_volume::Aabb;
    use parry3d::math::Point;

    fn cube(min: f32, max: f32) -> Aabb {
        Aabb::new(Point::new(min, min, min), Point::new(max, max, max))
    }

    #[test]
    fn unchanged_only_when_exactly_one_equal_entry() {
        let unchanged = [cube(0.0, 10.0)];
        assert!(!tree_box_changed(&unchanged, &cube(0.0, 10.0)));
        assert!(tree_box_changed(&unchanged, &cube(0.0, 11.0)), "盒子动了必须算变");
    }

    #[test]
    fn first_sighting_counts_as_changed() {
        assert!(tree_box_changed(&[], &cube(0.0, 10.0)));
    }

    #[test]
    fn historic_duplicates_force_a_recalc() {
        let stacked = [cube(0.0, 10.0), cube(5.0, 15.0)];
        assert!(tree_box_changed(&stacked, &cube(0.0, 10.0)));
    }
}

#[cfg(test)]
mod flexible_geometry_deserialize_tests {
    use super::{deserialize_aabb_flexible, deserialize_transform_flexible};
    use bevy_transform::prelude::Transform;
    use parry3d::bounding_volume::Aabb;

    #[derive(serde::Deserialize)]
    struct Row {
        #[serde(deserialize_with = "deserialize_aabb_flexible")]
        aabb: Aabb,
        #[serde(deserialize_with = "deserialize_transform_flexible")]
        transform: Transform,
    }

    #[test]
    fn aabb_and_transform_accept_mixed_integer_and_float_coordinates() {
        let row: Row = serde_json::from_value(serde_json::json!({
            "aabb": {
                "mins": [-16390, -48900.023, -1640.3],
                "maxs": [-16240.0, -48340, -1600.0002]
            },
            "transform": {
                "translation": [-16315, -48900, -1640.3],
                "rotation": [0, 0.0, -0.70710677, 0.70710677],
                "scale": [1, 1.0, 1]
            }
        }))
        .expect("mixed Surreal numeric kinds must deserialize");
        assert_eq!(row.aabb.mins.y, -48900.023);
        assert_eq!(row.aabb.maxs.y, -48340.0);
        assert_eq!(row.transform.translation.x, -16315.0);
        assert_eq!(row.transform.scale, glam::Vec3::ONE);
    }

    #[test]
    fn geo_aabb_trans_treats_null_revolve_fields_as_linear() {
        let row: super::GeoAabbTrans = serde_json::from_value(serde_json::json!({
            "trans": { "translation": [0, 0, 0], "rotation": [0, 0, 0, 1], "scale": [1, 1, 1] },
            "aabb": { "mins": [0, 0, 0], "maxs": [1, 1, 1] },
            "revolve_sweep": null,
            "revolve_cw": null
        }))
        .expect("Line loft must deserialize with null SpineArc fields");
        assert_eq!(row.revolve_sweep, None);
        assert!(!row.revolve_cw);
    }
}

#[cfg(test)]
mod live_cwall_rr001_aabb_tests {
    use super::update_inst_relate_aabbs_by_refnos;
    use aios_core::RefnoEnum;

}
