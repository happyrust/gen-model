use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use aios_core::accel_tree::acceleration_tree::{AccelerationTree, RStarBoundingBox};
use aios_core::room::room::GLOBAL_AABB_TREE;
use aios_core::{RefnoEnum, SUL_DB};

use crate::spatial::aabb_refresh::update_inst_relate_aabbs_by_refnos;
use crate::model::memory_store::ProjectedGeometry;

/// 一条投影记录在空间树里的条目：世界盒 + 来源元素 + noun（ADR-072 D4）。
/// 只读 `inst_relate` 指针的口径一致，`tubi_relate` 从来不在树上）；NaN / Inf / 反向范围按
/// 「无可用盒」对待（[`aabb_is_usable`]）返回 `None`——与全量指针扫描同一裁决，否则重建出来的
pub(crate) fn projected_tree_entry(record: &ProjectedGeometry) -> Option<RStarBoundingBox> {
    if record.tube.is_some() {
        return None;
    }
    let aabb = parry3d::bounding_volume::Aabb::new(
        record.world_bounds[0].into(),
        record.world_bounds[1].into(),
    );
    aabb_is_usable(&aabb).then(|| {
        RStarBoundingBox::new(
            aabb,
            crate::model_domain::generation_root::refno_from_e3d(record.source_refno),
            record.noun.clone(),
        )
    })
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static MARK_DURING_SAVE: ();
    pub(crate) static BEFORE_TREE_SYNC: (std::sync::Arc<tokio::sync::Notify>, std::sync::Arc<tokio::sync::Notify>);
}

#[cfg(test)]
pub(crate) async fn snapshot_matches_pointers() -> bool {
    let opt = aios_core::get_db_option();
    let bytes = std::fs::read(project_snapshot_file()).unwrap();
    let (snapshot, tree) = decode_snapshot(&bytes, &opt.project_name, &opt.surreal_ns).unwrap();
    let fingerprint = read_db_spatial_fingerprint().await.unwrap();
    let current = snapshot.header().matches(&fingerprint);
    let rows = scan_usable_pointers().await.unwrap().boxes;
    let normalize = |list: Vec<RStarBoundingBox>| {
        let mut out = list.iter().map(|e| bincode::serialize(&(e.refno, &e.noun, e.aabb)).unwrap()).collect::<Vec<_>>();
        out.sort();
        out
    };
    let equivalent = normalize(tree.iter().cloned().collect()) == normalize(rows);
    assert!(
        !current || equivalent,
        "重启会误用与已提交指针不符的树，epoch={}",
        snapshot.epoch
    );
    current && equivalent
}

/// 嵌套根会重复提交同一来源的同一包围盒。只去掉完全相同的条目，
/// 同一构件的不同包围盒仍分别入树。
fn unique_projection_boxes(mut boxes: Vec<RStarBoundingBox>) -> Vec<RStarBoundingBox> {
    if boxes.len() < 2 {
        return boxes;
    }
    let mut seen = HashSet::with_capacity(boxes.len());
    let bits = |v: f32| if v == 0.0 { 0 } else { v.to_bits() };
    boxes.retain(|entry| {
        let bounds = entry.aabb;
        let key = [
            bits(bounds.mins[0]),
            bits(bounds.mins[1]),
            bits(bounds.mins[2]),
            bits(bounds.maxs[0]),
            bits(bounds.maxs[1]),
            bits(bounds.maxs[2]),
        ];
        seen.insert((entry.refno, key, entry.noun.clone()))
    });
    boxes
}

/// 从密集更新中保留未受影响的来源，并一次性替换全部相关盒子。
/// 对小树或大比例替换，逐条删除再插入会让 rstar 在重新插入时遇到混合层级。
/// 重建时使用全新的 AccelerationTree，同时重建反向索引并失效旧网格缓存。
fn replace_projection_boxes(
    tree: &mut AccelerationTree,
    evict: &HashSet<aios_core::RefU64>,
    boxes: Vec<RStarBoundingBox>,
) -> usize {
    let changed = boxes.len().saturating_add(evict.len());
    if changed == 0 {
        return 0;
    }
    let old_len = tree.size();
    if old_len == 0 || old_len <= 1024 || changed >= old_len.div_ceil(4) {
        let mut replacing = evict.clone();
        replacing.extend(boxes.iter().map(|entry| entry.refno));
        let mut next = Vec::with_capacity(old_len.saturating_add(boxes.len()));
        next.extend(
            tree.iter()
                .filter(|entry| !replacing.contains(&entry.refno))
                .cloned(),
        );
        let stale = old_len.saturating_sub(next.len());
        next.extend(boxes);
        *tree = AccelerationTree::load(next);
        stale
    } else {
        tree.remove_by_refnos(evict) + tree.sync_refnos(boxes).len()
    }
}

/// 模型落库提交之后把树追上**内存投影**（ADR-072 D4，取代按已提交指针回读库的旧收敛）。
/// （[`projected_tree_entry`]），`removed` 是被对账掉、房间边也一并清掉的来源。三步：
/// 对齐条目数。调用点在事务**之后**：块没提交成功的组走不到这里（`persist_group` 出错即返回），
pub(crate) async fn converge_tree_after_persist(
    refreshed: &[RefnoEnum],
    boxes: Vec<RStarBoundingBox>,
    removed: &[RefnoEnum],
) -> usize {
    #[cfg(test)]
    if let Ok((arrived, resume)) = BEFORE_TREE_SYNC.try_with(Clone::clone) {
        arrived.notify_one();
        resume.notified().await;
    }
    let boxes = unique_projection_boxes(boxes);
    let present = boxes
        .iter()
        .map(|entry| entry.refno)
        .collect::<HashSet<_>>();
    let mut evict = removed.iter().map(RefnoEnum::refno).collect::<HashSet<_>>();
    let vanished = refreshed
        .iter()
        .map(RefnoEnum::refno)
        .filter(|refno| !present.contains(refno))
        .collect::<Vec<_>>();
    if !vanished.is_empty() {
        println!(
            "落库后空间收敛：{} 个刷新来源中 {} 个在投影里没有可用盒，摘除其树条目",
            refreshed.len(),
            vanished.len()
        );
        evict.extend(vanished);
    }
    let synced = boxes.len();
    if evict.is_empty() && synced == 0 {
        return 0;
    }
    let (stale, entries) = {
        let mut tree = GLOBAL_AABB_TREE.write().await;
        let stale = replace_projection_boxes(&mut tree, &evict, boxes);
        (stale, tree.size())
    };
    if stale > 0 || synced > 0 {
        mark_aabb_tree_dirty();
    }
    crate::spatial::state::refresh_ready_kind(entries);
    synced
}

/// 测试专用：把这些来源的条目从全局树上摘掉（用例的准备 / 收尾）。树的写点白名单
#[cfg(test)]
pub(crate) async fn evict_tree_entries_for_test(sources: &[RefnoEnum]) {
    let refnos = sources.iter().map(RefnoEnum::refno).collect::<HashSet<_>>();
    GLOBAL_AABB_TREE.write().await.remove_by_refnos(&refnos);
}

/// 空间树自上次写回快照以来是否有未持久化的增量变更。
/// （快照头的 epoch 指纹与各库水位数对任一与库不等即指针重建，见 [`load_project_tree_verified`]）。
static AABB_TREE_DIRTY: AtomicBool = AtomicBool::new(false);

/// 内存树变化后，交给空闲轮统一发布快照。
pub fn mark_aabb_tree_dirty() {
    AABB_TREE_DIRTY.store(true, Ordering::SeqCst);
}

/// 旧格式（V1）树文件：`accel_tree_{project}.bin`（ADR-010 §6「路径带项目名」）。
/// 自单文件快照（2026-08-12 方案 §3）起**不读不写**，只在快照发布成功后被
pub fn project_tree_file() -> String {
    format!("accel_tree_{}.bin", aios_core::get_db_option().project_name)
}

/// 旧格式树文件的 sidecar 元数据：`accel_tree_{project}.meta.json`（同上，只清不读）。
fn project_tree_meta_file() -> String {
    format!(
        "accel_tree_{}.meta.json",
        aios_core::get_db_option().project_name
    )
}

/// 原子写文件：先写临时文件再 rename 覆盖。
fn write_file_atomic(path: &str, bytes: &[u8]) -> anyhow::Result<()> {
    use std::io::Write;
    let tmp = format!("{path}.tmp");
    {
        let mut file = std::fs::File::create(&tmp)
            .map_err(|e| anyhow::anyhow!("创建临时文件 {tmp} 失败: {e}"))?;
        file.write_all(bytes)
            .map_err(|e| anyhow::anyhow!("写入临时文件 {tmp} 失败: {e}"))?;
        file.sync_all()
            .map_err(|e| anyhow::anyhow!("同步临时文件 {tmp} 失败: {e}"))?;
    }
    // 崩溃窗口 ③（一致性闭环方案 §8）：.tmp 已写完 sync、rename 之前——正式文件
    crate::spatial::state::failpoint("spatial_snapshot_tmp_written");
    std::fs::rename(&tmp, path).map_err(|e| anyhow::anyhow!("覆盖 {path} 失败: {e}"))?;
    Ok(())
}

// ── 单文件快照（一致性闭环方案 §3；V4 头随 ADR-072 D4 改水位数对）────────────
// `(applied_sesno, model_sesno)` 数对：树镜像的是任务同步写进库的模型行，

/// 快照格式版本。改结构必须递增——旧版校验失败一律按不可用重建，不做跨版本猜测
const SNAPSHOT_FORMAT_VERSION: u32 = 4;

/// 本项目空间树的单文件快照：`accel_tree_{project}.snapshot`。
pub fn project_snapshot_file() -> String {
    format!(
        "accel_tree_{}.snapshot",
        aios_core::get_db_option().project_name
    )
}

/// 各库 `(applied_sesno, model_sesno)` 数对，键是 dbnum（ADR-072 D4）。
pub(crate) type WatermarkPairs = BTreeMap<u32, (i32, i32)>;

/// 单文件快照：树载荷（`tree_bytes`，独立 bincode 段，哈希对字节算，避免「对结构再序列化
/// `project`/`namespace` 挡「拷别的项目的快照 / 换库同项目名」（R4）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct SpatialTreeSnapshot {
    format_version: u32,
    project: String,
    namespace: String,
    epoch: u64,
    db_epoch_updated_at: String,
    /// 封装时刻登记表里各库的 `(applied_sesno, model_sesno)`。启动与镜像同源的那张表
    /// 比对，任一库不等（含多了 / 少了一个库）即从 `inst_relate` 指针重建。
    watermarks: WatermarkPairs,
    entries: u64,
    usable_pointer_rows: u64,
    invalid_pointer_rows: u64,
    tree_sha256: String,
    saved_at_unix: u64,
    tree_bytes: Vec<u8>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}

fn encode_snapshot(snapshot: &SpatialTreeSnapshot) -> anyhow::Result<Vec<u8>> {
    bincode::serialize(snapshot).map_err(|e| anyhow::anyhow!("序列化空间树快照失败: {e}"))
}

