//! e3d-io 净窗口收集器：数据面增量窗口的默认底座（替代 old-pdms-io `net_window::collect_net_window`）。
//! 出处：`docs/plans/2026-09-03-old-pdms-io-retirement-inventory.md` §A / §8（阶段 4–5，T401→T403→T406）。
//! 口径与旧收集器相同——**净窗口**：`IndexDiff(base@S, target@T)` 给出每个 refno 的净三态，
//! 再按两端记录版本合成与旧路径**同形状**的操作流 `BTreeMap<sesno, Vec<EleOperationData>>`，
//!   ams7999 45→46 上幻删两个活元素、漏掉 22 个新建元素；这里不复刻它。
//! * 元素属性经 [`direct_attmap::to_named_attmap`] 转成生成链形状。e3d-io 的物理
//!   ——与旧 `allowed_ignored_final` 同一条闸。

use std::collections::{BTreeMap, HashMap};
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use aios_core::pdms_types::*;
use aios_core::{NamedAttrMap, RefU64Vec};
use e3d_io::db_element::{DbFilePin, DbSet, template_file_for};
use e3d_io::index::{IndexCandidate, IndexCursor, RecordPosition};
use e3d_io::record::descriptor::{AttributeExtractionStatus, ElementExtraction};
use e3d_io::record::explicit::{ExplicitAttribute, ExplicitValue};
use e3d_io::refno::RefNo;
use e3d_io::session::{DbView, SessionSelector};

use aios_e3d_record::db_file_header::SessionStamp;
use aios_e3d_record::direct_attmap::{self, DirectAttrError};
use super::direct_store::DirectSchema;
use aios_e3d_record::ele_data::EleData;
use super::ele_ops::{EleOperationData, EleOperationDetail, diff_ele_data};
use aios_e3d_record::frozen_source::FrozenSource;

/// 终稿解码失败但被容忍跳过的记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredFinalRecord {
    pub refno: RefU64,
    pub noun: String,
    pub reason: String,
}

/// refno 复用：同一 refno 在 base 是一种 noun、在 target 是另一种。终稿按 `Add` 写新 noun 行，
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetiredTypeRow {
    pub refno: RefU64,
    pub old_noun: String,
    pub new_noun: String,
}

impl RetiredTypeRow {
    /// 删旧 noun 行的语句（`{noun}:{id}` 与 `to_surql` 的 id 形制相同）。
    pub fn delete_statement(&self, id: &str) -> String {
        format!("DELETE {}:{};", self.old_noun, id)
    }
}

/// 差分与合成的统计，随回执透出。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowStats {
    pub base_sesno: Option<u32>,
    pub target_sesno: u32,
    pub candidates: usize,
    pub inserted: usize,
    pub deleted: usize,
    pub modified: usize,
    pub pages_read: u64,
    pub elapsed_ms: u128,
}

/// 一次净窗口收集的产物。
#[derive(Debug)]
pub struct NetWindowOutcome {
    /// 收集时冻住的文件世代与目标会话；持久化前必须复核。
    pub frozen: FrozenSource,
    /// 与旧收集器同形状的操作流（每 refno 恰一条，挂 last-touch 会话）。
    pub window: BTreeMap<u32, Vec<EleOperationData>>,
    /// 必须进回执的收集警告——静默失效是最高级别缺陷，调用方不得丢弃。
    pub warnings: Vec<String>,
    /// 记录位置变了但内容逐字段相同（原样重写换页）的条目数。
    pub unchanged_rewrites: usize,
    /// attlib 缺名跳过的终稿数。
    pub unparseable_finals: usize,
    pub ignored_finals: Vec<IgnoredFinalRecord>,
    /// refno 复用条目：终稿已按 `Add` 进 `window`，旧 noun 行由调用方按此删除。
    pub retired_type_rows: Vec<RetiredTypeRow>,
    /// 被删元素在窗口基侧（`DbSet@S`）的完整状态：墓碑 `pe` 行从它渲染、旧 noun 行按它的 noun
    pub tombstones: HashMap<RefU64, EleData>,
    pub stats: WindowStats,
}

/// 窗口两端锚点（纯函数）：base = 起点前最近会话，target = ≤ 终点的最近会话。
pub fn resolve_window_anchors(
    chain: &[SessionStamp],
    start: i32,
    end: i32,
) -> anyhow::Result<(Option<u32>, u32)> {
    anyhow::ensure!(start >= 1, "窗口起点必须 ≥ 1，得到 {start}");
    anyhow::ensure!(start <= end, "非法窗口 {start}..={end}");
    let max_sesno = chain
        .iter()
        .map(|stamp| stamp.sesno)
        .max()
        .ok_or_else(|| anyhow::anyhow!("文件里没有任何会话页"))?;
    anyhow::ensure!(
        end <= max_sesno as i32,
        "窗口终点 {end} 超出文件最新会话 {max_sesno}，不猜——先确认窗口与文件是同一来源"
    );
    let target_sesno = chain
        .iter()
        .map(|stamp| stamp.sesno)
        .filter(|sesno| (*sesno as i64) <= end as i64)
        .max()
        .ok_or_else(|| anyhow::anyhow!("窗口终点 {end} 之前没有任何会话"))?;
    let base_sesno = chain
        .iter()
        .map(|stamp| stamp.sesno)
        .filter(|sesno| (*sesno as i64) < start as i64)
        .max();
    Ok((base_sesno, target_sesno))
}

/// 水位会话可能已被 MERGE CHANGES 并入邻会话而不再留存（CT-W6）：返回链上
/// 「不晚于 `sesno` 的最近留存会话」。`sesno` 本身留存时返回自身；它比最早留存
/// 会话还旧时 `None`——退化形状由调用方决定，这里不猜。
pub fn retained_sesno_at_or_before(chain: &[SessionStamp], sesno: u32) -> Option<u32> {
    chain
        .iter()
        .map(|stamp| stamp.sesno)
        .filter(|n| *n <= sesno)
        .max()
}

/// 页号 → 写下它的会话（old-pdms-io `PdmsIO::get_sesno(pgno)` 的替身）。
pub struct PageSessions {
    ends: Vec<(u32, u32)>,
}

impl PageSessions {
    pub fn from_chain(chain: &[SessionStamp]) -> Self {
        let mut ends: Vec<(u32, u32)> = chain
            .iter()
            .map(|stamp| (stamp.end_pgno, stamp.sesno))
            .collect();
        ends.sort_unstable();
        Self { ends }
    }

    pub fn sesno_of_page(&self, pgno: u32) -> Option<u32> {
        let at = self.ends.partition_point(|(end, _)| *end < pgno);
        self.ends.get(at).map(|(_, sesno)| *sesno)
    }
}

/// 打开一个钉住会话的单库 `DbSet`（模板与 attlib 来自 `AIOS_E3D_TEMPLATE_DIR`）。
pub fn open_pinned_set(
    schema: &DirectSchema,
    file: &Path,
    db_type: &str,
    sesno: u32,
) -> anyhow::Result<Arc<DbSet>> {
    let set = Arc::new(DbSet::new(schema.shared_attlib()));
    let template = template_file_for(schema.template_dir(), db_type)
        .map_err(|error| anyhow::anyhow!("库类型 {db_type} 找不到模板: {error}"))?;
    set.add_db(DbFilePin {
        file: file.to_path_buf(),
        template,
        db_type: Some(db_type.to_string()),
        sesno: Some(sesno),
    })
    .map_err(|error| {
        anyhow::anyhow!(
            "以会话 {sesno} 钉住 {}（{db_type}）失败: {error}",
            file.display()
        )
    })?;
    Ok(set)
}

/// 终稿 / 基版本解析为什么没成。
#[derive(Debug)]
enum ElementReadError {
    /// attlib 反不出 noun 名字——AVEVA 自己也认不出这种记录，是唯一可容忍的一类。
    UnnamedNoun {
        noun_hash: u32,
    },
    /// 文件里的存储形状与语义声明对不上——按错的读法解出来的数字长得和对的一样，必须阻断。
    ShapeConflict {
        noun: String,
        conflicts: Vec<String>,
    },
    Other(anyhow::Error),
}

impl std::fmt::Display for ElementReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnnamedNoun { noun_hash } => {
                write!(f, "noun 哈希 {noun_hash:#x} 在 attlib 里反不出名字")
            }
            Self::ShapeConflict { noun, conflicts } => write!(
                f,
                "noun {noun} 有 {} 个属性的文件存储形状与语义声明对不上：{}",
                conflicts.len(),
                conflicts.join("、")
            ),
            Self::Other(error) => write!(f, "{error:#}"),
        }
    }
}

/// 把一端 `DbSet` 上的一个元素读成数据面消费的 `EleData`。
/// 隐式 / 显式 / UDA 三个命名空间按 e3d-io 描述符的状态分拣（`DecodedExplicit` → 显式；
/// **只带文件里真存了的属性**（[`is_persisted`]）：e3d-io 会替没存过值的显式属性补模板 /
/// 在 target 端被显式设置时，会被差分成「隐式删一个 + 显式加一个」——同一列在一条 MERGE
/// 里既置空又赋值。db8000 24→25 的 EQUI `24384/24778`（`CACHID` "" → "1"）就是这个现场。
fn read_element(set: &Arc<DbSet>, refno: RefNo) -> Result<EleData, ElementReadError> {
    read_element_with_catalog(set, refno, None)
}

fn read_element_with_catalog(
    set: &Arc<DbSet>,
    refno: RefNo,
    uda_catalog: Option<&e3d_io::uda_catalog::UdaCatalog>,
) -> Result<EleData, ElementReadError> {
    let element = set.element(refno);
    let parsed = element
        .parsed()
        .map_err(|error| ElementReadError::Other(anyhow::anyhow!("{error}")))?;
    let mut extraction = element
        .extraction()
        .map_err(|error| ElementReadError::Other(anyhow::anyhow!("{error}")))?;
    // DbSet already materializes its own catalog during extraction.
    if let Some(catalog) = uda_catalog
        && set.uda_catalog().is_none()
    {
        catalog.materialize_for_element(Arc::make_mut(&mut extraction), &parsed.explicit_attributes);
    }
    let attrs = direct_attmap::to_named_attmap(&extraction, set.attlib()).map_err(|error| match error {
        DirectAttrError::UnnamedNoun { noun_hash, .. } => {
            ElementReadError::UnnamedNoun { noun_hash }
        }
    })?;
    if !attrs.shape_conflicts.is_empty() {
        return Err(ElementReadError::ShapeConflict {
            noun: extraction.noun_name.clone().unwrap_or_default(),
            conflicts: attrs
                .shape_conflicts
                .iter()
                .map(|conflict| {
                    format!(
                        "{}（文件 {}，声明 {}）",
                        conflict.name, conflict.found, conflict.declared
                    )
                })
                .collect(),
        });
    }
    let children = parsed.members.iter().copied().map(refu64).collect();
    let mut data = assemble_ele_data(&extraction, attrs.map, children);
    if uda_catalog.is_none() && set.uda_catalog().is_none() {
        // A pinned single-DB read only has the system template. Project UDAs
        // live in the explicit tail and have no descriptor in that template.
        append_stored_udas(&mut data.whole_attmap.uda_atts, &parsed.explicit_attributes);
    }
    Ok(data)
}

/// Preserve the on-disk key for the batch's UdaKeyMap. No dictionary defaults
/// or guesses from element names are allowed into the persisted change set.
fn append_stored_udas(out: &mut Vec<ExplicitAttr>, explicit: &[ExplicitAttribute]) {
    for attr in explicit.iter().filter(|a| a.is_uda) {
        if out.iter().any(|item| item.hash_val == attr.hash as i32) {
            continue;
        }
        if let Some(value) = physical_uda(&attr.value) {
            out.push(ExplicitAttr {
                name: format!(":UDA:{:08x}", attr.hash),
                value,
                is_uda: true,
                hash_val: attr.hash as i32,
            });
        }
    }
}

// UDA values are literal data. Display normalization drops non-ASCII-only
// strings and padding. Both the dictionary and the frozen reader must agree.
fn stored_uda_value(
    value: &e3d_io::record::descriptor::DescriptorValue,
) -> Option<aios_core::NamedAttrValue> {
    use aios_core::NamedAttrValue;
    use e3d_io::record::descriptor::DescriptorValue as D;
    match value {
        D::Text(text) => Some(NamedAttrValue::StringType(text.clone())),
        D::TextList(items) => Some(NamedAttrValue::StringArrayType(items.clone())),
        _ => direct_attmap::natural_value(value),
    }
}

fn physical_uda(value: &ExplicitValue) -> Option<aios_core::NamedAttrValue> {
    use e3d_io::record::descriptor::DescriptorValue as D;
    use ExplicitValue as E;
    stored_uda_value(&match value {
        E::Integer(v) => D::Int(*v),
        E::Real(v) => D::Real(*v),
        E::Bool(v) => D::Bool(*v),
        E::Text(v) => D::Text(v.clone()),
        E::RefNo(v) => D::RefNo(*v),
        E::IntArray(v) => D::IntArray(v.clone()),
        E::RealArray(v) => D::RealArray(v.clone()),
        E::RefNoArray(v) => D::RefNoArray(v.clone()),
        E::TextList(v) => D::TextList(v.clone()),
        E::RawWords(v) => D::RawWords(v.clone()),
    })
}

/// 在冻结源钉住的会话上直读一个元素——与生产收集器同一条读法（`open_pinned_set` → [`read_element`]），
pub fn read_element_at(frozen: &FrozenSource, refno: RefU64) -> anyhow::Result<EleData> {
    frozen
        .verify_path_identity()
        .map_err(|error| anyhow::anyhow!("冻结文件身份校验失败: {error:#}"))?;
    let schema = DirectSchema::shared()?;
    let set = open_pinned_set(
        schema.as_ref(),
        frozen.path(),
        frozen.db_type(),
        frozen.target_sesno(),
    )?;
    read_element(&set, refno_of(refno)).map_err(|error| {
        anyhow::anyhow!(
            "库文件里找不到元素 {}（会话 ≤ {}）或读不出来: {error}",
            aios_core::RefnoEnum::from(refno).to_pdms_str(),
            frozen.target_sesno()
        )
    })
}

/// 在一个钉住会话的 `DbSet` 上读一个元素的数据面终态。生产窗口走 [`collect_net_window`]，
/// 元素在该会话不存在给 `Ok(None)`；解得出记录但数据面拒收（attlib 反不出 noun、存储形状冲突）给 `Err`。
pub fn read_ele_data(set: &Arc<DbSet>, refno: RefU64) -> anyhow::Result<Option<EleData>> {
    let target = refno_of(refno);
    let exists = set
        .element(target)
        .exists()
        .map_err(|error| anyhow::anyhow!("查 {refno} 是否存在失败: {error}"))?;
    if !exists {
        return Ok(None);
    }
    read_element(set, target)
        .map(Some)
        .map_err(|error| anyhow::anyhow!("读 {refno} 失败: {error}"))
}