/// 校验并解码快照：完整反序列化 + 版本 + 项目/namespace + 载荷哈希 + 条目数
/// **全部**通过才接受；任何一环差错都按不可用处理（调用方走指针重建）。
fn decode_snapshot(
    bytes: &[u8],
    project: &str,
    namespace: &str,
) -> anyhow::Result<(SpatialTreeSnapshot, AccelerationTree)> {
    let snapshot: SpatialTreeSnapshot =
        bincode::deserialize(bytes).map_err(|e| anyhow::anyhow!("反序列化空间树快照失败: {e}"))?;
    anyhow::ensure!(
        snapshot.format_version == SNAPSHOT_FORMAT_VERSION,
        "快照格式版本 {} 不是 {SNAPSHOT_FORMAT_VERSION}",
        snapshot.format_version
    );
    anyhow::ensure!(
        snapshot.project == project,
        "快照属于项目 {}，当前项目 {project}",
        snapshot.project
    );
    anyhow::ensure!(
        snapshot.namespace == namespace,
        "快照属于 namespace {}，当前 {namespace}",
        snapshot.namespace
    );
    let digest = sha256_hex(&snapshot.tree_bytes);
    anyhow::ensure!(
        digest == snapshot.tree_sha256,
        "快照载荷哈希失配（文件 {} / 实算 {digest}）",
        snapshot.tree_sha256
    );
    let mut tree: AccelerationTree = bincode::deserialize(&snapshot.tree_bytes)
        .map_err(|e| anyhow::anyhow!("反序列化快照树载荷失败: {e}"))?;
    anyhow::ensure!(
        tree.size() as u64 == snapshot.entries,
        "快照条目数失配（头 {} / 树 {}）",
        snapshot.entries,
        tree.size()
    );
    restore_snapshot_index(&mut tree);
    Ok((snapshot, tree))
}

fn restore_snapshot_index(tree: &mut AccelerationTree) {
    if tree.is_empty() {
        return;
    }
    // bincode 跳过反向索引。当前 aios_core 只在非空写操作时原地重建；
    // 摘除一个已确认不存在的编号，不重新 bulk_load，以保留截断查询的遍历顺序。
    let started = std::time::Instant::now();
    let mut absent = 0u64;
    for entry in tree.iter() {
        if entry.refno.0 >= absent {
            let Some(next) = entry.refno.0.checked_add(1) else {
                let ids: HashSet<_> = tree.iter().map(|e| e.refno.0).collect();
                absent = (0..=tree.size() as u64).find(|id| !ids.contains(id)).unwrap();
                break;
            };
            absent = next;
        }
    }
    let removed = tree.remove_by_refnos(&HashSet::from([aios_core::RefU64(absent)]));
    debug_assert_eq!(removed, 0);
    log::info!("空间树快照恢复反向索引：{} 条，耗时 {:?}", tree.size(), started.elapsed());
}

/// 最近一次发布/装载的快照头（/health 用）。快照是 17MB 量级的单文件，health 每次
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SnapshotHeaderInfo {
    pub format_version: u32,
    pub epoch: u64,
    pub db_epoch_updated_at: String,
    pub entries: u64,
    /// 封装时刻各库的 `(applied_sesno, model_sesno)`。
    pub watermarks: WatermarkPairs,
    pub tree_sha256: String,
    pub saved_at_unix: u64,
}

static SNAPSHOT_HEADER: std::sync::Mutex<Option<SnapshotHeaderInfo>> = std::sync::Mutex::new(None);

fn record_snapshot_header(header: SnapshotHeaderInfo) {
    *SNAPSHOT_HEADER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(header);
}

fn snapshot_header() -> Option<SnapshotHeaderInfo> {
    SNAPSHOT_HEADER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// 库侧当前的空间指纹：epoch 章 + 各库水位数对。快照头两半都与它相等才算「文件 = 库」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DbSpatialFingerprint {
    pub epoch: u64,
    pub db_epoch_updated_at: String,
    pub watermarks: WatermarkPairs,
}

impl SnapshotHeaderInfo {
    /// 纯判据：epoch 双字段相等（防「快照回滚撞回同一计数」）**且**各库水位数对逐库相等
    pub(crate) fn matches(&self, db: &DbSpatialFingerprint) -> bool {
        self.epoch == db.epoch
            && self.db_epoch_updated_at == db.db_epoch_updated_at
            && self.watermarks == db.watermarks
    }
}

impl SpatialTreeSnapshot {
    fn header(&self) -> SnapshotHeaderInfo {
        SnapshotHeaderInfo {
            format_version: self.format_version,
            epoch: self.epoch,
            db_epoch_updated_at: self.db_epoch_updated_at.clone(),
            entries: self.entries,
            watermarks: self.watermarks.clone(),
            tree_sha256: self.tree_sha256.clone(),
            saved_at_unix: self.saved_at_unix,
        }
    }
}

/// 快照发布成功后删除旧格式文件（方案 D3）。
fn remove_legacy_tree_files() {
    for path in [project_tree_file(), project_tree_meta_file()] {
        match std::fs::remove_file(&path) {
            Ok(()) => println!("已移除旧格式空间树文件 {path}（单文件快照已接管）"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                eprintln!("移除旧格式空间树文件 {path} 失败（不影响快照权威性）: {error}")
            }
        }
    }
}

/// 启动读快照的裁决：只认当前格式的单文件快照；缺失 / 损坏 / 校验失败 / 旧版本
enum SnapshotReadOutcome {
    /// 通过文件内全套校验；两半指纹在装载器里再与库核对。
    Usable(Box<(SpatialTreeSnapshot, AccelerationTree)>),
    /// 不可用（缺失/损坏/校验失败/旧版本），带原因。
    Unusable(String),
}

fn read_snapshot_for_startup(project: &str, namespace: &str) -> SnapshotReadOutcome {
    let path = project_snapshot_file();
    match std::fs::read(&path) {
        Ok(bytes) => match decode_snapshot(&bytes, project, namespace) {
            Ok(decoded) => SnapshotReadOutcome::Usable(Box::new(decoded)),
            Err(error) => SnapshotReadOutcome::Unusable(format!("快照 {path} 校验失败: {error:#}")),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            SnapshotReadOutcome::Unusable(format!("快照 {path} 不存在"))
        }
        Err(error) => SnapshotReadOutcome::Unusable(format!("读取快照 {path} 失败: {error}")),
    }
}

/// 库侧空间版本号所在的固定记录。
/// 不变量：**凡是改变了「树应有内容」的已提交变更，都在同一事务内把它 +1**
/// （[`render_spatial_epoch_bump`]）。模型落库的每一块、直写路径（包围盒刷新、删除清理）、
const SPATIAL_EPOCH_ID: &str = "spatial_epoch:current";

/// 渲染空间版本号的递增语句，与产生该变更的写入放进同一个事务。
/// 调用点：模型落库动几何的块、直写包围盒刷新（与指针 UPDATE 同事务）、直写删除清理
/// （与房间边 DELETE 同事务）、数据尾事务与回退到水位；以及模型面的删除走写道时单独提交的那几次
pub(crate) fn render_spatial_epoch_bump() -> String {
    format!("UPSERT {SPATIAL_EPOCH_ID} SET value = (value?:0) + 1, updated_at = time::now();")
}

#[derive(serde::Deserialize)]
struct EpochRow {
    #[serde(default)]
    value: u64,
    #[serde(default)]
    updated_at: Option<String>,
}

/// 读库侧当前空间指纹 `(epoch 值, 该 epoch 的 updated_at)`。
/// [`render_spatial_epoch_bump`] 同一事务写入，合成的指纹见 [`DbSpatialFingerprint`]。
pub async fn read_db_spatial_epoch_stamp() -> anyhow::Result<(u64, String)> {
    let mut response = SUL_DB
        // `value` 是 SurrealQL 的保留字（`SELECT VALUE …` 的投影修饰符）：不加反引号
        // 整条语句在 parse 阶段就失败，而启动路径上的 `?` 会把整个进程带下去。
        .query(format!(
            "SELECT `value`, <string> updated_at AS updated_at FROM {SPATIAL_EPOCH_ID};"
        ))
        .await
        .map_err(|e| anyhow::anyhow!("读取空间版本号失败: {e}"))?
        .check()
        .map_err(|e| anyhow::anyhow!("读取空间版本号语句失败: {e}"))?;
    Ok(response
        .take::<Vec<EpochRow>>(0)?
        .into_iter()
        .next()
        .map(|row| (row.value, row.updated_at.unwrap_or_default()))
        .unwrap_or((0, String::new())))
}

/// 各库当前的 `(applied_sesno, model_sesno)` 数对——快照头与启动判据的另一半指纹（ADR-072 D4）。
/// 读的是 `dbnum_watermark` 登记表（计划 §4.5 白名单：三水位 / sesno 这类控制面信息），
/// 与水位镜像**同源**——镜像是这张表按格的缓存、没有整表枚举口，而这里要的是全表：
/// （`initialized`）：只被扫到、还没初始化的登记行没有模型行，也就不在树上。
pub(crate) async fn current_watermark_pairs() -> anyhow::Result<WatermarkPairs> {
    Ok(
        crate::store_ops::dbnum_state::list_registered()
            .await
            .map_err(|e| anyhow::anyhow!("读取各库水位数对失败: {e}"))?
            .into_iter()
            .filter(|state| state.initialized)
            .map(|state| (state.dbnum, (state.applied_sesno, state.model_sesno)))
            .collect(),
    )
}

/// 库侧当前的完整空间指纹：epoch 章 + 各库水位数对，两次读同一处失败语义。
pub(crate) async fn read_db_spatial_fingerprint() -> anyhow::Result<DbSpatialFingerprint> {
    let (epoch, db_epoch_updated_at) = read_db_spatial_epoch_stamp().await?;
    let watermarks = current_watermark_pairs().await?;
    Ok(DbSpatialFingerprint {
        epoch,
        db_epoch_updated_at,
        watermarks,
    })
}

/// 任务只推进水位时，树里的几何可能完全没变，但快照头仍需更新。
/// 在读指纹前取版本，成功写盘后仅确认这一版，期间的提交留给下一轮。
static SNAPSHOT_WATERMARK_REVISION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

fn snapshot_watermarks_changed() -> bool {
    SNAPSHOT_WATERMARK_REVISION.load(Ordering::Acquire)
        != crate::store_ops::dbnum_state::watermark_revision()
}

/// 发布当前内存树为单文件快照。
async fn persist_project_tree_now() -> anyhow::Result<()> {
    let revision = crate::store_ops::dbnum_state::watermark_revision();
    #[cfg(test)]
    if MARK_DURING_SAVE.try_with(|_| ()).is_ok() {
        mark_aabb_tree_dirty();
    }
    let fingerprint = read_db_spatial_fingerprint().await?;
    let (tree_bytes, entries) = {
        let tree = GLOBAL_AABB_TREE.read().await;
        let bytes =
            bincode::serialize(&*tree).map_err(|e| anyhow::anyhow!("序列化空间树失败: {e}"))?;
        (bytes, tree.size() as u64)
    };
    let stats = crate::spatial::state::snapshot();
    let db_option = aios_core::get_db_option();
    let snapshot = SpatialTreeSnapshot {
        format_version: SNAPSHOT_FORMAT_VERSION,
        project: db_option.project_name.clone(),
        namespace: db_option.surreal_ns.clone(),
        epoch: fingerprint.epoch,
        db_epoch_updated_at: fingerprint.db_epoch_updated_at,
        watermarks: fingerprint.watermarks,
        // 树按协议镜像 usable 指针（重建换树、增量同步都在串行锁内成对推进），
        // 发布时刻的 usable 口径就是条目数本身；invalid 是最近一次全量扫描的观测值。
        entries,
        usable_pointer_rows: entries,
        invalid_pointer_rows: stats.invalid_pointer_rows.unwrap_or(0),
        tree_sha256: sha256_hex(&tree_bytes),
        saved_at_unix: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        tree_bytes,
    };
    write_file_atomic(&project_snapshot_file(), &encode_snapshot(&snapshot)?)?;
    record_snapshot_header(snapshot.header());
    remove_legacy_tree_files();
    SNAPSHOT_WATERMARK_REVISION.store(revision, Ordering::Release);
    Ok(())
}