/// Read the same terminal data row while resolving actual UDA values through
pub fn read_ele_data_with_uda_catalog(
    set: &Arc<DbSet>,
    refno: RefU64,
    catalog: &e3d_io::uda_catalog::UdaCatalog,
) -> anyhow::Result<Option<EleData>> {
    let target = refno_of(refno);
    let exists = set
        .element(target)
        .exists()
        .map_err(|error| anyhow::anyhow!("查 {refno} 是否存在失败: {error}"))?;
    if !exists {
        return Ok(None);
    }
    read_element_with_catalog(set, target, Some(catalog))
        .map(Some)
        .map_err(|error| anyhow::anyhow!("读 {refno} 失败: {error}"))
}

/// 这个属性的值是文件里存着的（隐式区槽位 / 显式流条目），而不是 e3d-io 补的默认值或推导值。
fn is_persisted(status: &AttributeExtractionStatus) -> bool {
    matches!(
        status,
        AttributeExtractionStatus::Decoded | AttributeExtractionStatus::DecodedExplicit
    )
}

fn assemble_ele_data(
    extraction: &ElementExtraction,
    merged: NamedAttrMap,
    children: Vec<RefU64>,
) -> EleData {
    let mut implicit = NamedAttrMap::default();
    let mut explicit = NamedAttrMap::default();
    let mut uda_atts: Vec<ExplicitAttr> = Vec::new();
    let mut explicit_names: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut unpersisted_names: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for attribute in &extraction.attributes {
        if attribute.status == AttributeExtractionStatus::DecodedExplicit {
            explicit_names.insert(attribute.name.as_str());
        }
        if !is_persisted(&attribute.status) {
            unpersisted_names.insert(attribute.name.as_str());
        }
    }
    for (name, value) in merged.map {
        let identity = matches!(name.as_str(), "REFNO" | "OWNER" | "TYPE");
        if !identity && unpersisted_names.contains(name.as_str()) {
            continue;
        }
        if explicit_names.contains(name.as_str()) && !identity {
            explicit.insert(name, value);
        } else {
            implicit.insert(name, value);
        }
    }
    for attribute in &extraction.attributes {
        if !attribute.name.starts_with(':') || !is_persisted(&attribute.status) {
            continue;
        }
        let Some(value) = attribute.value.as_ref() else {
            continue;
        };
        let Some(value) = stored_uda_value(value) else {
            continue;
        };
        uda_atts.push(ExplicitAttr {
            name: attribute.name.clone(),
            value,
            is_uda: true,
            hash_val: attribute.hash as i32,
        });
    }
    if extraction.noun_name.as_deref() == Some("UDA") {
        // STUDNA is the static dictionary name. Dynamic definitions instead
        // carry DYUDNA. Consumers follow ATT_UDA.udas.u.UDNA in both cases.
        use aios_core::NamedAttrValue::StringType;
        if let Some(name) = dictionary_name(&explicit, &implicit) {
            implicit.map.insert("UDNA".to_owned(), StringType(name));
        }
    }
    let name = implicit
        .get_name()
        .or_else(|| explicit.get_name())
        .unwrap_or_default();
    EleData {
        refno: refu64(extraction.refno),
        owner: refu64(extraction.owner),
        noun: extraction.noun_hash,
        whole_attmap: WholeAttMap {
            attmap: implicit,
            explicit_attmap: explicit,
            uda_atts,
        },
        children: RefU64Vec(children),
        name,
    }
}

fn dictionary_name(explicit: &NamedAttrMap, implicit: &NamedAttrMap) -> Option<String> {
    ["STUDNA", "DYUDNA"].into_iter().find_map(|key| {
        let value = explicit.get_str(key).or_else(|| implicit.get_str(key))?;
        let name = value.trim().trim_start_matches(':');
        (!name.is_empty()).then(|| name.to_owned())
    })
}

fn refu64(refno: RefNo) -> RefU64 {
    RefU64::from_two_nums(refno.word0, refno.word1)
}

fn refno_of(refno: RefU64) -> RefNo {
    RefNo::new(refno.get_0(), refno.get_1())
}

/// 终稿解码失败后唯一的容忍出口：attlib 根本不认识这个 noun。
fn allowed_ignored_final(
    refno: RefU64,
    error: ElementReadError,
) -> anyhow::Result<IgnoredFinalRecord> {
    match error {
        ElementReadError::UnnamedNoun { noun_hash } => Ok(IgnoredFinalRecord {
            refno,
            noun: format!("{noun_hash:#x}"),
            reason: format!("noun 哈希 {noun_hash:#x} 在 attlib 里反不出名字"),
        }),
        ElementReadError::ShapeConflict { noun, conflicts } => anyhow::bail!(
            "终稿 {refno}（noun={noun}）有属性的文件形状与语义声明对不上，整窗阻断（写进去的数字会静默错）：{}",
            conflicts.join("、")
        ),
        ElementReadError::Other(error) => {
            anyhow::bail!("终稿 {refno} 解析失败，整窗作废: {error:#}")
        }
    }
}

/// 打开冻结源在某个会话上的目标端：读侧 schema + 钉住会话的单库 `DbSet`。
/// 净窗口与基线共用这一段（`AIOS_E3D_TEMPLATE_DIR` 下的模板与 attlib）。
fn open_frozen_target(
    frozen: &FrozenSource,
    db_type: &str,
    sesno: u32,
) -> anyhow::Result<(Arc<DirectSchema>, Arc<DbSet>)> {
    let schema = DirectSchema::shared()?;
    let set = open_pinned_set(schema.as_ref(), frozen.path(), db_type, sesno)?;
    Ok((schema, set))
}

/// 目标会话整棵 refno 索引的枚举结果。
struct TargetIndex {
    /// 键序（refno 升序）。
    entries: Vec<(RefNo, RecordPosition)>,
    pages_read: u64,
}

/// 枚举 `path` 在 `target_sesno` 上的整棵 refno 索引。
fn enumerate_target_index(path: &Path, target_sesno: u32) -> anyhow::Result<TargetIndex> {
    let mut view =
        DbView::open_at(path, SessionSelector::Exact(target_sesno)).map_err(|error| {
            anyhow::anyhow!(
                "以会话 {target_sesno} 打开 {} 失败: {error}",
                path.display()
            )
        })?;
    let root = view.index_root();
    let mut entries = Vec::new();
    for found in IndexCursor::at_root(view.pages_mut(), root).walk() {
        let found = found
            .map_err(|error| anyhow::anyhow!("枚举 {} 的目标索引失败: {error}", path.display()))?;
        entries.push((found.refno, found.position()));
    }
    Ok(TargetIndex {
        entries,
        pages_read: view.stats().pages_read,
    })
}

/// 基线流的一块：每个元素都是一次 `Add`。
#[derive(Debug, Default)]
pub struct BaselineChunk {
    /// `(last-touch 会话, 终稿)`。会话口径与净窗口的 `Add` 同一条（终稿记录所在页反查），
    /// legacy 基线「链头会话的元素记 0」的怪相到此为止。
    pub elements: Vec<(u32, EleData)>,
    /// 这一块里按 [`allowed_ignored_final`] 白名单跳过的记录（attlib 反不出名字的 noun）。
    pub ignored: Vec<IgnoredFinalRecord>,
}

/// 一次基线流的统计，随回执透出。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BaselineStats {
    pub target_sesno: u32,
    /// 目标索引里的条目数（含 WORL、含被跳过的）。
    pub indexed: usize,
    /// 交给 sink 的元素数，**不含 WORL**：`manual_update::baseline_parse_matches` 拿它对
    pub elements: usize,
    /// 交给 sink 的 WORL 数（0 或 1）。WORL 作为普通 `Add` 写 `pe` / `ATT_WORL` / `pe_owner`——
    /// legacy 基线不写它的行，树的根层查询为此绕过一跳（plant-ui `ui-rearchitecture` 表 3）。
    pub worlds: usize,
    pub ignored: usize,
    pub chunks: usize,
    pub pages_read: u64,
    pub elapsed_ms: u128,
}

/// 库首次纳入的全量解析：以 e3d-io 底座按块流出冻结目标会话上的每一个元素。
/// * 与 [`collect_net_window`] 共用 [`open_frozen_target`] / [`enumerate_target_index`] /
///   [`read_element`] / [`allowed_ignored_final`]——同一份收集、同一份 `EleData`、同一条失败闸
/// * 每 `chunk_size` 个元素调一次 `sink`，块交出去就释放，峰值内存随块不随库；
pub fn stream_baseline(
    frozen: &FrozenSource,
    db_type: &str,
    chunk_size: usize,
    sink: impl FnMut(BaselineChunk) -> anyhow::Result<()>,
) -> anyhow::Result<BaselineStats> {
    stream_baseline_with_progress(frozen, db_type, chunk_size, |_| {}, sink)
}

/// 同 [`stream_baseline`]，另在目标索引读完、第一块交出去之前把索引条数交给 `indexed`——入库进度的分母
/// （spec 041）。它与各块 `elements.len() + ignored.len()` 之和是同一个数（含 WORL、含被跳过的）。
pub fn stream_baseline_with_progress(
    frozen: &FrozenSource,
    db_type: &str,
    chunk_size: usize,
    indexed: impl FnOnce(usize),
    mut sink: impl FnMut(BaselineChunk) -> anyhow::Result<()>,
) -> anyhow::Result<BaselineStats> {
    anyhow::ensure!(chunk_size > 0, "基线块大小必须 ≥ 1");
    let started = Instant::now();
    frozen
        .verify_path_identity()
        .map_err(|error| anyhow::anyhow!("冻结文件身份校验失败: {error:#}"))?;
    let target_sesno = frozen.target_sesno();
    let chain = frozen.session_chain()?;
    let pages = PageSessions::from_chain(&chain);
    let (_schema, target_set) = open_frozen_target(frozen, db_type, target_sesno)?;
    let index = enumerate_target_index(frozen.path(), target_sesno)?;
    indexed(index.entries.len());
    let world_noun = aios_core::tool::db_tool::db1_hash("WORL");

    let mut stats = BaselineStats {
        target_sesno,
        indexed: index.entries.len(),
        pages_read: index.pages_read,
        ..BaselineStats::default()
    };
    let mut chunk = BaselineChunk::default();
    let mut flush = |chunk: &mut BaselineChunk, stats: &mut BaselineStats| -> anyhow::Result<()> {
        if chunk.elements.is_empty() && chunk.ignored.is_empty() {
            return Ok(());
        }
        stats.chunks += 1;
        sink(std::mem::take(chunk))
    };
    for (refno, position) in index.entries.iter().copied() {
        let refno64 = refu64(refno);
        match read_element(&target_set, refno) {
            Ok(data) => {
                if data.noun == world_noun {
                    stats.worlds += 1;
                } else {
                    stats.elements += 1;
                }
                let sesno = pages
                    .sesno_of_page(position.page.page)
                    .unwrap_or(target_sesno);
                chunk.elements.push((sesno, data));
            }
            Err(error) => {
                stats.ignored += 1;
                chunk
                    .ignored
                    .push(allowed_ignored_final(refno64, error).map_err(|error| {
                        anyhow::anyhow!(
                            "{} 的基线（会话 {target_sesno}）中止: {error:#}",
                            frozen.path().display()
                        )
                    })?);
            }
        }
        if chunk.elements.len() >= chunk_size {
            flush(&mut chunk, &mut stats)?;
        }
    }
    flush(&mut chunk, &mut stats)?;
    frozen
        .verify_path_identity()
        .map_err(|error| anyhow::anyhow!("基线收尾前文件身份校验失败: {error:#}"))?;
    stats.elapsed_ms = started.elapsed().as_millis();
    Ok(stats)
}