/// 脏则写回项目树文件（worker 空闲轮收尾调用），返回是否真的写了。
pub async fn persist_aabb_tree_if_dirty() -> anyhow::Result<bool> {
    let Some(_snapshot) = crate::spatial::state::try_lock_snapshot() else {
        return Ok(false);
    };
    let _serial = crate::spatial::state::lock_spatial_serial().await;
    persist_aabb_tree_if_dirty_locked().await
}

/// 已持空间串行锁的版本（持锁调用方用，锁不可重入）。
///   重建失败后的 DegradedBlocked 等）不许覆盖快照文件，脏标记保留等状态收敛
pub(crate) async fn persist_aabb_tree_if_dirty_locked() -> anyhow::Result<bool> {
    if !AABB_TREE_DIRTY.swap(false, Ordering::SeqCst) && !snapshot_watermarks_changed() {
        return Ok(false);
    }
    let state = crate::spatial::state::current_state();
    if !state.allows_snapshot_publish() {
        AABB_TREE_DIRTY.store(true, Ordering::SeqCst);
        println!(
            "空间树状态 {} 不允许发布快照，保留脏标记等状态收敛",
            state.as_str()
        );
        return Ok(false);
    }
    if crate::spatial::state::pointer_scan_required() {
        rebuild_tree_from_pointers_locked().await?;
        return Ok(true);
    }
    if let Err(error) = persist_project_tree_now().await {
        AABB_TREE_DIRTY.store(true, Ordering::SeqCst);
        return Err(error);
    }
    Ok(true)
}

/// 无条件写回并清脏标记（全量生成收尾走这里；Python `spatial.persist(force)`
/// 在入口另有 Ready 严门）。
/// 发布门与 [`persist_aabb_tree_if_dirty_locked`] 同一套：不可信状态直接拒绝。
pub async fn persist_aabb_tree() -> anyhow::Result<()> {
    let _snapshot = crate::spatial::state::lock_snapshot().await;
    let _serial = crate::spatial::state::lock_spatial_serial().await;
    let state = crate::spatial::state::current_state();
    anyhow::ensure!(
        state.allows_snapshot_publish(),
        "空间树状态 {} 不允许无条件发布快照（等重建/复检收敛后重试）",
        state.as_str()
    );
    if crate::spatial::state::pointer_scan_required() {
        return rebuild_tree_from_pointers_locked().await;
    }
    AABB_TREE_DIRTY.swap(false, Ordering::SeqCst);
    if let Err(error) = persist_project_tree_now().await {
        mark_aabb_tree_dirty();
        return Err(error);
    }
    Ok(())
}

/// `AIOS_FORCE_SPATIAL_REBUILD` 只认明确真值（与 `GEN_MODEL_DIRECT_INCREMENT`
/// 的 P2-1 同款纪律）。旧实现判 `std::env::var(..).is_ok()`：部署模板写 `=0`
fn force_spatial_rebuild_enabled() -> bool {
    force_spatial_rebuild_flag(std::env::var_os("AIOS_FORCE_SPATIAL_REBUILD").as_deref())
}

fn force_spatial_rebuild_flag(value: Option<&std::ffi::OsStr>) -> bool {
    use crate::e3d_direct::primitives::ExplicitFlag;
    match crate::e3d_direct::primitives::parse_explicit_flag(value) {
        ExplicitFlag::On => true,
        ExplicitFlag::Off => false,
        ExplicitFlag::Unrecognized(text) => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                let message = format!(
                    "AIOS_FORCE_SPATIAL_REBUILD={text:?} 不是可识别的开关值（真值只认 1/true/yes/on），按关闭处理，走常规启动判据"
                );
                log::warn!("{message}");
                eprintln!("{message}");
            });
            false
        }
    }
}

/// 启动装载动作（方案 2026-08-12 一致性闭环 §2，ADR-072 D4 收成两档；纯判据，IO 全在调用方）。
/// 这一形态不存在了；文件级已发布输入清单也随之退，清单不匹配曾经落 `DegradedBlocked`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StartupAction {
    /// 快照可用且两半指纹（epoch 章 + 各库水位数对）都与库一致：直接复用（快路径）。
    Reuse,
    /// 快照缺失/损坏/旧版本，或任一半指纹与库不等（任务中途崩溃、直写崩溃、回退到水位、
    Rebuild,
}

/// 纯判据：快照可用**且**指纹一致才复用，其余一律重建。
fn startup_action(snapshot_usable: bool, fingerprint_matches: bool) -> StartupAction {
    if snapshot_usable && fingerprint_matches {
        StartupAction::Reuse
    } else {
        StartupAction::Rebuild
    }
}

/// 本进程启动加载的最终裁决，/health 的 `spatial_tree.startup_verdict` 曝光用。
static STARTUP_VERDICT: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

fn record_startup_verdict(verdict: &'static str) {
    let _ = STARTUP_VERDICT.set(verdict);
}

/// 启动加载（方案 2026-08-12 一致性闭环 §2，判据按 ADR-072 D4 改）：
///    3b. epoch 双字段一致**且**各库 `(applied_sesno, model_sesno)` 与登记表逐库相等 → Ready 复用；
///    3c. 任一半不等 → 指针重建（不再有 `DegradedBlocked`：文件比库旧不是故障，是重建的理由）。
pub async fn load_project_tree_verified() -> anyhow::Result<()> {
    let _snapshot = crate::spatial::state::lock_snapshot().await;
    let _serial = crate::spatial::state::lock_spatial_serial().await;
    load_project_tree_verified_locked().await
}

async fn load_project_tree_verified_locked() -> anyhow::Result<()> {
    use crate::spatial::state::{self, SpatialTreeState};

    if state::pointer_scan_required() {
        return rebuild_at_startup_locked().await;
    }
    // 启动链重复装载时，只有完整指纹和树状态都一致才可跳过。
    let short_circuit_state = state::current_state();
    if !force_spatial_rebuild_enabled()
        && !state::fixture_preload_requested()
        && short_circuit_state.is_ready()
    {
        let entries = GLOBAL_AABB_TREE.read().await.size();
        let state_matches_tree = (entries > 0) == (short_circuit_state == SpatialTreeState::Ready);
        if state_matches_tree
            && let Some(header) = snapshot_header()
            && let Ok(db) = read_db_spatial_fingerprint().await
            && header.matches(&db)
        {
            println!(
                "空间树本进程已装载且库侧指纹一致（{entries} 条，epoch {}，{} 个库的水位数对相等），跳过重复装载",
                db.epoch,
                db.watermarks.len()
            );
            return Ok(());
        }
    }

    state::set_state(SpatialTreeState::Loading);
    if state::fixture_preload_requested() && !GLOBAL_AABB_TREE.read().await.is_empty() {
        record_startup_verdict("preloaded");
        let entries = GLOBAL_AABB_TREE.read().await.size();
        state::set_ready_by_entries(entries);
        return Ok(());
    }
    if force_spatial_rebuild_enabled() {
        println!("按环境变量要求跳过空间树快照，从库指针重建");
        return rebuild_at_startup_locked().await;
    }

    let db_option = aios_core::get_db_option();
    let (snapshot, tree) =
        match read_snapshot_for_startup(&db_option.project_name, &db_option.surreal_ns) {
            SnapshotReadOutcome::Usable(decoded) => *decoded,
            SnapshotReadOutcome::Unusable(reason) => {
                eprintln!("空间树快照不可用（{reason}），从库指针自动重建");
                return rebuild_at_startup_locked().await;
            }
        };
    let header = snapshot.header();
    let entries = tree.size();

    let db = match read_db_spatial_fingerprint().await {
        Ok(db) => db,
        Err(error) => {
            *GLOBAL_AABB_TREE.write().await = tree;
            record_snapshot_header(header);
            record_startup_verdict("degraded");
            state::set_state(SpatialTreeState::DegradedReuse);
            state::record_error(&format!("读取库侧空间指纹失败: {error:#}"));
            eprintln!(
                "读取库侧空间指纹失败（{error:#}），降级复用快照（{entries} 条）；\
                 空间消费者被门禁，revalidator 后台复检"
            );
            return Ok(());
        }
    };

    match startup_action(true, header.matches(&db)) {
        StartupAction::Reuse => {
            *GLOBAL_AABB_TREE.write().await = tree;
            println!(
                "空间树复用快照 {}（{entries} 条，epoch {} @ {} 与库一致，{} 个库的水位数对相等）",
                project_snapshot_file(),
                db.epoch,
                db.db_epoch_updated_at,
                db.watermarks.len()
            );
            record_snapshot_header(header);
            record_startup_verdict("reused");
            state::set_ready_by_entries(entries);
        }
        StartupAction::Rebuild => {
            println!(
                "空间树快照与库不一致（快照 epoch {} @ {} / {}；库 epoch {} @ {} / {}）：\
                 文件比库旧（任务中途崩溃 / 回退到水位 / 直写崩溃 / 换文件 / 回滚库），从库指针重建",
                header.epoch,
                header.db_epoch_updated_at,
                describe_watermark_pairs(&header.watermarks),
                db.epoch,
                db.db_epoch_updated_at,
                describe_watermark_pairs(&db.watermarks)
            );
            return rebuild_at_startup_locked().await;
        }
    }
    Ok(())
}

/// 日志用：`{dbnum:(applied,model), …}`。
fn describe_watermark_pairs(pairs: &WatermarkPairs) -> String {
    let body = pairs
        .iter()
        .map(|(dbnum, (applied, model))| format!("{dbnum}:({applied},{model})"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("水位数对 {{{body}}}")
}

/// 启动路径的指针重建外壳：成功才记 `rebuilt`，失败记 `degraded` 并原样上抛
/// （调用点告警降级空树继续启动；状态已由重建路径置 DegradedBlocked，
/// revalidator 后台退避重试）。
async fn rebuild_at_startup_locked() -> anyhow::Result<()> {
    match rebuild_tree_from_pointers_locked().await {
        Ok(()) => {
            record_startup_verdict("rebuilt");
            Ok(())
        }
        Err(error) => {
            record_startup_verdict("degraded");
            Err(error)
        }
    }
}

/// /health 的 `spatial_tree` 字段：状态机、快照头/库指纹、口径统计与启动裁决。
/// 现读现比，运行中出现的漂移看得见。任何一侧读不出来都如实报 null、`drift`
/// 置 true 并把原因并入 `last_error`——健康端点不许因诊断失败而挂。
pub async fn spatial_tree_status() -> serde_json::Value {
    let entries = GLOBAL_AABB_TREE.read().await.size();
    let header = snapshot_header();
    let db = read_db_spatial_fingerprint().await;
    render_spatial_tree_status(
        entries,
        header.as_ref(),
        &db,
        STARTUP_VERDICT.get().copied().unwrap_or("unknown"),
        &crate::spatial::state::snapshot(),
    )
}

/// /health `spatial_tree` 的纯渲染半边。
/// 才算无漂移；任何一侧读不出来都如实报 null、`drift` 置 true、原因并入 `last_error`
/// ——降级分支不许缩键。水位数对渲成 `{ "<dbnum>": [applied, model] }`。
fn render_spatial_tree_status(
    entries: usize,
    header: Option<&SnapshotHeaderInfo>,
    db: &anyhow::Result<DbSpatialFingerprint>,
    startup_verdict: &'static str,
    state: &crate::spatial::state::SpatialStateSnapshot,
) -> serde_json::Value {
    let drift = !matches!((header, db), (Some(header), Ok(db)) if header.matches(db));
    let last_error = state
        .last_error
        .clone()
        .or_else(|| db.as_ref().err().map(|error| format!("{error:#}")));
    let render_pairs = |pairs: &WatermarkPairs| {
        pairs
            .iter()
            .map(|(dbnum, (applied, model))| {
                (dbnum.to_string(), serde_json::json!([applied, model]))
            })
            .collect::<serde_json::Map<_, _>>()
    };
    serde_json::json!({
        "state": state.state.as_str(),
        "ready": state.state.is_ready(),
        "startup_verdict": startup_verdict,
        "format_version": header.map(|header| header.format_version),
        "entries": entries,
        "usable_pointer_rows": state.usable_pointer_rows,
        "invalid_pointer_rows": state.invalid_pointer_rows,
        "file_epoch": header.map(|header| header.epoch),
        "db_epoch": db.as_ref().ok().map(|db| db.epoch),
        "drift": drift,
        "snapshot_watermarks": header.map(|header| render_pairs(&header.watermarks)),
        "db_watermarks": db.as_ref().ok().map(|db| render_pairs(&db.watermarks)),
        "snapshot_sha256": header.map(|header| header.tree_sha256.clone()),
        "last_verified_at": state.last_verified_at_unix,
        "last_rebuild_attempts": state.last_rebuild_attempts,
        "last_error": last_error,
    })
}

/// 从库指针整树重建：record-range 分页读 `inst_relate` 指针，bulk-load 进全局树
/// 后立即落盘盖章。
/// - 排除版本化历史行（数组 id，`fn::backup_data` 遗产——字段整行拷贝、能命中
///   `sync_refnos` 折叠，条目数自此对不上 usable 口径）；
/// - `world_trans_d != none AND aabb_d != none`（与刷新层一致）；
/// 提交，丢弃整轮重扫，连续 [`REBUILD_MAX_ATTEMPTS`] 次漂移或查询失败进入
/// `DegradedBlocked`（revalidator 退避重试）。锁外读期间 staged journal 写回的
/// 来（重算几何并回写指针），用显式修复工具 [`manual_update_aabbs`]。
pub async fn rebuild_tree_from_pointers() -> anyhow::Result<()> {
    rebuild_tree_from_pointers_driver(false).await
}

/// 空间串行锁已由调用方持有的变体（启动装载用）。此时进程尚无并发写者，分页读
pub(crate) async fn rebuild_tree_from_pointers_locked() -> anyhow::Result<()> {
    rebuild_tree_from_pointers_driver(true).await
}

const REBUILD_MAX_ATTEMPTS: u32 = 3;

async fn rebuild_tree_from_pointers_driver(serial_already_held: bool) -> anyhow::Result<()> {
    use crate::spatial::state::{self, SpatialTreeState};

    state::set_state(SpatialTreeState::Rebuilding);
    let outcome = async {
        for attempt in 1..=REBUILD_MAX_ATTEMPTS {
            state::record_rebuild_attempts(attempt);
            let stamp_before = read_db_spatial_epoch_stamp().await?;
            let scan = scan_usable_pointers().await?;
            let _snapshot = if serial_already_held {
                None
            } else {
                Some(state::lock_snapshot().await)
            };
            let _serial = if serial_already_held {
                None
            } else {
                Some(crate::spatial::state::lock_spatial_serial().await)
            };
            let stamp_after = read_db_spatial_epoch_stamp().await?;
            if stamp_after != stamp_before {
                println!(
                    "指针重建第 {attempt}/{REBUILD_MAX_ATTEMPTS} 轮作废：扫描期间库侧空间指纹 \
                     {stamp_before:?} → {stamp_after:?}，重扫"
                );
                continue;
            }
            let entries = scan.boxes.len();
            let usable_rows = scan.usable_rows;
            let invalid_rows = scan.invalid_rows;
            *GLOBAL_AABB_TREE.write().await = AccelerationTree::load(scan.boxes);
            let tree_entries = GLOBAL_AABB_TREE.read().await.size();
            anyhow::ensure!(
                tree_entries as u64 == usable_rows,
                "重建自检失败：树条目 {tree_entries} ≠ usable 指针行 {usable_rows}"
            );
            state::record_scan_stats(usable_rows, invalid_rows);
            // 重建产物立即落盘盖章（直接走内部发布：状态此刻是 Rebuilding，公开
            AABB_TREE_DIRTY.swap(false, Ordering::SeqCst);
            if let Err(error) = persist_project_tree_now().await {
                mark_aabb_tree_dirty();
                return Err(error);
            }
            state::pointers_rebuilt();
            println!("空间树已从库指针重建并落盘: {entries} 条（排除无效指针 {invalid_rows} 条）");
            return Ok(entries);
        }
        anyhow::bail!(
            "指针重建连续 {REBUILD_MAX_ATTEMPTS} 轮撞上并发空间提交（stamp 漂移），放弃本轮"
        )
    }
    .await;
    match outcome {
        Ok(entries) => {
            state::set_ready_by_entries(entries);
            Ok(())
        }
        Err(error) => {
            state::set_state(SpatialTreeState::DegradedBlocked);
            state::record_error(&format!("指针重建失败: {error:#}"));
            Err(error)
        }
    }
}

/// 一次全量指针扫描的产物。`usable_rows == boxes.len()` 恒成立（按行进树），
struct PointerScan {
    boxes: Vec<RStarBoundingBox>,
    usable_rows: u64,
    invalid_rows: u64,
}

/// 渲染一页指针扫描（record-range 分页；两引擎语义由 fork 兼容套件双跑钉住，D8）。
/// `inst_relate:⟨cursor⟩..` 是从 cursor（**含**）到表尾的记录区间——表扫描天然按
pub(crate) fn render_pointer_scan_page(cursor: Option<&str>, page: usize) -> String {
    let source = match cursor {
        Some(cursor) => format!("inst_relate:⟨{cursor}⟩.."),
        None => "inst_relate".to_string(),
    };
    format!(
        "SELECT record::id(id) AS row_id, in AS refno, in.noun AS noun, aabb_d AS aabb \
         FROM {source} WHERE !type::is::array(record::id(id)) AND in.deleted != true \
         AND world_trans_d != none AND aabb_d != none LIMIT {page};"
    )
}

/// 扫描行：`row_id` 只用作分页游标（谓词已排除数组 id，恒为字符串）。
#[derive(serde::Deserialize)]
struct ScanRow {
    row_id: String,
    refno: RefnoEnum,
    noun: Option<String>,
    aabb: parry3d::bounding_volume::Aabb,
}

/// 指针值必须是有限、非反向的盒子才配进树：NaN/Inf 让 r 星树的包络比较全线失真，
fn aabb_is_usable(aabb: &parry3d::bounding_volume::Aabb) -> bool {
    let finite = aabb
        .mins
        .coords
        .iter()
        .chain(aabb.maxs.coords.iter())
        .all(|v| v.is_finite());
    finite && aabb.mins.x <= aabb.maxs.x && aabb.mins.y <= aabb.maxs.y && aabb.mins.z <= aabb.maxs.z
}

const SCAN_PAGE: usize = 5000;

async fn scan_usable_pointers() -> anyhow::Result<PointerScan> {
    let mut boxes: Vec<RStarBoundingBox> = Vec::new();
    let mut invalid_rows = 0u64;
    let mut invalid_samples: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let sql = render_pointer_scan_page(cursor.as_deref(), SCAN_PAGE);
        let mut response = SUL_DB
            .query(&sql)
            .await
            .map_err(|e| anyhow::anyhow!("分页读取包围盒指针失败（cursor {cursor:?}）: {e}"))?
            .check()
            .map_err(|e| anyhow::anyhow!("分页读取包围盒指针语句失败（cursor {cursor:?}）: {e}"))?;
        let rows: Vec<ScanRow> = response
            .take(0)
            .map_err(|e| anyhow::anyhow!("解析包围盒指针失败（cursor {cursor:?}）: {e}"))?;
        let fetched = rows.len();
        let mut last_id: Option<String> = None;
        for row in rows {
            let is_cursor_repeat = cursor.as_deref() == Some(row.row_id.as_str());
            last_id = Some(row.row_id.clone());
            if is_cursor_repeat {
                // 区间含起点：上一页的最后一行会在本页重现一次，剔掉。
                continue;
            }
            if aabb_is_usable(&row.aabb) {
                boxes.push(RStarBoundingBox::new(
                    row.aabb,
                    row.refno,
                    row.noun.unwrap_or_else(|| "UNSET".to_string()),
                ));
            } else {
                invalid_rows += 1;
                if invalid_samples.len() < 10 {
                    invalid_samples.push(row.row_id.clone());
                }
            }
        }
        if fetched < SCAN_PAGE {
            break;
        }
        cursor = last_id;
        // 崩溃窗口 ⑤（方案 §8）：重建分页中途进程死亡——旧快照原样在场，重启走
        crate::spatial::state::failpoint("spatial_rebuild_mid_scan");
    }
    if invalid_rows > 0 {
        println!(
            "指针扫描排除 {invalid_rows} 条无效 AABB（NaN/Inf/反向范围），样本: {}",
            invalid_samples.join(", ")
        );
    }
    let usable_rows = boxes.len() as u64;
    Ok(PointerScan {
        boxes,
        usable_rows,
        invalid_rows,
    })
}

#[derive(serde::Deserialize)]
struct CountRow {
    count: i64,
}

/// 取一条 `SELECT count() … GROUP ALL` 的结果。
/// 注意本仓的 SurrealDB fork 不会对 `SELECT VALUE count()` 解包，仍返回 `{count: n}`。
async fn count_rows(sql: &str) -> anyhow::Result<usize> {
    let mut response = SUL_DB.query(sql).await?.check()?;
    Ok(response
        .take::<Vec<CountRow>>(0)?
        .first()
        .map(|row| row.count)
        .unwrap_or(0)
        .max(0) as usize)
}

/// 用库里的包围盒数量与内存空间树对账，少了就重建（**手工诊断 / 修复入口**）。
/// 启动路径已不再调用它——epoch 校验（[`load_project_tree_verified`]）取代了
/// 条数对账：条数辨认不出同数漂移，而这里的兜底重建 `manual_update_aabbs(true)`
/// 会全库重算几何并回写 `inst_relate.aabb`，又慢又重。保留它是因为指针重建
pub async fn sync_aabb_tree_with_db() -> anyhow::Result<()> {
    let tree_count = GLOBAL_AABB_TREE.read().await.tree.size();

    // 快路径：存量包围盒数是上界，一条简单计数就能放行健康的树。
    let stored_count =
        count_rows("SELECT count() FROM inst_relate WHERE aabb != none GROUP ALL").await?;
    if stored_count == 0 || tree_count >= stored_count {
        return Ok(());
    }

    // 慢路径：上界不满足不代表树是坏的。实测本库 906 个存量包围盒里只有 403 个还能从
    let buildable_count = count_rows(
        "SELECT count() FROM inst_relate \
         WHERE world_trans_d != none \
           AND (aabb_d != none \
             OR count((SELECT id FROM out->geo_relate WHERE out.aabb.d != none AND (transform ?? trans.d) != none)) > 0) \
         GROUP ALL",
    )
    .await?;
    if tree_count >= buildable_count {
        return Ok(());
    }

    println!(
        "空间树只有 {tree_count} 条，可重建 {buildable_count} 条（库中存量 {stored_count}），正在重建空间树..."
    );
    manual_update_aabbs(true).await?;
    let rebuilt = GLOBAL_AABB_TREE.read().await.tree.size();
    println!("空间树重建完成: {rebuilt} 条");
    persist_aabb_tree().await?;
    Ok(())
}

/// 手动更新所有 inst_relate 的 AABB 包围盒（**显式修复工具**，启动路径不再依赖）。
/// 此函数会分批遍历数据库中 inst_relate 表中的条目，
/// 获取它们的引用号（refnos），然后调用 update_inst_relate_aabbs_by_refnos
/// 函数更新这些条目的 AABB 包围盒数据——重算几何并**回写库**，与只读的
/// 返回 `anyhow::Result<()>` 表示更新是否成功
pub async fn manual_update_aabbs(replace_exist: bool) -> anyhow::Result<()> {
    // 查询和处理的批次大小
    const QUERY_CHUNK_SIZE: usize = 1000;
    const PROCESS_CHUNK_SIZE: usize = 100;

    let mut total_processed = 0;
    let mut offset = 0;

    loop {
        // 分批查询 inst_relate 的键
        let sql = format!(
            "SELECT value in.id AS refno FROM inst_relate LIMIT {QUERY_CHUNK_SIZE} START {offset}"
        );
        let mut response = SUL_DB.query(&sql).await?;

        let refnos: Vec<RefnoEnum> = response.take(0).unwrap();
        if refnos.is_empty() {
            break;
        }

        // 处理这批 refnos
        if !refnos.is_empty() {
            println!(
                "Processing batch of {} inst_relate entries (offset: {})",
                refnos.len(),
                offset
            );

            // 进一步分批处理，每批最多PROCESS_CHUNK_SIZE个
            for (i, chunk) in refnos.chunks(PROCESS_CHUNK_SIZE).enumerate() {
                println!("  Sub-batch {}, size: {}", i + 1, chunk.len());
                update_inst_relate_aabbs_by_refnos(chunk, replace_exist).await?;
            }

            total_processed += refnos.len();
        }

        // 更新偏移量，准备查询下一批
        offset += QUERY_CHUNK_SIZE;
    }

    println!(
        "Successfully updated AABBs for all {} inst_relate entries",
        total_processed
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_core::room::room::load_aabb_tree;
    use surrealdb::opt::auth::Root;

    #[test]
    fn persist_failure_keeps_the_dirty_flag() {
        let source = include_str!("aabb_tree.rs");
        let body = source
            .split_once(concat!(
                "pub(crate) async fn ",
                "persist_aabb_tree_if_dirty_locked("
            ))
            .expect("persist_aabb_tree_if_dirty_locked must exist")
            .1
            .split_once("/// 无条件写回并清脏标记")
            .expect("unconditional persist must follow").0;
        let gate_at = body
            .find("allows_snapshot_publish()")
            .expect("落盘前必须过发布门");
        let gate_restore_at = body
            .find("AABB_TREE_DIRTY.store(true")
            .expect("发布门拒绝必须恢复脏标记");
        assert!(
            gate_at < gate_restore_at,
            "发布门在前，恢复脏标记在后: {body}"
        );
        let restore_at = body
            .rfind("AABB_TREE_DIRTY.store(true")
            .expect("failure branch must restore the dirty flag");
        let err_at = body
            .find("return Err")
            .expect("failure branch must propagate");
        assert!(
            restore_at < err_at,
            "脏标记必须在错误返回之前恢复，否则一次磁盘抖动就丢掉待落盘变更"
        );
        // 公开入口必须持空间串行锁再进 _locked。
        let public = source
            .split_once(concat!("pub async fn ", "persist_aabb_tree_if_dirty("))
            .expect("public persist must exist")
            .1
            .split_once(concat!(
                "pub(crate) async fn ",
                "persist_aabb_tree_if_dirty_locked("
            ))
            .expect("locked variant must follow")
            .0;
        assert!(
            public.contains("lock_spatial_serial().await"),
            "公开落盘入口必须先取空间串行锁: {public}"
        );
    }

    // 两个用例都会主动清空进程级脏标记，不能在对方写入与断言之间复位。
    static DIRTY_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn marking_dirty_is_observable() {
        let _guard = DIRTY_TEST_LOCK.lock().await;
        AABB_TREE_DIRTY.store(false, Ordering::SeqCst);
        mark_aabb_tree_dirty();
        assert!(AABB_TREE_DIRTY.swap(false, Ordering::SeqCst));
    }

    #[tokio::test]
    async fn committed_watermarks_schedule_a_snapshot_even_without_geometry() {
        use crate::store_ops::dbnum_state::{
            invalidate_mirrored_on, watermark_committed_on, watermark_revision,
        };

        let _guard = DIRTY_TEST_LOCK.lock().await;
        let other = surrealdb::engine::any::connect("mem://").await.unwrap();
        let before = watermark_revision();
        SNAPSHOT_WATERMARK_REVISION.store(before, Ordering::Release);
        watermark_committed_on(&other, 8000);
        invalidate_mirrored_on(&SUL_DB, 8000);
        assert!(!snapshot_watermarks_changed());

        watermark_committed_on(&SUL_DB, 8000);
        assert!(snapshot_watermarks_changed());
        let publishing = watermark_revision();
        watermark_committed_on(&SUL_DB, 8000);
        SNAPSHOT_WATERMARK_REVISION.store(publishing, Ordering::Release);
        assert!(snapshot_watermarks_changed(), "写盘期间的提交仍需下一轮发布");
        SNAPSHOT_WATERMARK_REVISION.store(watermark_revision(), Ordering::Release);
        assert!(!snapshot_watermarks_changed());
    }

    fn pairs(entries: &[(u32, i32, i32)]) -> WatermarkPairs {
        entries
            .iter()
            .map(|&(dbnum, applied, model)| (dbnum, (applied, model)))
            .collect()
    }

    fn header_with(epoch: u64, at: &str, watermarks: WatermarkPairs) -> SnapshotHeaderInfo {
        SnapshotHeaderInfo {
            format_version: SNAPSHOT_FORMAT_VERSION,
            epoch,
            db_epoch_updated_at: at.into(),
            entries: 42,
            watermarks,
            tree_sha256: "abc123".into(),
            saved_at_unix: 1_755_000_000,
        }
    }

    fn db_with(epoch: u64, at: &str, watermarks: WatermarkPairs) -> DbSpatialFingerprint {
        DbSpatialFingerprint {
            epoch,
            db_epoch_updated_at: at.into(),
            watermarks,
        }
    }

    /// 降级分支键一个不少、file_* 如实为 null、`last_error` 说得出原因。
    #[test]
    fn spatial_tree_status_keeps_its_sixteen_key_shape_in_both_branches() {
        use crate::spatial::state::{SpatialStateSnapshot, SpatialTreeState};

        let header = header_with(7, "d'2026-08-12T00:00:00Z'", pairs(&[(7997, 163, 163)]));
        let db = Ok(db_with(
            7,
            "d'2026-08-12T00:00:00Z'",
            pairs(&[(7997, 163, 163)]),
        ));
        let state = SpatialStateSnapshot {
            state: SpatialTreeState::Ready,
            last_error: None,
            last_rebuild_attempts: 0,
            last_verified_at_unix: Some(1_755_000_000),
            usable_pointer_rows: Some(42),
            invalid_pointer_rows: Some(0),
        };
        let keys = [
            "state",
            "ready",
            "startup_verdict",
            "format_version",
            "entries",
            "usable_pointer_rows",
            "invalid_pointer_rows",
            "file_epoch",
            "db_epoch",
            "drift",
            "snapshot_watermarks",
            "db_watermarks",
            "snapshot_sha256",
            "last_verified_at",
            "last_rebuild_attempts",
            "last_error",
        ];
        let healthy = render_spatial_tree_status(42, Some(&header), &db, "reused", &state);
        let object = healthy.as_object().expect("形状必须是对象");
        assert_eq!(object.len(), keys.len(), "键数漂移: {healthy}");
        for key in keys {
            assert!(object.contains_key(key), "缺键 {key}: {healthy}");
        }
        for retired in [
            "pending",
            "published_version",
            "published_input_files",
            "published_input_sha256",
        ] {
            assert!(!object.contains_key(retired), "退役格 {retired} 不许回来: {healthy}");
        }
        assert_eq!(healthy["state"], "ready");
        assert_eq!(healthy["ready"], true);
        assert_eq!(healthy["drift"], false);
        assert_eq!(healthy["last_error"], serde_json::Value::Null);
        assert_eq!(healthy["startup_verdict"], "reused");
        assert_eq!(healthy["format_version"], SNAPSHOT_FORMAT_VERSION);
        assert_eq!(healthy["snapshot_sha256"], "abc123");
        assert_eq!(healthy["file_epoch"], 7);
        assert_eq!(healthy["db_epoch"], 7);
        assert_eq!(healthy["usable_pointer_rows"], 42);
        assert_eq!(
            healthy["snapshot_watermarks"],
            serde_json::json!({ "7997": [163, 163] }),
            "水位数对渲成 dbnum → [applied, model]: {healthy}"
        );
        assert_eq!(
            healthy["db_watermarks"],
            serde_json::json!({ "7997": [163, 163] })
        );
        let rolled_back = Ok(db_with(
            7,
            "d'2026-08-11T00:00:00Z'",
            pairs(&[(7997, 163, 163)]),
        ));
        let drifted = render_spatial_tree_status(42, Some(&header), &rolled_back, "reused", &state);
        assert_eq!(drifted["drift"], true, "指纹双字段必须都相等: {drifted}");
        let advanced = Ok(db_with(
            7,
            "d'2026-08-12T00:00:00Z'",
            pairs(&[(7997, 165, 163)]),
        ));
        let drifted = render_spatial_tree_status(42, Some(&header), &advanced, "reused", &state);
        assert_eq!(drifted["drift"], true, "水位数对不等必须按漂移报: {drifted}");

        // 诊断失败/头缺失：键一个不少，快照侧如实为 null，last_error 报得出原因，
        let degraded_state = SpatialStateSnapshot {
            state: SpatialTreeState::DegradedReuse,
            last_error: None,
            last_rebuild_attempts: 3,
            last_verified_at_unix: None,
            usable_pointer_rows: None,
            invalid_pointer_rows: None,
        };
        let broken = render_spatial_tree_status(
            0,
            None,
            &Err(anyhow::anyhow!("读取各库水位数对失败")),
            "unknown",
            &degraded_state,
        );
        let broken_object = broken.as_object().expect("降级形状必须是对象");
        assert_eq!(broken_object.len(), keys.len(), "降级分支不许缩键: {broken}");
        assert_eq!(broken["state"], "degraded_reuse");
        assert_eq!(broken["ready"], false);
        assert_eq!(broken["format_version"], serde_json::Value::Null);
        assert_eq!(broken["file_epoch"], serde_json::Value::Null);
        assert_eq!(broken["db_epoch"], serde_json::Value::Null);
        assert_eq!(broken["snapshot_sha256"], serde_json::Value::Null);
        assert_eq!(broken["snapshot_watermarks"], serde_json::Value::Null);
        assert_eq!(broken["db_watermarks"], serde_json::Value::Null);
        assert_eq!(broken["last_rebuild_attempts"], 3);
        assert_eq!(broken["drift"], true, "读不出指纹必须按漂移报: {broken}");
        assert!(
            broken["last_error"]
                .as_str()
                .expect("降级必须报出错误原因")
                .contains("读取各库水位数对失败")
        );
        let with_state_error = SpatialStateSnapshot {
            last_error: Some("指针重建失败: boom".into()),
            ..degraded_state.clone()
        };
        let prioritized = render_spatial_tree_status(
            0,
            None,
            &Err(anyhow::anyhow!("读取各库水位数对失败")),
            "degraded",
            &with_state_error,
        );
        assert!(
            prioritized["last_error"]
                .as_str()
                .expect("必须报错")
                .contains("指针重建失败"),
            "状态簿记的错误必须优先: {prioritized}"
        );
    }

    #[test]
    fn nested_roots_do_not_duplicate_a_shared_box_or_erase_distinct_boxes() {
        let bbox = |i: u32, x: f32| {
            RStarBoundingBox::new(
                parry3d::bounding_volume::Aabb::new([x, 0.0, 0.0].into(), [1.0, 1.0, 1.0].into()),
                RefnoEnum::from(aios_core::RefU64::from_two_nums(24384, i)),
                "BOX".into(),
            )
        };
        let rows = unique_projection_boxes(vec![
            bbox(1, 0.0),
            bbox(2, 0.0),
            bbox(1, -0.0),
            bbox(1, 0.5),
            bbox(1, 0.0),
        ]);
        assert_eq!(rows, vec![bbox(1, 0.0), bbox(2, 0.0), bbox(1, 0.5)]);
    }

    #[test]
    fn repeated_nested_projection_replacement_preserves_all_other_boxes() {
        let make_box = |i: u32, shift: f32| {
            let x = (i % 17) as f32 + shift;
            let y = (i / 17) as f32;
            let bbox = parry3d::bounding_volume::Aabb::new(
                [x, y, 0.0].into(),
                [x + 1.0, y + 1.0, 1.0].into(),
            );
            RStarBoundingBox::new(
                bbox,
                aios_core::RefnoEnum::from(aios_core::RefU64::from_two_nums(24384, i)),
                "BOX".into(),
            )
        };
        for size in [416u32, 2048] {
            let mut tree = AccelerationTree::load((1..=size).map(|i| make_box(i, 0.0)).collect());
            let mut expected = (1..=size)
                .map(|i| (i, make_box(i, 0.0)))
                .collect::<BTreeMap<_, _>>();
            for step in 0..36 {
                let from = step * 11 % (size - 48) + 1;
                let next: Vec<_> = (from..from + 44)
                    .map(|i| {
                        let b = make_box(i, step as f32 / 10.0);
                        expected.insert(i, b.clone());
                        b
                    })
                    .collect();
                let discard = from + 45;
                expected.remove(&discard);
                replace_projection_boxes(
                    &mut tree,
                    &HashSet::from([make_box(discard, 0.0).refno]),
                    next,
                );
                assert_eq!(tree.size(), expected.len());
                assert_eq!(tree.iter().count(), expected.len());
                for entry in expected.values() {
                    assert_eq!(
                        tree.entries_of(entry.refno).as_ref(),
                        std::slice::from_ref(entry)
                    );
                }
            }
        }
    }

    /// 按已提交指针 `select … aabb_d from inst_relate` 回读一遍，再往前则复跑
    /// `update_inst_relate_aabbs_by_refnos(.., true)` 把几何整个重算重写——两条路都
    #[test]
    fn post_persist_convergence_takes_boxes_from_the_projection_not_the_database() {
        let source = include_str!("aabb_tree.rs");
        let body = source
            .split_once(concat!("pub(crate) fn ", "projected_tree_entry("))
            .expect("projected_tree_entry must exist")
            .1
            .split_once(concat!("\n", "/// 空间树自上次写回"))
            .expect("dirty-flag doc must follow").0;
        assert!(
            body.contains("record.world_bounds[0].into()")
                && body.contains("record.world_bounds[1].into()"),
            "盒必须直接取投影记录的 world_bounds: {body}"
        );
        assert!(
            body.contains("replace_projection_boxes(&mut tree, &evict, boxes)"),
            "投影收敛必须同时处理新盒与已删除来源: {body}"
        );
        assert!(
            body.contains("refresh_ready_kind(entries)"),
            "动过树要把 Ready/ReadyEmpty 那一格对齐条目数: {body}"
        );
        for forbidden in [
            "SUL_DB",
            ".query(",
            "inst_relate",
            "get_inst_relate_keys",
            concat!("sync_tree_from_", "committed_pointers"),
            "update_inst_relate_aabbs_by_refnos",
        ] {
            assert!(!body.contains(forbidden), "落库后收敛不得回读库 / 重算几何（{forbidden}）: {body}");
        }
        assert!(
            !source
                .split(concat!("#[cfg(test)]\n", "mod tests"))
                .next().expect("production half").contains(concat!("sync_tree_from_", "committed_pointers")),
            "按已提交指针回读库的树同步已退役，不得回来"
        );
    }

    #[test]
    fn projected_tree_entry_mirrors_world_bounds_and_skips_tubes_and_invalid_boxes() {
        use crate::model::memory_store::{ProjectedShape, ProjectedTube};
        use e3d_io::refno::RefNo;
        use e3d_model::elmodl::GeometryId;
        let record = ProjectedGeometry {
            record_id: "24383_73948".into(),
            geometry_id: GeometryId::Element {
                refno: "24383/73948".into(),
            },
            source_refno: RefNo::new(24383, 73948),
            dbnum: 7997,
            source_sesno: 3,
            noun: "BOX".into(),
            mesh_id: "mesh".into(),
            world_transform: glam::DMat4::IDENTITY,
            world_bounds: [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]],
            ancestors: vec![],
            shape: ProjectedShape::Baked,
            tube: None,
        };
        let entry = projected_tree_entry(&record).expect("正常记录进树");
        assert_eq!(
            entry.refno,
            crate::model_domain::generation_root::refno_from_e3d(record.source_refno).refno()
        );
        assert_eq!(entry.noun, "BOX");
        assert_eq!(entry.aabb.mins, parry3d::math::Point::new(1.0, 2.0, 3.0));
        assert_eq!(entry.aabb.maxs, parry3d::math::Point::new(4.0, 5.0, 6.0));

        let tube = ProjectedGeometry {
            tube: Some(ProjectedTube {
                route_ordinal: 0,
                from: RefNo::new(24383, 1),
                to: RefNo::new(24383, 2),
                invalid: false,
            }),
            ..record.clone()
        };
        assert!(projected_tree_entry(&tube).is_none(), "隐式管身不进树");

        let reversed = ProjectedGeometry { world_bounds: [[4.0, 2.0, 3.0], [1.0, 5.0, 6.0]],..record.clone() };
        assert!(
            projected_tree_entry(&reversed).is_none(),
            "反向盒是空集语义"
        );
        let nan = ProjectedGeometry { world_bounds: [[f32::NAN, 2.0, 3.0], [4.0, 5.0, 6.0]],..record };
        assert!(projected_tree_entry(&nan).is_none(), "NaN 盒不进树");
    }

    /// 若它回到 `manual_update_aabbs` 那条重算路径，每次文件失配的启动都会把
    /// 整个 `inst_relate.aabb` 列重写一遍。回退即红。
    #[test]
    fn pointer_rebuild_reads_only() {
        let source = include_str!("aabb_tree.rs");
        let body = source
            .split_once(concat!("pub async fn ", "rebuild_tree_from_pointers("))
            .expect("rebuild_tree_from_pointers must exist")
            .1
            .split_once(concat!("\n", "#[derive(serde::Deserialize)]"))
            .expect("CountRow must follow").0;
        assert!(
            !body.contains("manual_update_aabbs") && !body.contains("update_inst_relate_aabbs"),
            "指针重建不得重算几何/回写库: {body}"
        );
        assert!(
            body.contains("AccelerationTree::load"),
            "重建必须 bulk-load 整树: {body}"
        );
    }

    /// `DegradedBlocked`（清单不匹配曾经停掉空间消费者——现在不等只是重建的理由）；强制重建
    #[test]
    fn startup_compares_the_snapshot_header_with_the_watermark_pairs_then_rebuilds() {
        let source = include_str!("aabb_tree.rs");
        let wrapper = source
            .split_once(concat!("pub async fn ", "load_project_tree_verified("))
            .expect("load_project_tree_verified must exist")
            .1
            .split_once(concat!("async fn ", "load_project_tree_verified_locked("))
            .expect("locked variant must follow")
            .0;
        assert!(
            wrapper.contains("lock_spatial_serial().await"),
            "启动装载必须持空间串行锁: {wrapper}"
        );
        let body = source
            .split_once(concat!("async fn ", "load_project_tree_verified_locked("))
            .expect("locked loader must exist")
            .1
            .split_once(concat!("async fn ", "rebuild_at_startup_locked("))
            .expect("startup rebuild shell must follow").0;
        assert!(
            body.contains("fixture_preload_requested()"),
            "preloaded 短路必须由显式夹具标记门控，不得盲信「树非空」: {body}"
        );
        assert!(
            body.contains("read_snapshot_for_startup("),
            "默认启动必须先尝试快照: {body}"
        );
        assert!(
            body.contains("read_db_spatial_fingerprint().await"),
            "启动必须读库侧完整指纹（epoch 章 + 各库水位数对）: {body}"
        );
        assert!(
            body.contains("header.matches(&db)"),
            "快照头必须与库侧指纹整体比对: {body}"
        );
        assert!(
            body.contains("force_spatial_rebuild_enabled()") && !body.contains(".is_ok()"),
            "强制重建必须走真值解析，不得回到 is_ok 判定: {body}"
        );
        let fingerprint_at = body
            .find("read_db_spatial_fingerprint().await")
            .expect("checked above");
        let verdict_at = body.rfind("match startup_action(").expect("裁决必须由纯判据函数给出");
        assert!(fingerprint_at < verdict_at, "指纹读取必须发生在裁决之前: {body}");
        for retired in [
            "has_pending_spatial_work",
            "has_collecting_file_rounds",
            "acceptable_published_input_manifests",
            "published_file_input",
            "reconcile_spatial_pending",
            "side_effect_pending",
            "SpatialTreeState::DegradedBlocked",
            "SpatialTreeState::ReplayRequired",
            "published_input_mismatch",
            "file_round_private",
        ] {
            assert!(
                !body.contains(retired),
                "启动判据不得再问已退役的 {retired}（ADR-072 D4/D5）: {body}"
            );
        }
        assert!(
            !body.contains("sync_aabb_tree_with_db") && !body.contains("manual_update_aabbs"),
            "默认启动不得触发条数对账或几何重算重写: {body}"
        );
        let unusable_branch = body
            .split_once("SnapshotReadOutcome::Unusable(")
            .expect("必须处理快照不可用分支").1;
        assert!(
            unusable_branch.contains("return rebuild_at_startup_locked().await"),
            "快照不可用必须自动指针重建: {body}"
        );
        let rebuild_arm = body
            .split_once("StartupAction::Rebuild =>")
            .expect("必须有重建臂").1;
        assert!(
            rebuild_arm.contains("return rebuild_at_startup_locked().await"),
            "快照头与水位数对不等必须走指针重建: {rebuild_arm}"
        );
        assert_eq!(
            body.matches("SpatialTreeState::Degraded").count(),
            1,
            "启动只剩一处降级（读不到指纹 → DegradedReuse）: {body}"
        );
        assert!(body.contains("SpatialTreeState::DegradedReuse"));
    }

    #[test]
    fn startup_action_truth_table() {
        assert_eq!(startup_action(true, true), StartupAction::Reuse);
        assert_eq!(startup_action(true, false), StartupAction::Rebuild);
        assert_eq!(startup_action(false, false), StartupAction::Rebuild);
        assert_eq!(startup_action(false, true), StartupAction::Rebuild);
    }

    #[test]
    fn a_header_matches_only_when_epoch_and_every_watermark_pair_agree() {
        let header = header_with(7, "t7", pairs(&[(7997, 163, 163), (8000, 40, 40)]));
        assert!(header.matches(&db_with(
            7,
            "t7",
            pairs(&[(7997, 163, 163), (8000, 40, 40)])
        )));
        assert_eq!(
            startup_action(
                true,
                header.matches(&db_with(
                    7,
                    "t7",
                    pairs(&[(7997, 163, 163), (8000, 40, 40)])
                ))
            ),
            StartupAction::Reuse
        );
        let mismatches: [(&str, DbSpatialFingerprint); 6] = [
            (
                "数据水位前进",
                db_with(7, "t7", pairs(&[(7997, 165, 163), (8000, 40, 40)])),
            ),
            (
                "模型水位前进",
                db_with(7, "t7", pairs(&[(7997, 163, 165), (8000, 40, 40)])),
            ),
            (
                "回退到水位",
                db_with(7, "t7", pairs(&[(7997, 160, 160), (8000, 40, 40)])),
            ),
            (
                "多了一个库",
                db_with(
                    7,
                    "t7",
                    pairs(&[(7997, 163, 163), (8000, 40, 40), (8001, 1, 1)]),
                ),
            ),
            ("少了一个库", db_with(7, "t7", pairs(&[(7997, 163, 163)]))),
            (
                "epoch 撞值时刻不同",
                db_with(7, "t-old", pairs(&[(7997, 163, 163), (8000, 40, 40)])),
            ),
        ];
        for (why, db) in mismatches {
            assert!(!header.matches(&db), "{why} 必须判不等");
            assert_eq!(
                startup_action(true, header.matches(&db)),
                StartupAction::Rebuild,
                "{why} 必须落到指针重建，而不是 DegradedBlocked"
            );
        }
        assert!(header_with(0, "", pairs(&[])).matches(&db_with(0, "", pairs(&[]))));
    }

    #[test]
    fn pointer_scan_page_sql_pins_the_current_only_scope() {
        let first = render_pointer_scan_page(None, 5000);
        assert!(
            first.contains("FROM inst_relate WHERE"),
            "首页从表头扫: {first}"
        );
        assert!(
            first.contains("!type::is::array(record::id(id))"),
            "必须排除版本化数组 id 行: {first}"
        );
        assert!(
            first.contains("in.deleted != true"),
            "必须排除软删元素: {first}"
        );
        assert!(
            first.contains("world_trans_d != none AND aabb_d != none"),
            "进树前提与刷新层一致: {first}"
        );
        assert!(first.contains("LIMIT 5000"), "{first}");
        assert!(
            !first.to_lowercase().contains(" start "),
            "不得回到 LIMIT/START 分页（每页从头数 = O(n²) + 页间写入漏/重）: {first}"
        );

        let paged = render_pointer_scan_page(Some("8000_123"), 100);
        assert!(
            paged.contains("FROM inst_relate:⟨8000_123⟩.."),
            "游标页必须走 record-range 区间: {paged}"
        );
        assert!(paged.contains("LIMIT 100"), "{paged}");
    }

    #[test]
    fn aabb_usability_rejects_nan_inf_and_reversed_ranges() {
        let boxed = |mins: [f32; 3], maxs: [f32; 3]| {
            parry3d::bounding_volume::Aabb::new(mins.into(), maxs.into())
        };
        assert!(aabb_is_usable(&boxed([0.0, 0.0, 0.0], [1.0, 1.0, 1.0])));
        assert!(aabb_is_usable(&boxed([1.0, 1.0, 1.0], [1.0, 1.0, 1.0])), "零体积盒（点）合法");
        assert!(!aabb_is_usable(&boxed(
            [f32::NAN, 0.0, 0.0],
            [1.0, 1.0, 1.0]
        )));
        assert!(!aabb_is_usable(&boxed(
            [0.0, 0.0, 0.0],
            [f32::INFINITY, 1.0, 1.0]
        )));
        assert!(!aabb_is_usable(&boxed([2.0, 0.0, 0.0], [1.0, 1.0, 1.0])), "反向范围是空集语义");
    }

    /// 换树/发布在串行锁内按序、漂移重试有界、耗尽落 DegradedBlocked。回退即红。
    #[test]
    fn rebuild_protocol_reads_outside_and_swaps_inside_the_serial_lock() {
        let source = include_str!("aabb_tree.rs");
        let body = source
            .split_once(concat!("async fn ", "rebuild_tree_from_pointers_driver("))
            .expect("rebuild driver must exist")
            .1
            .split_once(concat!("\n", "/// 一次全量指针扫描的产物"))
            .expect("scan struct doc follows").0;
        let before_at = body.find("let stamp_before").expect("扫描前必须读 stamp");
        let scan_at = body.find("scan_usable_pointers()").expect("必须走统一扫描");
        let lock_at = body
            .find("lock_spatial_serial().await")
            .expect("换树段必须持串行锁");
        let after_at = body.find("let stamp_after").expect("锁内必须复读 stamp");
        let swap_at = body
            .find("AccelerationTree::load")
            .expect("必须 bulk-load 换树");
        let publish_at = body
            .find("persist_project_tree_now()")
            .expect("必须发布快照");
        assert!(
            before_at < scan_at && scan_at < lock_at,
            "stamp_before 在扫描前、分页读在锁外: {body}"
        );
        assert!(
            lock_at < after_at && after_at < swap_at && swap_at < publish_at,
            "stamp 复核与换树/发布必须在锁内按序: {body}"
        );
        assert!(
            body.contains("REBUILD_MAX_ATTEMPTS"),
            "漂移重试必须有界: {body}"
        );
        assert!(
            body.contains("DegradedBlocked"),
            "耗尽必须落 DegradedBlocked: {body}"
        );
        assert!(
            !body.contains("persist_aabb_tree"),
            "重建不得经公共落盘入口发布（发布门不认 Rebuilding）: {body}"
        );
    }

    #[test]
    fn fingerprint_match_requires_both_epoch_fields() {
        let header = |epoch: u64, at: &str| header_with(epoch, at, pairs(&[]));
        let db = |epoch: u64, at: &str| db_with(epoch, at, pairs(&[]));
        assert!(header(3, "t3").matches(&db(3, "t3")));
        assert!(!header(3, "t-old").matches(&db(3, "t3")));
        assert!(!header(3, "").matches(&db(3, "t3")));
        assert!(header(0, "").matches(&db(0, "")));
    }

    #[test]
    fn force_rebuild_only_accepts_truthy_values() {
        use std::ffi::OsStr;

        assert!(!force_spatial_rebuild_flag(None), "unset 必须关闭");
        for off in ["", "  ", "0", "false", "no", "off", "FALSE", " Off "] {
            assert!(!force_spatial_rebuild_flag(Some(OsStr::new(off))), "明确假值必须关闭: {off:?}");
        }
        for on in ["1", "true", "yes", "on", "TRUE", " On "] {
            assert!(force_spatial_rebuild_flag(Some(OsStr::new(on))), "明确真值必须打开: {on:?}");
        }
        for junk in ["2", "rebuild", "开"] {
            assert!(!force_spatial_rebuild_flag(Some(OsStr::new(junk))), "认不出的值必须按关闭处理: {junk:?}");
        }
    }

    #[test]
    fn fingerprint_is_read_before_the_file_is_written() {
        let source = include_str!("aabb_tree.rs");
        let body = source
            .split_once(concat!("async fn ", "persist_project_tree_now("))
            .expect("persist_project_tree_now must exist")
            .1
            .split_once(concat!("pub async fn ", "persist_aabb_tree_if_dirty("))
            .expect("dirty persist must follow").0;
        let stamp_at = body
            .find("read_db_spatial_fingerprint().await")
            .expect("盖章前必须读库侧完整指纹");
        let serialize_at = body
            .find("GLOBAL_AABB_TREE.read().await")
            .expect("必须序列化内存树");
        let write_at = body.find("write_file_atomic(").expect("必须原子写快照文件");
        assert!(stamp_at < serialize_at && serialize_at < write_at, "指纹必须在序列化树、写文件之前读: {body}");
        assert!(
            body.contains("watermarks: fingerprint.watermarks"),
            "快照头必须记下各库水位数对: {body}"
        );
        let legacy_cleanup_at = body
            .find("remove_legacy_tree_files()")
            .expect("发布后必须清旧格式文件");
        assert!(write_at < legacy_cleanup_at, "旧文件只能在快照写成之后删: {body}");
    }

    #[tokio::test]
    async fn convergence_evicts_sources_without_a_usable_box_and_reconciled_sources() {
        fn bbox(seq: u32, min: f32, max: f32) -> RStarBoundingBox {
            RStarBoundingBox::new(
                parry3d::bounding_volume::Aabb::new(
                    parry3d::math::Point::new(min, min, min),
                    parry3d::math::Point::new(max, max, max),
                ),
                RefnoEnum::from(format!("4000000009/{seq}").as_str()),
                "BOX".to_string(),
            )
        }
        let refno = |seq: u32| RefnoEnum::from(format!("4000000009/{seq}").as_str());
        let _guard = DIRTY_TEST_LOCK.lock().await;
        // 本用例独占这一组 refno（4000000009/*），与同进程其它用例不撞。
        {
            let mut tree = GLOBAL_AABB_TREE.write().await;
            tree.sync_refnos(vec![bbox(1, 0.0, 1.0), bbox(2, 0.0, 1.0), bbox(3, 0.0, 1.0),]);
        }
        AABB_TREE_DIRTY.store(false, Ordering::SeqCst);

        // 1 换了新盒；2 是刷新来源但投影里没有可用盒（盒无效被 projected_tree_entry 滤掉）；
        let synced = converge_tree_after_persist(
            &[refno(1), refno(2)],
            vec![bbox(1, 10.0, 11.0)],
            &[refno(3)],
        )
        .await;
        assert_eq!(synced, 1);
        assert!(AABB_TREE_DIRTY.load(Ordering::SeqCst), "动过树必须置脏");

        let tree = GLOBAL_AABB_TREE.read().await;
        let entries_of = |seq: u32| {
            tree.iter()
                .filter(|entry| entry.refno == refno(seq).refno())
                .cloned()
                .collect::<Vec<_>>()
        };
        assert_eq!(entries_of(1), vec![bbox(1, 10.0, 11.0)], "换新盒，旧盒不堆叠");
        assert!(entries_of(2).is_empty(), "没有可用盒的刷新来源必须摘树");
        assert!(entries_of(3).is_empty(), "被对账掉的来源必须摘树");
        drop(tree);
        GLOBAL_AABB_TREE
            .write()
            .await
            .remove_by_refnos(&HashSet::from([refno(1).refno()]));
    }

    #[test]
    fn snapshot_index_preserves_iteration_order_and_duplicate_boxes() {
        let mut boxes = Vec::new();
        for i in 0..128u64 {
            let x = (i * 37 % 128) as f32;
            boxes.push(RStarBoundingBox {
                refno: aios_core::RefU64(if i == 127 { u64::MAX } else { i / 2 }),
                noun: "BOX".to_string(),
                aabb: parry3d::bounding_volume::Aabb::new(
                    [x, 0., 0.].into(),
                    [x + 1., 1., 1.].into(),
                ),
            });
        }
        let tree = AccelerationTree::load(boxes);
        let mut restored: AccelerationTree =
            bincode::deserialize(&bincode::serialize(&tree).unwrap()).unwrap();
        assert!(matches!(
            restored.entries_of(aios_core::RefU64(0)),
            std::borrow::Cow::Owned(_)
        ));
        restore_snapshot_index(&mut restored);
        assert!(restored.iter().eq(tree.iter()));
        for id in (0..=64).chain([u64::MAX]) {
            let refno = aios_core::RefU64(id);
            let found = restored.entries_of(refno);
            assert!(matches!(found, std::borrow::Cow::Borrowed(_)));
            assert!(found.iter().eq(tree.iter().filter(|entry| entry.refno == refno)));
        }
        let mut empty = AccelerationTree::default();
        restore_snapshot_index(&mut empty);
        assert!(empty.is_empty());
    }

    #[test]
    fn deserialized_tree_self_heals_its_refno_index() {
        fn bbox(seq: u64, min: f32, max: f32) -> RStarBoundingBox {
            RStarBoundingBox::new(
                parry3d::bounding_volume::Aabb::new(
                    parry3d::math::Point::new(min, min, min),
                    parry3d::math::Point::new(max, max, max),
                ),
                RefnoEnum::from(format!("4000000001/{seq}").as_str()),
                "BOX".to_string(),
            )
        }
        let tree = AccelerationTree::load(vec![bbox(1, 0.0, 10.0), bbox(2, 20.0, 30.0)]);
        let bytes = bincode::serialize(&tree).expect("serialize");
        let mut restored: AccelerationTree = bincode::deserialize(&bytes).expect("deserialize");

        let stale = restored.sync_refnos(vec![bbox(1, 100.0, 110.0)]);
        assert_eq!(stale.len(), 1, "反向索引必须自愈，否则旧盒删不中");
        assert_eq!(restored.size(), 2, "同一 refno 不允许堆叠历史包围盒");
    }

    /// 快照编解码矩阵：round-trip 全过（含各库水位数对）；截断、错项目、错 namespace、
    /// 哈希/载荷篡改、条目数篡改、格式版本不符（含上一代 V3）——任何一环失败都必须整体
    #[test]
    fn snapshot_validation_matrix() {
        fn bbox(seq: u64, min: f32, max: f32) -> RStarBoundingBox {
            RStarBoundingBox::new(
                parry3d::bounding_volume::Aabb::new(
                    parry3d::math::Point::new(min, min, min),
                    parry3d::math::Point::new(max, max, max),
                ),
                RefnoEnum::from(format!("4000000001/{seq}").as_str()),
                "BOX".to_string(),
            )
        }
        let tree = AccelerationTree::load(vec![bbox(1, 0.0, 10.0), bbox(2, 20.0, 30.0)]);
        let tree_bytes = bincode::serialize(&tree).expect("serialize tree");
        let snapshot = SpatialTreeSnapshot {
            format_version: SNAPSHOT_FORMAT_VERSION,
            project: "AMS".into(),
            namespace: "1516".into(),
            epoch: 42,
            db_epoch_updated_at: "d'2026-08-12T00:00:00Z'".into(),
            watermarks: pairs(&[(7997, 163, 163), (8000, 40, 38)]),
            entries: 2,
            usable_pointer_rows: 2,
            invalid_pointer_rows: 0,
            tree_sha256: sha256_hex(&tree_bytes),
            saved_at_unix: 1_755_000_000,
            tree_bytes,
        };
        let bytes = encode_snapshot(&snapshot).expect("encode");

        let (decoded, restored) = decode_snapshot(&bytes, "AMS", "1516").expect("round-trip");
        assert_eq!(decoded.epoch, 42);
        assert_eq!(decoded.db_epoch_updated_at, "d'2026-08-12T00:00:00Z'");
        assert_eq!(
            decoded.watermarks,
            pairs(&[(7997, 163, 163), (8000, 40, 38)]),
            "各库水位数对必须原样往返"
        );
        assert_eq!(restored.size(), 2, "树载荷必须完整还原");
        for entry in tree.iter() {
            assert!(matches!(
                restored.entries_of(entry.refno),
                std::borrow::Cow::Borrowed(_)
            ), "快照首批查询不能逐个扫描整树");
        }

        assert!(
            decode_snapshot(&bytes[..bytes.len() / 2], "AMS", "1516").is_err(),
            "截断文件必须拒绝"
        );
        assert!(decode_snapshot(&bytes, "OTHER", "1516").err().expect("错项目必须拒绝").to_string().contains("项目"));
        assert!(
            decode_snapshot(&bytes, "AMS", "9999")
                .err()
                .expect("错 namespace 必须拒绝")
                .to_string()
                .contains("namespace"),
        );
        let mut hash_tamper = snapshot.clone();
        hash_tamper.tree_sha256 = sha256_hex(b"not the payload");
        let tampered = encode_snapshot(&hash_tamper).expect("encode tampered");
        assert!(
            decode_snapshot(&tampered, "AMS", "1516")
                .err()
                .expect("哈希失配必须拒绝")
                .to_string()
                .contains("哈希失配"),
        );
        let mut payload_tamper = snapshot.clone();
        payload_tamper.tree_bytes[0] ^= 0xFF;
        let tampered = encode_snapshot(&payload_tamper).expect("encode tampered");
        assert!(
            decode_snapshot(&tampered, "AMS", "1516").is_err(),
            "载荷被翻位必须拒绝（哈希兜底）"
        );
        let mut entries_tamper = snapshot.clone();
        entries_tamper.entries = 3;
        let tampered = encode_snapshot(&entries_tamper).expect("encode tampered");
        assert!(
            decode_snapshot(&tampered, "AMS", "1516")
                .err()
                .expect("条目数失配必须拒绝")
                .to_string()
                .contains("条目数"),
        );

        for stale_version in [1, 3] {
            let mut version_tamper = snapshot.clone();
            version_tamper.format_version = stale_version;
            let tampered = encode_snapshot(&version_tamper).expect("encode tampered");
            assert!(
                decode_snapshot(&tampered, "AMS", "1516")
                    .err().expect("格式版本不符必须拒绝").to_string().contains("版本"),
                "上一代快照（V{stale_version}）没有水位数对，必须按不可用重建"
            );
        }
    }

    #[test]
    fn an_unusable_snapshot_never_falls_back_to_the_legacy_files() {
        let source = include_str!("aabb_tree.rs");
        let body = source
            .split_once("fn read_snapshot_for_startup(")
            .expect("read_snapshot_for_startup must exist")
            .1
            .split_once("库侧空间版本号所在的固定记录")
            .expect("epoch 段随后").0;
        assert!(
            body.contains("SnapshotReadOutcome::Unusable"),
            "校验失败必须判不可用: {body}"
        );
        for legacy in [
            "read_project_tree_file",
            "read_tree_meta",
            "TreeFileMeta",
            "Legacy",
        ] {
            assert!(!body.contains(legacy), "不得再读旧格式树文件（{legacy}）: {body}");
        }
        let production = source
            .split(concat!("#[cfg(test)]\n", "mod tests"))
            .next().expect("production half");
        assert!(
            production.contains("fn remove_legacy_tree_files()"),
            "旧格式文件仍要在快照发布后清掉"
        );
    }

    #[test]
    fn epoch_bump_targets_the_singleton_record() {
        let sql = render_spatial_epoch_bump();
        assert!(sql.contains(SPATIAL_EPOCH_ID), "必须写固定记录: {sql}");
        assert!(sql.contains("(value?:0) + 1"), "必须缺省 0 自增一: {sql}");
    }

    /// 仓级钉（2026-08-12 审查修复计划 P2）：`GLOBAL_AABB_TREE` 的写入点必须
    #[test]
    fn tree_write_sites_stay_on_the_audited_whitelist() {
        fn collect(dir: &std::path::Path, root: &std::path::Path, hits: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).expect("read src dir") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    collect(&path, root, hits);
                } else if path.extension().is_some_and(|ext| ext == "rs")
                    && std::fs::read_to_string(&path)
                        .expect("read source file")
                        .contains("GLOBAL_AABB_TREE.write()")
                {
                    hits.push(
                        path.strip_prefix(root)
                            .expect("under src")
                            .to_string_lossy()
                            .replace('\\', "/"),
                    );
                }
            }
        }

        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut hits = Vec::new();
        collect(&root, &root, &mut hits);
        hits.sort();

        let whitelist = [
            "runtime_exec/delete_helper.rs",
            "spatial/aabb_refresh.rs",
            "spatial/aabb_tree.rs",
        ]
        .iter()
        .map(|path| path.to_string())
        .collect::<Vec<_>>();
        assert_eq!(
            hits, whitelist,
            "GLOBAL_AABB_TREE 的写入点集合变了。新增写点：先满足「变更与 epoch bump/\
             意图行同事务、成功后才动树、动完标脏」并配源码钉，再进白名单；移除写点：\
             把文件从白名单摘掉"
        );
    }

}