/// 对一个冻结源做净窗口收集。
/// * `frozen` 的目标会话必须等于 `sesno_range.end()`；
/// * `db_type` 决定用哪份模板抽属性（`DESI` → `desvir.dat`）。
pub fn collect_net_window(
    frozen: &FrozenSource,
    sesno_range: RangeInclusive<i32>,
    db_type: &str,
) -> anyhow::Result<NetWindowOutcome> {
    let started = Instant::now();
    frozen
        .verify_path_identity()
        .map_err(|error| anyhow::anyhow!("冻结文件身份校验失败: {error:#}"))?;
    let (start, end) = (*sesno_range.start(), *sesno_range.end());
    anyhow::ensure!(
        end >= 0 && end as u32 == frozen.target_sesno(),
        "窗口终点 {end} 与冻结源目标会话 {} 不一致",
        frozen.target_sesno()
    );
    let chain = frozen.session_chain()?;
    let (base_sesno, target_sesno) = resolve_window_anchors(&chain, start, end)?;
    let mut outcome = NetWindowOutcome {
        frozen: frozen.clone(),
        window: BTreeMap::new(),
        warnings: Vec::new(),
        unchanged_rewrites: 0,
        unparseable_finals: 0,
        ignored_finals: Vec::new(),
        retired_type_rows: Vec::new(),
        tombstones: HashMap::new(),
        stats: WindowStats {
            base_sesno,
            target_sesno,
            ..WindowStats::default()
        },
    };
    // 窗口内一个会话都没有（target 落在起点之前）：净变化为空。
    if (target_sesno as i64) < start as i64 {
        outcome.stats.elapsed_ms = started.elapsed().as_millis();
        return Ok(outcome);
    }
    let pages = PageSessions::from_chain(&chain);
    let (schema, target_set) = open_frozen_target(frozen, db_type, target_sesno)?;

    // 候选：有基会话就两根差分；没有（窗口从文件第一个会话起）就整棵目标索引都是新增
    let (candidates, pages_read) = match base_sesno {
        Some(base) => {
            let window = e3d_model::increment::collect_window(frozen.path(), base, target_sesno)
                .map_err(|error| {
                    anyhow::anyhow!(
                        "e3d-io 索引差分 {base}→{target_sesno} 失败（{}）：{error}",
                        frozen.path().display()
                    )
                })?;
            (window.diff.changes, window.diff.io.pages_read)
        }
        None => {
            let index = enumerate_target_index(frozen.path(), target_sesno)?;
            let candidates = index
                .entries
                .into_iter()
                .map(|(refno, target)| IndexCandidate::Inserted { refno, target })
                .collect();
            (candidates, index.pages_read)
        }
    };
    // 基侧要开的两种情形：Modified 要对拍前后态；Deleted 要读基侧状态渲墓碑（noun / owner /
    // name 保留、`deleted = true`，plan 2026-09-06 §3 D2）。
    let base_set = match base_sesno {
        Some(base)
            if candidates.iter().any(|candidate| {
                matches!(
                    candidate,
                    IndexCandidate::Modified { .. } | IndexCandidate::Deleted { .. }
                )
            }) =>
        {
            Some(open_pinned_set(
                schema.as_ref(),
                frozen.path(),
                db_type,
                base,
            )?)
        }
        _ => None,
    };
    outcome.stats.candidates = candidates.len();
    outcome.stats.pages_read = pages_read;

    let mut push = |window: &mut BTreeMap<u32, Vec<EleOperationData>>,
                    sesno: u32,
                    refno: RefU64,
                    detail: EleOperationDetail| {
        window
            .entry(sesno)
            .or_default()
            .push(EleOperationData::new(refno, sesno, detail));
    };
    let last_touch = |pgno: u32| pages.sesno_of_page(pgno).unwrap_or(target_sesno);

    for candidate in candidates {
        match candidate {
            IndexCandidate::Inserted { refno, target } => {
                outcome.stats.inserted += 1;
                let refno64 = refu64(refno);
                match read_element(&target_set, refno) {
                    Ok(data) => push(
                        &mut outcome.window,
                        last_touch(target.page.page),
                        refno64,
                        EleOperationDetail::Add(data),
                    ),
                    Err(error) => outcome
                        .ignored_finals
                        .push(allowed_ignored_final(refno64, error)?),
                }
            }
            IndexCandidate::Deleted { refno, .. } => {
                outcome.stats.deleted += 1;
                let refno64 = refu64(refno);
                // 墓碑的基侧状态：读不到不拦窗口（落库退化成最小墓碑并在回执出声），
                match base_set.as_ref().map(|base| read_element(base, refno)) {
                    Some(Ok(base)) => {
                        outcome.tombstones.insert(refno64, base);
                    }
                    Some(Err(error)) => outcome.warnings.push(format!(
                        "被删元素 {refno64} 在基侧会话 {} 读不到（{error}），墓碑只带 id / dbnum / sesno / deleted",
                        base_sesno.unwrap_or_default()
                    )),
                    None => {}
                }
                push(
                    &mut outcome.window,
                    target_sesno,
                    refno64,
                    EleOperationDetail::Deleted,
                );
            }
            IndexCandidate::Modified { refno, target, .. } => {
                outcome.stats.modified += 1;
                let refno64 = refu64(refno);
                let sesno = last_touch(target.page.page);
                let latest = match read_element(&target_set, refno) {
                    Ok(latest) => latest,
                    Err(error) => {
                        outcome
                            .ignored_finals
                            .push(allowed_ignored_final(refno64, error)?);
                        continue;
                    }
                };
                let base_set = base_set.as_ref().ok_or_else(|| {
                    anyhow::anyhow!("净修改条目 {refno64} 没有基会话——差分分类的不变量被破坏")
                })?;
                match read_element(base_set, refno) {
                    Ok(base) if base.noun != latest.noun => {
                        // refno 复用：终稿按新增全量写，旧 noun 行另行删除。
                        outcome.retired_type_rows.push(RetiredTypeRow {
                            refno: refno64,
                            old_noun: base.whole_attmap.att_map().get_type(),
                            new_noun: latest.whole_attmap.att_map().get_type(),
                        });
                        push(
                            &mut outcome.window,
                            sesno,
                            refno64,
                            EleOperationDetail::Add(latest),
                        );
                    }
                    Ok(base) => match diff_ele_data(&base, &latest) {
                        Some(modified) => push(
                            &mut outcome.window,
                            sesno,
                            refno64,
                            EleOperationDetail::Modified(modified),
                        ),
                        None => outcome.unchanged_rewrites += 1,
                    },
                    Err(error @ ElementReadError::ShapeConflict { .. }) => {
                        anyhow::bail!("基版本 {refno64} {error}，整窗阻断");
                    }
                    Err(error) => {
                        outcome.warnings.push(format!(
                            "净修改 {refno64} 的基版本解析失败，按新增全量处理（保守整根重生成）: {error}"
                        ));
                        push(
                            &mut outcome.window,
                            sesno,
                            refno64,
                            EleOperationDetail::Add(latest),
                        );
                    }
                }
            }
        }
    }

    if !outcome.ignored_finals.is_empty() {
        let nouns = outcome
            .ignored_finals
            .iter()
            .map(|ignored| ignored.noun.as_str())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join("/");
        let samples = outcome
            .ignored_finals
            .iter()
            .take(5)
            .map(|ignored| format!("{}({}): {}", ignored.refno, ignored.noun, ignored.reason))
            .collect::<Vec<_>>()
            .join("；");
        outcome.warnings.push(format!(
            "{} 条字典无属性 schema 的系统记录终稿解析失败（noun={nouns}），跳过且不生成 PE 操作。样例：{samples}",
            outcome.ignored_finals.len()
        ));
    }
    if !outcome.retired_type_rows.is_empty() {
        outcome.warnings.push(format!(
            "{} 个 refno 在窗口内换了类型（refno 复用），按新增全量写入并删除旧 noun 行：{}",
            outcome.retired_type_rows.len(),
            outcome
                .retired_type_rows
                .iter()
                .take(5)
                .map(|row| format!("{} {}→{}", row.refno, row.old_noun, row.new_noun))
                .collect::<Vec<_>>()
                .join("；")
        ));
    }
    outcome.unparseable_finals = outcome.ignored_finals.len();
    frozen
        .verify_path_identity()
        .map_err(|error| anyhow::anyhow!("提交前文件身份校验失败: {error:#}"))?;
    outcome.stats.elapsed_ms = started.elapsed().as_millis();
    Ok(outcome)
}

/// 点查：元素在冻结目标会话是否仍在索引里（`DabaconSnapshot::contains_refnos_at` 的替身；
pub fn contains_refnos_at(
    frozen: &FrozenSource,
    candidates: &std::collections::BTreeSet<RefU64>,
) -> anyhow::Result<std::collections::BTreeSet<RefU64>> {
    let mut engine = frozen.open_engine_at_target()?;
    let mut live = std::collections::BTreeSet::new();
    for refno in candidates {
        if engine
            .search_index(refno_of(*refno))
            .map_err(|error| anyhow::anyhow!("查索引 {refno} 失败: {error}"))?
            .is_some()
        {
            live.insert(*refno);
        }
    }
    Ok(live)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(sesno: u32, end_pgno: u32) -> SessionStamp {
        SessionStamp { sesno, end_pgno,..SessionStamp::default() }
    }

    #[test]
    fn catalog_uda_text_keeps_the_exact_value() {
        use e3d_io::record::descriptor::DescriptorValue;
        let literal = " Ⅰ 甲 ";
        let value = stored_uda_value(&DescriptorValue::Text(literal.into()));
        assert!(
            matches!(value, Some(aios_core::NamedAttrValue::StringType(ref s)) if s == literal)
        );
    }

    #[test]
    fn explicit_uda_text_keeps_its_original_characters() {
        use aios_core::NamedAttrValue;
        let values = vec![
            "Ⅰ".to_owned(),
            " 12 10 10 64 14 125".to_owned(),
            "A  B ".to_owned(),
        ];
        for s in &values {
            let value = physical_uda(&ExplicitValue::Text(s.clone()));
            assert!(matches!(value, Some(NamedAttrValue::StringType(ref v)) if v == s));
        }
        let value = physical_uda(&ExplicitValue::TextList(values.clone()));
        assert!(matches!(value, Some(NamedAttrValue::StringArrayType(ref v)) if v == &values));
    }

    #[test]
    fn anchors_follow_the_legacy_rule() {
        let chain = [stamp(1, 10), stamp(2, 20), stamp(4, 40), stamp(7, 70)];
        assert_eq!(resolve_window_anchors(&chain, 3, 7).unwrap(), (Some(2), 7));
        assert_eq!(resolve_window_anchors(&chain, 1, 4).unwrap(), (None, 4));
        assert_eq!(resolve_window_anchors(&chain, 5, 6).unwrap(), (Some(4), 4));
        assert!(resolve_window_anchors(&chain, 0, 7).is_err());
        assert!(resolve_window_anchors(&chain, 3, 8).is_err());
        assert!(resolve_window_anchors(&chain, 5, 4).is_err());
    }

    /// CT-W6（MERGE CHANGES 并掉窗口 S 端）：差分这半边不报错，窗口向后变宽——
    /// `ams7000_0001` 的真实形状（`SessionSelector::AtOrBefore` 文档，MERGE 后链上只剩
    /// 201..236 被并进去的变化随窗口重新报出，不丢。起点前一无所有时 `None`，
    /// 上游整棵目标索引按新增收（`collect_net_window` 的 `base_sesno: None` 分支）。
    #[test]
    fn a_merged_base_session_slides_the_window_open() {
        let chain = [stamp(1, 10), stamp(237, 2370), stamp(238, 2380), stamp(262, 2620), stamp(263, 2630),];
        assert_eq!(resolve_window_anchors(&chain, 200, 263).unwrap(), (Some(1), 263));
        assert_eq!(resolve_window_anchors(&chain, 1, 263).unwrap(), (None, 263));
        assert_eq!(resolve_window_anchors(&chain, 200, 250).unwrap(), (Some(1), 238));
        assert_eq!(
            aios_e3d_record::db_file_header::session_sesnos_in_range(&chain, &(200..=263)),
            vec![237, 238, 262, 263]
        );
    }

    /// MERGE 并掉——水位 75 不在链上时基锚滑到不晚于它的最近留存会话 2，被并区间的
    /// 变化随 S→T 差分照旧重报；水位本身留存时原地不动；比最早留存会话还旧时 `None`
    #[test]
    fn a_merged_model_floor_slides_to_the_retained_anchor() {
        let chain = [stamp(1, 10), stamp(2, 20), stamp(76, 760), stamp(77, 770)];
        assert_eq!(retained_sesno_at_or_before(&chain, 75), Some(2));
        assert_eq!(retained_sesno_at_or_before(&chain, 76), Some(76));
        assert_eq!(retained_sesno_at_or_before(&chain, 2), Some(2));
        assert_eq!(retained_sesno_at_or_before(&chain, 0), None);
    }

    #[test]
    fn a_page_belongs_to_the_session_that_wrote_it() {
        let pages = PageSessions::from_chain(&[stamp(1, 10), stamp(2, 20), stamp(4, 40)]);
        assert_eq!(pages.sesno_of_page(5), Some(1));
        assert_eq!(pages.sesno_of_page(10), Some(1));
        assert_eq!(pages.sesno_of_page(11), Some(2));
        assert_eq!(pages.sesno_of_page(40), Some(4));
        assert_eq!(pages.sesno_of_page(41), None);
    }

    fn attribute(
        name: &str,
        status: AttributeExtractionStatus,
        value: &str,
    ) -> e3d_io::record::descriptor::ExtractedAttribute {
        use e3d_io::record::descriptor::{DescriptorValue, ExtractedAttribute};
        use e3d_io::record::template::{EncodedLocation, StorageDescriptor, StorageLayout};
        ExtractedAttribute {
            hash: 0,
            name: name.to_string(),
            storage_type_code: 0,
            semantic_type_code: None,
            semantic_size: None,
            semantics: None,
            layout: StorageLayout::Compact,
            storage: StorageDescriptor { storage_words: 0, location: EncodedLocation { raw: 0 }, flags: 0, },
            status,
            value: Some(DescriptorValue::Text(value.to_string())),
        }
    }

    /// 数据面只带文件里真存了的属性：e3d-io 补的模板 / 字典默认值不进 `EleData`，
    /// 显式流条目进显式命名空间，隐式槽位进隐式命名空间。db8000 24→25 的
    #[test]
    fn only_persisted_attributes_enter_the_data_face_element() {
        use aios_core::NamedAttrValue;
        let refno = RefNo::new(24384, 24778);
        let owner = RefNo::new(24384, 24775);
        let noun_hash = e3d_attlib::db1_hash("EQUI");
        let attributes = vec![
            attribute("DESC", AttributeExtractionStatus::Decoded, "pump"),
            attribute("NAME", AttributeExtractionStatus::DecodedExplicit, "/P1"),
            attribute("CACHID", AttributeExtractionStatus::TemplateDefault, ""),
            attribute("PURP", AttributeExtractionStatus::CatalogDefault, ""),
            attribute(
                "FUNC",
                AttributeExtractionStatus::RuntimeDerived {
                    evaluator: "x".into(),
                },
                "",
            ),
        ];
        let zero_loc = e3d_io::record::template::StorageDescriptor {
            storage_words: 0,
            location: e3d_io::record::template::EncodedLocation { raw: 0 },
            flags: 0,
        };
        let mut template = e3d_io::record::template::NounTemplate::new(noun_hash);
        template.attrs = attributes
            .iter()
            .map(|attr| e3d_io::record::template::TemplateAttr {
                hash: e3d_attlib::db1_hash(&attr.name),
                stride: 0,
                aux: 0,
                storage_type_code: 0,
                logical_count: 1,
                compact: zero_loc,
                wide: zero_loc,
                tail: Vec::new(),
                authoritative: true,
            })
            .collect();
        let parsed = e3d_io::record::element::ParsedElement {
            impl_len_words: 0,
            refno,
            noun_hash,
            owner,
            prefix_offset: 0,
            implicit_data: Vec::new(),
            members: Vec::new(),
            explicit_attributes: Vec::new(),
            record_end: 0,
            total_size: 0,
            text_format: e3d_io::record::text::TextFormat::Utf8,
        };
        let attlib = e3d_attlib::AttlibData {
            attributes: Vec::new(),
            atgtix_entries: Vec::new(),
            name_map: Default::default(),
            noun_attr_map: Default::default(),
            noun_attr_entries: Vec::new(),
            attr_defs: Vec::new(),
            attr_def_map: Default::default(),
            attr_semantics: Default::default(),
            catalogue_value_lists: Vec::new(),
        };
        let mut extraction = e3d_io::engine::extract_parsed_element_with_descriptors(refno, &parsed, &attlib, &template)
        .unwrap();
        extraction.owner = owner;
        extraction.noun_hash = 0;
        extraction.noun_name = Some("EQUI".into());
        extraction.attributes = attributes;
        let mut merged = NamedAttrMap::default();
        for (name, value) in [
            ("REFNO", "24384_24778"),
            ("DESC", "pump"),
            ("NAME", "/P1"),
            ("CACHID", ""),
            ("PURP", ""),
            ("FUNC", ""),
        ] {
            merged.insert(
                name.to_string(),
                NamedAttrValue::StringType(value.to_string()),
            );
        }
        let data = assemble_ele_data(&extraction, merged, Vec::new());
        let implicit: Vec<&str> = data
            .whole_attmap
            .attmap
            .map
            .keys()
            .map(String::as_str)
            .collect();
        let explicit: Vec<&str> = data
            .whole_attmap
            .explicit_attmap
            .map
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(implicit, vec!["DESC", "REFNO"]);
        assert_eq!(explicit, vec!["NAME"]);
        assert_eq!(data.name, "/P1");
    }

    #[test]
    fn dictionary_name_prefers_static_then_dynamic_and_never_uses_the_object_name() {
        use aios_core::NamedAttrValue::StringType;
        let mut explicit = NamedAttrMap::default();
        let mut implicit = NamedAttrMap::default();
        explicit.insert("NAME".into(), StringType("/object".into()));
        implicit.insert("STUDNA".into(), StringType("  ".into()));
        assert_eq!(dictionary_name(&explicit, &implicit), None);
        explicit.insert("DYUDNA".into(), StringType(":Dynamic".into()));
        assert_eq!(dictionary_name(&explicit, &implicit).as_deref(), Some("Dynamic"));
        implicit.insert("STUDNA".into(), StringType("EPower".into()));
        assert_eq!(dictionary_name(&explicit, &implicit).as_deref(), Some("EPower"));
    }

    #[test]
    fn stored_uda_tail_is_preserved_without_persisting_ordinary_explicit_fields() {
        use aios_core::NamedAttrValue;
        use e3d_io::record::explicit::{ExplicitAttribute, ExplicitValue};
        let attr = |hash, value, is_uda| ExplicitAttribute {
            hash, type_code: 0, data_words: 0, is_uda, value,
        };
        let key = 642_952_061;
        let fields = [
            attr(e3d_attlib::db1_hash("NAME"), ExplicitValue::Text("/Equipment".into()), false),
            attr(key, ExplicitValue::Text("1".into()), true),
            attr(key + 1, ExplicitValue::IntArray(vec![0, -2, 3]), true),
            attr(key + 2, ExplicitValue::Bool(false), true),
        ];
        let mut out = Vec::new();
        append_stored_udas(&mut out, &fields);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].hash_val, key as i32);
        assert_eq!(out[0].value, NamedAttrValue::StringType("1".into()));
        assert_eq!(out[1].value, NamedAttrValue::IntArrayType(vec![0, -2, 3]));
        assert_eq!(out[2].value, NamedAttrValue::BoolType(false));
        assert!(out.iter().all(|a| a.is_uda));
        append_stored_udas(&mut out, &fields);
        assert_eq!(out.len(), 3, "never duplicate an already extracted key");
    }

    #[test]
    fn stored_udas_only_change_the_uda_namespace() {
        use aios_core::NamedAttrValue;
        let value = |text: &str| ExplicitAttribute {
            hash: 642_952_061,
            type_code: 10,
            data_words: 2,
            is_uda: true,
            value: ExplicitValue::Text(text.into()),
        };
        let mut initial = EleData::default();
        append_stored_udas(initial.uda_atts_mut(), &[value("1")]);
        let mut changed = EleData::default();
        append_stored_udas(changed.uda_atts_mut(), &[value("2")]);
        let old = NamedAttrValue::StringType("1".into());
        let new = NamedAttrValue::StringType("2".into());
        use crate::e3d_direct::ele_ops::diff_ele_data;
        let empty = EleData::default();
        let key = 642_952_061;
        let add = diff_ele_data(&empty, &initial).unwrap();
        assert_eq!(add.added_uda_attrs.get(&key), Some(&old));
        let edit = diff_ele_data(&initial, &changed).unwrap();
        assert_eq!(edit.modified_uda_attrs.get(&key), Some(&(old, new.clone())));
        assert!(edit.added_uda_attrs.is_empty() && edit.deleted_uda_attrs.is_empty());
        let clear = diff_ele_data(&changed, &empty).unwrap();
        assert_eq!(clear.deleted_uda_attrs.get(&key), Some(&new));
        assert!(diff_ele_data(&changed, &changed).is_none());
        assert!(initial.whole_attmap.merge().map.is_empty());
        assert!(changed.whole_attmap.merge().map.is_empty());
    }

    #[test]
    fn a_retired_type_row_deletes_the_old_noun_record() {
        let row = RetiredTypeRow {
            refno: RefU64::from_two_nums(24383, 10),
            old_noun: "BOX".into(),
            new_noun: "NOZZ".into(),
        };
        assert_eq!(row.delete_statement("24383_10"), "DELETE BOX:24383_10;");
    }

    /// 整棵索引的 `IndexCursor::at_root(..).walk()` 只许出现在 `enumerate_target_index` 一处。
    #[test]
    fn the_baseline_and_the_net_window_share_one_enumeration() {
        let source = include_str!("e3d_collector.rs");
        let body = source.split_once("#[cfg(test)]").expect("tests").0;
        assert_eq!(
            body.matches("IndexCursor::at_root(").count(),
            1,
            "整棵索引枚举只许有一份实现（enumerate_target_index）"
        );
        let between = |from: &str, to: &str| -> &str {
            let start = body.find(from).unwrap_or_else(|| panic!("缺 {from}"));
            let rest = &body[start..];
            let end = rest
                .find(to)
                .unwrap_or_else(|| panic!("{from} 之后缺 {to}"));
            &rest[..end]
        };
        let baseline = between("pub fn stream_baseline(", "pub fn collect_net_window(");
        let net_window = between("pub fn collect_net_window(", "pub fn contains_refnos_at(");
        for shared in [
            "open_frozen_target(",
            "enumerate_target_index(",
            "read_element(",
            "allowed_ignored_final(",
        ] {
            assert!(baseline.contains(shared), "stream_baseline 必须走 {shared}");
            assert!(net_window.contains(shared), "collect_net_window 必须走 {shared}");
        }
        assert!(
            !baseline.contains("DbView::open_at(")
                && !baseline.contains("DirectSchema::open_from_env("),
            "stream_baseline 不许自己另开一条打开 / 枚举路"
        );
        assert!(
            !net_window.contains("DbView::open_at("),
            "collect_net_window 不许自己另开一条枚举路"
        );
    }

    #[test]
    fn the_collector_never_touches_the_store() {
        let source = include_str!("e3d_collector.rs");
        let body = source.split_once("#[cfg(test)]").expect("tests").0;
        for forbidden in [
            "SUL_DB",
            ".query(",
            "dbnum_watermark",
            "applied_sesno",
            "pdms_io::",
        ] {
            assert!(!body.contains(forbidden), "e3d 收集器不许出现 {forbidden:?}——它只读文件");
        }
    }

    #[test]
    fn every_bundled_descriptor_noun_in_e3d210_and_e3d31_converts_via_direct_attmap() {
        use e3d_io::record::template::NounTemplate;
        use e3d_io::record::template_file::TemplateFile;
        let root = e3d_io::bundled_schema_root();
        let required_nouns = [
            "TABA", "TABB", "SDET", "MDBL", "SPMCEL", "FNCCEL",
            "AUXFN", "AUXPR", "CUTBR", "HOOK",
        ];
        let mut seen = std::collections::HashSet::new();
        for version in ["e3d210", "e3d31"] {
            let bin_dir = root.join(version).join("binaries");
            let attlib = e3d_attlib::AttlibData::parse_file(bin_dir.join("attlib.dat"))
                .expect("parse bundled attlib");
            for entry in std::fs::read_dir(&bin_dir).expect("read bundled binaries") {
                let path = entry.expect("dir entry").path();
                if !path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("vir.dat"))
                {
                    continue;
                }
                let mut tf = TemplateFile::open(&path).expect("open *vir.dat");
                let header = tf.read_header().expect("read template header");
                let children = tf.read_children(&header).expect("read template children");
                for child in &children {
                    if tf.read_payload(child).expect("read payload").len() < 14 {
                        continue;
                    }
                    let template = NounTemplate::load_child(&mut tf, child, child.hash)
                        .expect("load descriptor noun template");
                    let Some(noun_name) = e3d_attlib::db1_dehash(template.noun_hash) else {
                        continue;
                    };
                    seen.insert(noun_name.clone());
                    let refno = RefNo::new(7006, 3);
                    let parsed = e3d_io::record::element::ParsedElement {
                        impl_len_words: 11,
                        refno,
                        noun_hash: template.noun_hash,
                        owner: RefNo::new(7006, 1),
                        prefix_offset: 0,
                        implicit_data: vec![0u8; 44],
                        members: Vec::new(),
                        explicit_attributes: Vec::new(),
                        record_end: 0,
                        total_size: 0,
                        text_format: e3d_io::record::text::TextFormat::Utf8,
                    };
                    let extraction = e3d_io::engine::extract_parsed_element_with_descriptors(
                        refno,
                        &parsed,
                        &attlib,
                        &template,
                    )
                    .unwrap_or_else(|e| {
                        panic!("{version} {} noun={noun_name} failed to extract: {e}", path.display())
                    });
                    let converted = direct_attmap::to_named_attmap(&extraction, &attlib).unwrap_or_else(|e| {
                        panic!("{version} {} noun={noun_name} failed to convert: {e}", path.display())
                    });
                    assert!(
                        converted.shape_conflicts.is_empty(),
                        "{version} {} noun={noun_name} had shape conflicts: {:?}",
                        path.display(),
                        converted.shape_conflicts
                    );
                }
            }
        }
        for noun in required_nouns {
            assert!(seen.contains(noun), "expected descriptor noun {noun} in bundled *vir.dat");
        }
    }

    #[test]
    #[ignore = "requires private AMS E3D 2.1 copies of DESI 7997 and ACP DICT 7323"]
    fn ams_hvac_uda_text_matches_dictionary_and_frozen_rows() -> anyhow::Result<()> {
        use crate::e3d_direct::ele_ops::{ElementRows, UdaKeyMap};
        use e3d_io::uda_catalog::UdaCatalog;
        let root = std::path::PathBuf::from(std::env::var_os("AMS_E3D21_ROOT").expect("fixture"));
        let schema = DirectSchema::open(e3d_io::bundled_schema_root().join("e3d210/binaries"))?;
        let design = root.join("AvevaMarineSample/ams000/ams7997_0001");
        let dict = root.join("AvevaCatalogue/acp000/acp7323_0001");
        let catalog = UdaCatalog::read(
            &dict,
            schema.template_dir().join("dicvir.dat"),
            schema.attlib(),
        )
        .map_err(anyhow::Error::msg)?;
        let keys = UdaKeyMap::from_catalog(&catalog);
        let set = open_pinned_set(&schema, &design, "DESI", 74)?;
        for (ref1, def1, prefix) in [(48854, 125, "Ⅰ"), (101196, 126, " 12 ")] {
            let id = RefU64::from_two_nums(24381, ref1);
            let def = catalog
                .definitions()
                .iter()
                .find(|d| d.refno == RefNo::new(15515, def1))
                .expect("fixture definition");
            let parsed = set.element(refno_of(id)).parsed()?;
            let entry = def
                .stored_value(&parsed.explicit_attributes)
                .expect("physical UDA");
            let ExplicitValue::Text(value) = &entry.value else {
                panic!("expected stored TEXT")
            };
            assert!(value.starts_with(prefix));
            let literal =
                serde_json::to_string(&aios_core::NamedAttrValue::StringType(value.clone()))?;
            for data in [
                read_ele_data(&set, id)?.unwrap(),
                read_ele_data_with_uda_catalog(&set, id, &catalog)?.unwrap(),
            ] {
                let row = ElementRows::render(&data, &id.to_string(), 7997, 74, &keys);
                assert!(row.uda_row.as_ref().is_some_and(|v| v.contains(&literal)));
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires AMS_E3D21_ROOT with the isolated AMS 7998 SITE copy"]
    fn ams_stored_uda_survives_ingest() {
        use crate::e3d_direct::ele_ops::{ElementRows, UdaKeyMap};
        use crate::e3d_direct::uda_keys::UdaDefinitionRow;
        use e3d_io::uda_catalog::UdaCatalog;
        let root = std::path::PathBuf::from(std::env::var_os("AMS_E3D21_ROOT").expect("fixture"));
        let schema = DirectSchema::open(e3d_io::bundled_schema_root().join("e3d210/binaries"))
            .unwrap();
        let dict = root.join("AvevaMarineSample/ams000/ams5100_0001");
        let design = root.join("AvevaMarineSample/ams000/ams7998_0001");
        let catalog = UdaCatalog::read(&dict, schema.template_dir().join("dicvir.dat"), schema.attlib())
            .unwrap();
        let definition = catalog.by_key(642952061).expect("EPOWER definition");
        assert_eq!(definition.name.to_ascii_uppercase(), "EPOWER");
        let def_ref = refu64(definition.refno);
        let keys = UdaKeyMap::from_rows([UdaDefinitionRow {
            id: def_ref,
            ukey: Some(definition.key as i64),
            udna: Some(format!(":{}", definition.name)),
        }]);
        let set = open_pinned_set(&schema, &design, "DESI", 34).unwrap();
        let id = RefU64::from_two_nums(24382, 21);
        let element = set.element(refno_of(id));
        let parsed = element.parsed().unwrap();
        let stored = definition.stored_value(&parsed.explicit_attributes).unwrap();
        assert!(stored.is_uda);
        assert_eq!(stored.value, ExplicitValue::Text("1".into()));
        let direct = read_ele_data_with_uda_catalog(&set, id, &catalog).unwrap().unwrap();
        let wanted = ElementRows::render(&direct, &id.to_string(), 7998, 34, &keys);
        assert!(wanted.uda_row.as_ref().is_some_and(|x| x.contains("UDA:13292_5")));
        let persisted = read_ele_data(&set, id).unwrap().unwrap();
        let actual = ElementRows::render(&persisted, &id.to_string(), 7998, 34, &keys);
        assert_eq!(actual.uda_row, wanted.uda_row);
        let dict_source = FrozenSource::capture(&dict).unwrap();
        let dict_set = open_pinned_set(&schema, &dict, "DICT", dict_source.target_sesno()).unwrap();
        let entry = read_ele_data(&dict_set, def_ref).unwrap().unwrap();
        let row = ElementRows::render(&entry, &def_ref.to_string(), 5100, dict_source.target_sesno(), &keys);
        assert_eq!(entry.whole_attmap.merge().get_str("UDNA"), Some("EPower"));
        assert!(row.noun_row.contains("\"UDNA\""));
    }

    #[test]
    fn real_dict_baseline_with_taba_streams_without_schema_blocker() {
        let dict_path = Path::new(r"D:\AVEVA\Projects\E3D3.1\TEST\TES000\TES012");
        if !dict_path.is_file() {
            return;
        }
        let frozen = FrozenSource::capture(dict_path).expect("capture TES012 frozen source");
        assert_eq!(frozen.db_type(), "DICT");
        let taba_hash = e3d_attlib::db1_hash("TABA");
        let mut total_elements = 0usize;
        let mut saw_taba = false;
        let stats = stream_baseline(&frozen, "DICT", 256, |chunk| {
            for (_sesno, ele) in chunk.elements {
                total_elements += 1;
                if ele.noun == taba_hash {
                    saw_taba = true;
                }
            }
            Ok(())
        })
        .expect("DICT baseline with TABA must succeed");
        assert!(stats.elements > 0 && total_elements > 0);
        assert!(saw_taba, "expected TES012 live session to contain at least one TABA element");
    }
}
