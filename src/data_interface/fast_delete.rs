//! Fast, Ref0-range based removal of one DBNUM's persisted data.

use std::time::Instant;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use surrealdb::sql::Thing;
use surrealdb::{Surreal, engine::any::Any};

use aios_core::SUL_DB;

use crate::data_interface::mesh_purge::{self, ClearGeometry, MeshPurgeReport};

pub(crate) const RANGE_END: &str = "9999999999";
const RANGE_TABLES: &[&str] = &[
    "pe",
    "inst_relate",
    "tubi_relate",
    // `room_relate` 的 id 是 `{面板}_{构件}`，这份清单的 Ref0 区间圈到的是**面板**在本库的边。整库清库照这个区间删
    // （连 `pe` 一起清）；整库模型清理不照它删、按构件端删（[`room_member_scope_of`] 说为什么）。
    "room_relate",
    // `room_panel_relate` 是 `room_relate` 的同源姐妹边：两者由同一面板重算入口
    // 先清后写维护（room_model 里从无全表清空，只按 in={room}/out={panel} 逐实体
    // DELETE），且其 record id `{room_refno}_{panel}` 与 `room_relate` 同为 Ref0
    // 前缀、可按 Ref0 区间寻址。少了它，回退整库重建（ResetForReinit）删掉了
    // room_relate 却把 room_panel_relate 留下——回退是文件退回更旧会话，重建后
    // 房间重算只对**当前存在**的房间/面板先清后写，此前存在、回退后不复存在的
    // 房间/面板留下悬空 room_panel_relate 边，两表就此对不上（ADR-010 D4 幽灵
    // 形态的同类）。
    "room_panel_relate",
    // `room_panel_anchor` 是跨库房间面板锚点表（`room_anchor_sync` 写入）：record id 为面板的
    // `<ref0>_<ref1>`（归属面板所在库），带 `dbnum` 字段。纳入 Ref0 区间清库集后，整库清库
    // （`DropRow` / `ResetForReinit`）、整库模型面清理与核对都会按面板 Ref0 区间清/数本库锚点，
    // `RestartInitializationData` 自动跳过它（不动模型面），且不碰其它库的锚点。
    "room_panel_anchor",
    "ref_rev",
    "geo_relate",
    // 几何行的另外三张表（2026-09-07）：record id 与 `inst_relate` 同为 `<ref0>_<ref1>`
    // （`model_db_adapter::collect_record`：`type::thing('aabb', id)` / `trans` / `inst_info`），
    // 此前不在清单里，清库后留成孤儿——旧发布路每根先删后插把它们顺手盖掉，看不出来。
    // 空库初始化改走 `WriteMode::Initial`（只插不删）之后，「`inst_relate` / `tubi_relate`
    // 为空」这枚证据必须真的意味着没有任何几何行，否则 `INSERT IGNORE` 让旧盒 / 旧变换赢。
    // `aabb:<mesh id>` 共享本地盒是 64 位十六进制、不含下划线，落不进 `<ref0>_0..<ref0>_9999999999`
    // 这个字符串区间（第 len(ref0) 位是 `_`，十六进制字符排在它两侧），照旧只增不删（ADR-060 D2）。
    "inst_info",
    "aabb",
    "trans",
    // 管件目录 P 点分表（ptset 分表计划 W2，`fast_model::ptset_rows`）：record id 与 `pe` 同键 `<ref0>_<ref1>`，
    // 行随模型行同一笔发布写出，所以是模型面：整库清模型 / 重初始化跟 `inst_relate` 一起按 Ref0 区间删，
    // 不然重建后成员已经没了的管件还留着旧 P 点行，长度函数静默算旧值。
    "pe_ptset",
    // **不在**这份清单里的两张交付台账（plan 2026-09-22 D7）：`datacenter_version`（rs-server 的
    // 提资状态账）与 `datacenter_delete`（待交中台删的老位号）。它们记的是「中台那边有什么 /
    // 该删什么」，与本库重不重建无关——回退 / 重初始化 / 删库都不清，源码钉
    // `the_wipe_never_touches_the_delivery_ledgers`。
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FastDeleteDbnumResult {
    pub dbnum: u32,
    pub ref0s: Vec<String>,
    pub pe_rows: usize,
    pub noun_tables: usize,
    pub range_statements: usize,
    pub elapsed_ms: u64,
    /// `pe` 删光之后模型面还剩、另行清掉的行数（`inst_relate` + `tubi_relate`，按 `dbnum` 列数）：`pe` 从来没圈到过
    /// 的那些——按需生成对基线没落的库落的行、初始化中途留下的行（[`wipe_model_residue_after_delete_on`]）。
    /// 管身行整库清库自己先按 `dbnum` 列删了（[`wipe_dbnum_rows_on`]，2026-11-12），这里实际只会数到 `inst_relate`。
    /// 只有整库删除（[`delete_dbnum_fast`]）填它；回退重建 / 升级清库的残留由随后的初始化入口清，恒为 0。
    pub model_residue_rows: usize,
}

#[derive(Debug, Deserialize)]
struct Ref0Row {
    prefix: String,
    count: usize,
}

#[derive(Debug, Deserialize)]
struct NounRow {
    noun: String,
}

#[derive(Debug, Deserialize)]
struct CountRow {
    count: usize,
}

/// `GET /api/v1/dbnums/{dbnum}/data/above/{watermark}` 的回执（ADR-073 D5 保留的只读半边）：
/// 水位之上还有多少 `pe` 行、抽样几个 refno。它是清库之后自证「真的干净了」的唯一现成只读工具。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PruneAboveWatermarkPreview {
    pub dbnum: u32,
    pub target_watermark: i32,
    pub applied_sesno: i32,
    pub pe_rows: usize,
    pub sample_refnos: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct WatermarkRow {
    applied_sesno: Option<i32>,
    file_name: Option<String>,
    db_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct PrunePeRow {
    id: Thing,
    noun: String,
}

fn valid_table_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

pub(crate) fn range_of(table: &str, ref0: &str) -> String {
    format!("{table}:{ref0}_0..{ref0}_{RANGE_END}")
}

/// 本 Ref0 下全部 owner 的成员块，按 `pe_owner` 的复合 record id 一段区间圈住。
///
/// 边 id 固定是 `[OWNER_PE, 槽位]`（`ele_ops::pe_owner_edge` 与 `cata_closure` 两个写口
/// 同形），所以 owner 落在 Ref0 区间内的边天然是 id 连续的一段，不必再从 `pe` 侧
/// 图遍历把边 id 全捞进内存——百万级 PE 的库上，那两句 `array::flatten(SELECT
/// VALUE ->/<-pe_owner …)` 正是整库清理的耗时大头。顺带换来幂等：本语句不读
/// `pe`，上一次清库半途失败、`pe` 行已没而边还在时，下一轮仍能把边清掉（图遍历
/// 从空区间出发永远够不着它们）。
///
/// 少掉的 `->pe_owner` 方向（child 在本 Ref0、owner 在别处）在**整库**清理里是
/// 空扫：所有权链不跨库，而本 dbnum 解析出的每个 Ref0 都会各出一条本语句，
/// 同库跨 Ref0 的边由 owner 自己那条兜住。
///
/// 这个**跨 owner** 的区间形状恰是 `statement_check::is_owner_scoped_range`
/// 明令拒绝的写法。那道闸门守的是重放路径上「圈到别人头上还不报错」；这里两端
/// Ref0 同源、由权威 Ref0 集合导出，整段区间本来就要全删，所以安全——**仅限**
/// 整库清理。而 ADR-073 D3 / D5 之后库上也只剩整库清理这一种删法：按水位的部分裁剪
/// （`sesno > S` 谓词删 / 逐元素双向删）整段退役，`/data/above/{watermark}` 只剩 GET 预览的
/// `SELECT`（[`preview_prune_above_watermark`]）。
fn owner_range_of(ref0: &str) -> String {
    format!("pe_owner:[pe:{ref0}_0, NONE]..=[pe:{ref0}_{RANGE_END}, ..]")
}

/// 本 Ref0 下全部分支的隐式管身行，按 `tubi_relate` 的复合 record id 一段区间圈住（GitHub #147）。
///
/// 管身边的 id 是 `[分支 PE, 槽位]`（`model_db_adapter::RowBatch::render` 与 `cata_model::render_tubi_branch_replace`
/// 两个写口同形），不是 `<ref0>_<ref1>` 的字符串：[`range_of`] 那条字符串区间对它是空扫——删不到、数也数不到。
/// 写法与 [`owner_range_of`] 相同，边是不是登记成了图边都圈得住。
fn tube_range_of(ref0: &str) -> String {
    format!("tubi_relate:[pe:{ref0}_0, NONE]..=[pe:{ref0}_{RANGE_END}, ..]")
}

/// 本 Ref0 下全部构件的几何边，按 `geo_relate` 的复合 record id `[inst_info:⟨键⟩, inst_geo:⟨网格⟩]` 圈住。
///
/// 同样不在字符串区间里。登记成图边的行会随 `inst_info` 顶点一起被带走（`inst_info` 那段区间在删），所以它们
/// 实际清得掉；但历史上普通 `INSERT` 写的行 `in` 只是字段、不跟着顶点走，清完的核对也数不到这张表——按 id 区间
/// 删、按 id 区间数，两样都不再靠「顶点带走边」。
fn geo_edge_range_of(ref0: &str) -> String {
    format!("geo_relate:[inst_info:{ref0}_0, NONE]..=[inst_info:{ref0}_{RANGE_END}, ..]")
}

/// 一个库的隐式管身行，连同它们指着的盒与变换（GitHub #147）。
///
/// **行与它的盒 / 变换要一起删**（`model_db_adapter::render_tube_branch_resets` 同一条纪律）：管身的 `aabb` / `trans`
/// 按**身份**做键（`e3d_mesh_store::geometry_record_id`：`GeometryId::ImpliedTube` 的 SHA-256，64 位十六进制），
/// 不在任何 Ref0 区间里，只有顺着管身行上的指针才找得到；而插入一律 `INSERT IGNORE`。只删行的话，重建出来的同一段
/// 管身仍指着那条没被覆盖的旧盒、旧变换——身份没变、几何变了的管身从此停在清理之前的样子。所以每种圈法三句：
/// 先顺着指针删盒、删变换，再删行。
///
/// 两种圈法都要：按 `dbnum` 列（`idx_tubi_relate_dbnum`；`pe` 圈不到的残留、老的字符串 id 行也点得到）与按
/// 本库 Ref0 的复合键区间（[`tube_range_of`]；没带 `dbnum` 列的旧行也圈得住）。
fn render_tube_wipe(dbnum: u32, ref0s: &[String]) -> Vec<String> {
    let mut scopes = vec![(format!("tubi_relate WHERE dbnum = {dbnum}"), "AND")];
    scopes.extend(ref0s.iter().map(|ref0| (tube_range_of(ref0), "WHERE")));
    let mut statements = Vec::with_capacity(scopes.len() * 3);
    for (scope, glue) in scopes {
        // 指针为 NONE 的历史行要先滤掉：`DELETE` 见到 NONE 整句失败。
        for pointer in ["aabb", "world_trans"] {
            statements.push(format!(
                "DELETE (SELECT VALUE {pointer} FROM {scope} {glue} {pointer} != NONE);"
            ));
        }
        statements.push(format!("DELETE {scope};"));
    }
    statements
}

fn collect_ref0s(prefix_rows: Vec<Ref0Row>) -> anyhow::Result<(usize, Vec<String>)> {
    let pe_rows = prefix_rows.iter().map(|row| row.count).sum();
    let mut ref0s = prefix_rows
        .into_iter()
        .map(|row| {
            row.prefix
                .strip_prefix("pe:")
                .filter(|value| !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()))
                .map(str::to_owned)
                .with_context(|| format!("unexpected PE id prefix: {}", row.prefix))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    ref0s.sort_unstable();
    ref0s.dedup();
    Ok((pe_rows, ref0s))
}

fn pe_key(id: &Thing) -> anyhow::Result<String> {
    let rendered = id.to_string();
    let key = rendered
        .strip_prefix("pe:")
        .filter(|key| {
            !key.is_empty()
                && key
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'_')
        })
        .with_context(|| format!("unexpected PE record id: {rendered}"))?;
    Ok(key.to_owned())
}

async fn inspect_prune_rows(
    dbnum: u32,
    target_watermark: i32,
) -> anyhow::Result<(WatermarkRow, Vec<PrunePeRow>)> {
    if dbnum == 0 {
        bail!("dbnum must be greater than zero");
    }
    if target_watermark < 0 {
        bail!("target watermark must be non-negative");
    }
    let mut response = SUL_DB
        .query(format!(
            "SELECT applied_sesno, file_name, db_type FROM ONLY dbnum_watermark:{dbnum};\n\
             SELECT id, noun FROM pe WHERE dbnum = {dbnum} AND <int>sesno > {target_watermark} ORDER BY id;"
        ))
        .await
        .context("inspect rows above watermark")?
        .check()
        .context("inspect rows above watermark statement")?;
    let state = response
        .take::<Option<WatermarkRow>>(0)
        .context("decode dbnum watermark")?
        .with_context(|| format!("dbnum {dbnum} has no registered watermark"))?;
    let applied = state.applied_sesno.unwrap_or_default();
    if target_watermark > applied {
        bail!(
            "target watermark {target_watermark} is above applied_sesno {applied} for dbnum {dbnum}"
        );
    }
    let rows = response
        .take::<Vec<PrunePeRow>>(1)
        .context("decode rows above watermark")?;
    Ok((state, rows))
}

pub async fn preview_prune_above_watermark(
    dbnum: u32,
    target_watermark: i32,
) -> anyhow::Result<PruneAboveWatermarkPreview> {
    let (state, rows) = inspect_prune_rows(dbnum, target_watermark).await?;
    let mut sample_refnos = rows
        .iter()
        .take(20)
        .map(|row| pe_key(&row.id))
        .collect::<anyhow::Result<Vec<_>>>()?;
    sample_refnos.sort_unstable();
    Ok(PruneAboveWatermarkPreview {
        dbnum,
        target_watermark,
        applied_sesno: state.applied_sesno.unwrap_or_default(),
        pe_rows: rows.len(),
        sample_refnos,
    })
}

/// 一次「回退到水位」的回执（ADR-072 D2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RollbackReport {
    pub dbnum: u32,
    /// 退回到的 S。
    pub target_watermark: i32,
    pub intent: &'static str,
    /// 走了整库 wipe（`initialize` / `reinitialize`，S 恒为 0）。
    pub wiped: bool,
    /// 谓词删除的语句数与它们合成的事务数（`wiped` 时为 0）。
    pub statements: usize,
    pub transactions: usize,
    /// 历史库里没有 `dbnum` / `sesno` 两列的旧 noun / `ATT_UDA` 行谓词删够不着（计划 §9-6）。
    /// 点名而不是装作删干净了：那种库只能靠整库 wipe 回退。
    pub legacy_rows_note: Option<String>,
    pub elapsed_ms: u64,
}

/// 回退的两段渲染：谓词删除 + 控制面收口。
///
/// 分两段是因为**收口那一段是回退的提交点**：三水位退回 S、spatial epoch 递增、标记行删除
/// 必须同生同死，且排在全部删除之后。删除半途失败 → 水位没退、`writing` 还在 → 下一轮
/// 幂等重放（与 `wipe_dbnum_rows` 的「元数据阶段最后」同一条纪律）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RollbackRender {
    pub deletes: Vec<String>,
    pub control: Vec<String>,
}

impl RollbackRender {
    fn statements(&self) -> usize {
        self.deletes.len() + self.control.len()
    }
}

/// 模型面按 `model_sesno` 谓词删的三张表。逐根凭证行不在其中（`gen_root` 退役，ADR-079）：
/// 回退 / 清库时进程内账本那一页由调用方 `model_root_ledger::forget_dbnum` 作废。
const MODEL_FACE_TABLES: &[&str] = &["inst_relate", "inst_info", "tubi_relate"];

/// §4.3 的 2–6：全部是按 `(dbnum, sesno)` 的谓词 `DELETE`，一句 `SELECT` 都没有（W3）。
///
/// **不许给列套 `<int>`**（`docs/evidence/2026-09-10-rollback-predicate-index-measurement.md` §3.1）：
/// SurrealDB 2.1.4 的优化器见到列上的转型就整条放弃索引，EXPLAIN 直接回
/// `Iterate Table` + `Fallback {reason: "Unsupported value: <int> sesno"}`——每一次回退都变成
/// 全表扫（1112 实测 30 940 行的库上，扫的是 90 617 行的整张 `pe`）。去掉转型是纯收益：
/// 同一条谓词在 1112 上两种写法返回**一样的行数**（S=362 都是 30 939，S=724 都是 1），
/// 而计划变回 `Iterate Index`。老 `prune_above_watermark` 里那个 `<int>` 是防御性的，
/// 两个写口（`SPdmsElement::gen_sur_json` / `ElementRows::minimal_tombstone_row`）都写 JSON 数字。
///
/// **`pe` 行不删**（2026-09-10 改，计划 §4.3-2 原写着要删）。理由是量出来的，不是推的：
///
/// `pe` 是图顶点，删它会把挂在它身上的边一并带走——`tubi_relate` / `ref_rev` 那些是回退要的，
/// 可**「属主 → 本元素」那条 `pe_owner` 成员边也一起没了**，而边 id 是 `pe_owner:[属主, 槽位]`，
/// 槽位号只存在于**属主**的成员表里。属主没进本窗口（纯属性 Modified 的常态）时，S→T 重放
/// 只重建本元素自己名下的槽位，那条入边**补不回来**。一次性 `memory` 实例上的对照实测：
/// 属主 o31 名下 c30（sesno 43，本窗口改过）/ c33（41，没改），跑
/// `DELETE pe WHERE dbnum = 8000 AND sesno > 42` 之后 `pe_owner` 从 `[o31,0]+[o31,1]`
/// 只剩 `[o31,1]`（`docs/evidence/2026-09-10-rollback-predicate-index-measurement.md` §4；
/// fork 行为另见 `test::fork_surreal_compat::dual_pe_rows_replace_in_place_and_keep_their_edges`
/// 末段）。而 R1 验收②要求回退重跑之后 `pe_owner` 与一次成功逐表相等——两者打架。
///
/// 不删也收敛，因为**数据面本来就靠行幂等**（ADR-071 S3）：`pe` 是每个 refno 一行最新态，
/// 重放的 `INSERT … ON DUPLICATE KEY UPDATE`（`element_batch::PE_REPLACE_ASSIGNMENTS`，
/// 列清单与 `gen_sur_json` 一一对应）整行覆盖，先删那一步对 `pe` 从来不是必需的——元素批
/// 自己就是因为这条级联才不删 `pe`（见 `element_batch` 模块头「pe 行为什么不删」）。
/// noun 行与 `ATT_UDA` 行没有边挂着，照删不误：它们是「先删后插」的删那一半。
///
/// **代价说清楚**：`sesno > S` 的 `pe` 行会在回退之后、重跑之前短暂高于水位。同一窗口重放
/// 会把它们逐行覆盖，所以正常路径上是过渡态；只有「重放窗口比崩溃那次更窄」（会话预算截断）
/// 才会留下够不着的行，那一档由下一窗覆盖，或人工走
/// `DELETE /dbnums/{dbnum}/data/above/{watermark}`。文件被换回旧版本那一档不走这条路——
/// 它是 `Reinitialize`，整库 wipe。
///
/// **意图决定退哪几面**（t-664 ⑥，ADR-072 D3 的适用范围）：`ApplyWindow` 写过数据面 + 模型面
/// （房间边随模型块落，ADR-073 D1），两面都退、两水位都 min 到 S；`ModelOnly` 的 S 是模型水位，
/// 这类任务**没写过数据面**——退数据面等于把上一窗已经收口的 (S, applied] 数据行删掉、而重排的
/// ModelOnly 又不补数据，库就此缺一段
/// （`direct_window_replay_parity::a_model_only_task_killed_in_a_model_block_…` 钉的正是这一处）
/// ——所以只退模型面 + 房间边、`model_sesno` 退到 S，`applied_sesno` / `sesno` 不动；
/// `RoomOnly` 只写过房间边，只退房间边——库上没有房间水位可退（ADR-073 D2）。
/// `Initialize` / `Reinitialize` 不走这里（整库 wipe）。
pub(crate) fn render_rollback(
    dbnum: u32,
    target_watermark: i32,
    noun_tables: &[String],
    intent: crate::data_interface::write_state::WriteIntent,
) -> RollbackRender {
    use crate::data_interface::write_state::WriteIntent;
    let (data_face, model_face) = match intent {
        WriteIntent::ModelOnly => (false, true),
        WriteIntent::RoomOnly => (false, false),
        WriteIntent::ApplyWindow | WriteIntent::Initialize | WriteIntent::Reinitialize => {
            (true, true)
        }
    };

    let mut deletes = Vec::with_capacity(noun_tables.len() + MODEL_FACE_TABLES.len() + 5);
    if data_face {
        for table in noun_tables {
            deletes.push(format!(
                "DELETE {table} WHERE dbnum = {dbnum} AND sesno > {target_watermark};"
            ));
        }
    }
    // `pe` 行不在这张清单里（见本函数文档）。`ATT_UDA` 已经在 `noun_tables` 里——
    // 它同样是全大写表名，`noun_tables_on` 的 `INFO FOR DB` 过滤天然圈到它。
    if model_face {
        for table in MODEL_FACE_TABLES {
            deletes.push(format!(
                "DELETE {table} WHERE dbnum = {dbnum} AND model_sesno > {target_watermark};"
            ));
        }
        // `pe_ptset` 行上记的是这根发布时的 `sesno`（= 模型行的 `model_sesno` 口径），超过回退目标的行跟模型行一起退。
        deletes.push(format!(
            "DELETE pe_ptset WHERE dbnum = {dbnum} AND sesno > {target_watermark};"
        ));
    }
    // 房间面整库删（房间本来就是整库重算，边上不带 sesno）。两句谓词都发：`in.dbnum`
    // 圈本库的面板 / 房间那一端，`out.dbnum` 圈本库的构件那一端。只发 `in` 会漏掉跨库那一半——
    // 本库构件被别的库的面板算成成员时，边挂在对方库的 `in` 上，清掉本库构件之后那条边
    // 仍指着已经删掉的 `out`（issue #361 第六节「回退 / 清库时按构件一侧删房间边」）。
    // 边行上没有 `dbnum` 列（`room_model::render_room_edge_row` /
    // `render_room_panel_relate_write` 只写 `in / out / room_num / …`），所以只能走两端解引用。
    // 代价：解引用谓词用不上索引，这四句都是整表扫（审核 N8：SurrealDB 2.1.4 上 EXPLAIN 为
    // `Iterate Table`，见 `docs/evidence/2026-11-25-room-edge-delete-explain.md`）。回退与清库是
    // 低频路径，先这样；要快得给边行加两端库号的列并建索引。
    deletes.push(format!("DELETE room_relate WHERE in.dbnum = {dbnum};"));
    deletes.push(format!("DELETE room_relate WHERE out.dbnum = {dbnum};"));
    deletes.push(format!(
        "DELETE room_panel_relate WHERE in.dbnum = {dbnum};"
    ));
    deletes.push(format!(
        "DELETE room_panel_relate WHERE out.dbnum = {dbnum};"
    ));
    deletes.push(format!("DELETE {};", room_panel_anchor_scope_of(dbnum)));

    // 水位那一句：退哪几面就 min 哪几枚，都是 min 不是赋值——已经更低的水位不许被抬上来；
    // `state_revision` 前进，读者据它知道这一格换过代。
    let mut sets = Vec::with_capacity(5);
    if data_face {
        sets.push(format!(
            "applied_sesno = math::min([applied_sesno ?: 0, {target_watermark}])"
        ));
    }
    if model_face {
        sets.push(format!(
            "model_sesno = math::min([model_sesno ?: 0, {target_watermark}])"
        ));
    }
    if data_face {
        sets.push(format!("sesno = {target_watermark}"));
    }
    sets.push("state_revision = (state_revision ?? 0) + 1".to_owned());
    sets.push("updated_at = time::now()".to_owned());
    let control = vec![
        format!("UPDATE dbnum_watermark:{dbnum} SET {};", sets.join(", ")),
        // 回退删掉了 inst_relate / room_relate 行：epoch 不递增的话，重启会按指纹相等
        // 复用一棵还留着被删构件包围盒的树（ADR-010 D4 的幽灵形态）。
        crate::fast_model::aabb_tree::render_spatial_epoch_bump(),
        // 标记行最后删——它是回退的提交点：删除半途失败时 `writing` 还在，下一轮重放。
        crate::data_interface::write_state::render_clear(dbnum),
    ];
    RollbackRender { deletes, control }
}

/// 谓词删除按 [`tx_limits`](crate::data_interface::tx_limits) 合块：一笔事务装满字节 /
/// 写行上限就换一笔。
///
/// 换掉的是 `prune_above_watermark` 原先「逐 pe 键一笔事务」的写法——7997 一窗几千个元素
/// 回退要几千笔（计划 §9-1）。
pub(crate) fn chunk_into_transactions(
    statements: &[String],
    limits: crate::data_interface::tx_limits::DataTxLimits,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut chunk: Vec<&str> = Vec::new();
    let mut bytes = "BEGIN TRANSACTION;\nCOMMIT TRANSACTION;".len();
    for statement in statements {
        let cost = statement.len() + 1;
        let full = !chunk.is_empty()
            && (bytes + cost > limits.max_bytes || chunk.len() as u64 >= limits.max_write_rows);
        if full {
            out.push(wrap(&chunk));
            chunk.clear();
            bytes = "BEGIN TRANSACTION;\nCOMMIT TRANSACTION;".len();
        }
        bytes += cost;
        chunk.push(statement);
    }
    if !chunk.is_empty() {
        out.push(wrap(&chunk));
    }
    return out;

    fn wrap(chunk: &[&str]) -> String {
        format!(
            "BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
            chunk.join("\n")
        )
    }
}

/// 库里现存的 noun 表名（`INFO FOR DB` 的表清单里全大写 / 数字 / 下划线的那些）。
///
/// 不走 `SELECT noun FROM pe … GROUP BY noun`（清库那条路的写法）：那是一次整库读，而回退
/// 的白名单里没有它（§4.5）。`INFO FOR DB` 读的是 schema 而不是行，多圈进来的表（`UDA`
/// 字典等）不带 `dbnum` / `sesno` 列，谓词天然落空。
async fn noun_tables_on(db: &Surreal<Any>) -> anyhow::Result<Vec<String>> {
    let mut response = db
        .query("INFO FOR DB;")
        .await
        .context("list tables for rollback")?
        .check()
        .context("list tables for rollback statement")?;
    let info: Option<serde_json::Value> = response.take(0).context("decode INFO FOR DB")?;
    let mut tables: Vec<String> = info
        .as_ref()
        .and_then(|value| value.get("tables"))
        .and_then(|value| value.as_object())
        .map(|map| {
            map.keys()
                .filter(|name| valid_table_name(name))
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    tables.sort_unstable();
    tables.dedup();
    Ok(tables)
}

/// 见到 `writing{S,T}` 时把这个库 S 之后的痕迹删掉、三水位退回 S（ADR-072 D2）。
///
/// **它删痕迹让重放补齐，不是还原 S 版本的行**：一个 Modified 元素的 `pe` 行被整行替换成
/// (S, T] 版之后，回退是把它删掉，让 S→T 重放写回来（元素批 `Replace` 档整行覆盖、边
/// `INSERT RELATION IGNORE`）。所以名字叫「回退到水位」，不叫还原。
///
/// 排队那一步（§4.3-8）不在这里：本函数同时是运维端点 `DELETE /dbnums/{dbnum}/data/above/…`
/// 的核心，那条路的契约是「队列保持暂停，让人先看结果」。启动扫描的重排在
/// [`startup_reconcile::rollback_unfinished_writes`](crate::data_interface::startup_reconcile::rollback_unfinished_writes)，
/// 任务开工前那一次由任务自己的 S→T 顶上。
///
/// 读写都落在传进来的 `db` 上（整库 wipe、标记行、痕迹删除三处同一个库）；进程内那几份
/// 作废是**本进程**的记忆，与库无关，照样按 `dbnum` 作废。
pub async fn rollback_to_watermark(
    db: &Surreal<Any>,
    dbnum: u32,
    target_watermark: i32,
    intent: crate::data_interface::write_state::WriteIntent,
) -> anyhow::Result<RollbackReport> {
    if dbnum == 0 {
        bail!("dbnum must be greater than zero");
    }
    if target_watermark < 0 {
        bail!("target watermark must be non-negative");
    }
    let started = Instant::now();

    // 初始化 / 重初始化的 S 恒为 0：库里本来就没有「S 版本」可退，整库清空重排（§4.3-1）。
    if intent.wipes_whole_dbnum() {
        let wipe = wipe_dbnum_for_reinit_on(db, dbnum).await?;
        crate::data_interface::write_state::clear_marker_on(db, dbnum).await?;
        return Ok(RollbackReport {
            dbnum,
            target_watermark: 0,
            intent: intent.as_str(),
            wiped: true,
            statements: 0,
            transactions: 0,
            legacy_rows_note: None,
            elapsed_ms: started.elapsed().as_millis() as u64 + wipe.elapsed_ms,
        });
    }

    let _commit_guard = crate::data_interface::batch_worker::DATA_COMMIT_SERIAL
        .lock()
        .await;
    let _state_guard = crate::data_interface::dbnum_state::DBNUM_STATE_WRITE_GATE
        .write()
        .await;

    let report = rollback_to_watermark_on(db, dbnum, target_watermark, intent).await?;

    // 进程内那一半（§4.3-7）：镜像格作废（下一次读回填）、空间树置脏，启动判据落到指针重建；
    // 生成根账本这一页整页作废（ADR-079）——S 之后生成的根的「成了 / 失败了」都随痕迹一起退，
    // 由 S→T 重放重记。
    crate::data_interface::dbnum_state::DbnumState::invalidate_mirrored(dbnum);
    crate::data_interface::model_root_ledger::forget_dbnum(dbnum);
    crate::fast_model::aabb_tree::mark_aabb_tree_dirty();

    Ok(RollbackReport {
        elapsed_ms: started.elapsed().as_millis() as u64,
        ..report
    })
}

/// [`rollback_to_watermark`] 的持久层那一半：渲染 → 合块 → 执行。
///
/// 单拎出来是为了让 `mem://` 崩溃点重放对拍能在自己的实例上跑同一份渲染（对拍的是生产
/// 写法，不是测试自己拼的 SQL）。锁与进程内作废都在公开入口那边；整库 wipe 那一档
/// （`Initialize` / `Reinitialize`，§4.3-1）这里也走得通——同一份 [`wipe_dbnum_rows_on`]
/// 渲染，只是不拿锁、不翻按需读路。
pub(crate) async fn rollback_to_watermark_on(
    db: &Surreal<Any>,
    dbnum: u32,
    target_watermark: i32,
    intent: crate::data_interface::write_state::WriteIntent,
) -> anyhow::Result<RollbackReport> {
    let started = Instant::now();
    if intent.wipes_whole_dbnum() {
        // 初始化的 S 恒为 0：库里没有「S 版本」可退，整库清空（水位行清值不删行）；
        // 标记行最后删——它是回退的提交点（§4.3-6）。
        let wipe = wipe_dbnum_rows_on(db, dbnum, WatermarkDisposal::ResetForReinit).await?;
        db.query(crate::data_interface::write_state::render_clear(dbnum))
            .await
            .with_context(|| format!("rollback dbnum {dbnum} clear write marker after wipe"))?
            .check()
            .with_context(|| {
                format!("rollback dbnum {dbnum} clear write marker after wipe statement")
            })?;
        return Ok(RollbackReport {
            dbnum,
            target_watermark: 0,
            intent: intent.as_str(),
            wiped: true,
            statements: 0,
            transactions: 0,
            legacy_rows_note: None,
            elapsed_ms: started.elapsed().as_millis().max(wipe.elapsed_ms as u128) as u64,
        });
    }
    let noun_tables = noun_tables_on(db).await?;
    let render = render_rollback(dbnum, target_watermark, &noun_tables, intent);
    let batches = chunk_into_transactions(
        &render.deletes,
        crate::data_interface::tx_limits::data_tx_limits(),
    );
    for (index, batch) in batches.iter().enumerate() {
        db.query(batch)
            .await
            .with_context(|| format!("rollback dbnum {dbnum} delete batch {index}"))?
            .check()
            .with_context(|| format!("rollback dbnum {dbnum} delete batch {index} statement"))?;
    }
    let control =
        render_transactional_phase(&render.control).expect("control plane is never empty");
    db.query(control)
        .await
        .with_context(|| format!("rollback dbnum {dbnum} watermark and marker"))?
        .check()
        .with_context(|| format!("rollback dbnum {dbnum} watermark and marker statement"))?;
    if std::ptr::eq(db, &*aios_core::SUL_DB) {
        crate::fast_model::room_anchor_sync::invalidate_synced_generation();
    }

    Ok(RollbackReport {
        dbnum,
        target_watermark,
        intent: intent.as_str(),
        wiped: false,
        statements: render.statements(),
        transactions: batches.len() + 1,
        legacy_rows_note: Some(format!(
            "noun 行与 ATT_UDA 行按 (dbnum, sesno) 谓词删（本库 schema 里 {} 张候选表）：\
             本次改造之前写下的旧行没有这两列，谓词够不着，那种库只能靠整库重建回退",
            noun_tables.len()
        )),
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// 元数据阶段对水位行的两种处置。
///
/// 快删端点（运维排障）删行——库从此回到「从未登记」；回退重建（ADR-021）
/// **清值不删行**——登记身份必须原地留下，否则下一轮 classify 会把这个库误判
/// 成首次登记。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WatermarkDisposal {
    DropRow,
    ResetForReinit,
    RestartInitializationData,
}

/// 模型水位那半句（ADR-060 D8）。整库清库的 `ResetForReinit` 把它接在数据水位后面、
/// 同一句 `UPDATE` 里；整库模型清理单独成句，字面量必须同一份。
const MODEL_WATERMARK_RESET: &str = "model_sesno = 0, model_sesno_time = NONE, \
     model_settled_at = NONE, model_lazy_roots = NONE, model_dead_roots = NONE, \
     model_roots_observed_at = NONE";

fn is_model_face_range_table(table: &str) -> bool {
    table != "pe" && table != "ref_rev"
}

/// 房间归属边的表。模型面的表里只有它在整库模型清理里不按 id 的 Ref0 区间圈（[`room_member_scope_of`]）。
const ROOM_MEMBER_EDGE_TABLE: &str = "room_relate";

/// 本 Ref0 下全部构件名下的房间归属边：`room_relate` 里构件端（`out`）落在本 Ref0 区间里的那些。与 [`range_of`]
/// 同一种用法——接在 `DELETE` / `SELECT count() … FROM` 后面，区间两端也是同一对。
///
/// **为什么不按 id 区间**：`room_relate` 的 id 是 `{面板}_{构件}`、`in` 是面板、`out` 是构件
/// （`room_model::render_room_edge_row`），id 的 Ref0 区间与 `in.dbnum` 圈到的都是**面板**在本库的边。而边归构件
/// 所在的库管：逐根生成按构件先删后写（ADR-073 D1，`room_model::render_root_room_edges`），清完之后重新生成的
/// 只有本库的构件。按面板端删，**别的库的构件**算在本库面板名下的边就删掉了、没有人再写回来；本库构件算在
/// **别的库的面板**名下的边又一条没清到。2026-11-22 实测：7330、1112 初始化完有 7,365 条边（面板都在 7997），
/// 在 7997 上按需生成过一个节点、再初始化 7997，初始化入口清残留把这 7,365 条全删了，总数 59,314（应为 66,679），
/// 要手工「重新初始化房间模型」才回来。
///
/// 代价：`out` 够不着 `unique_room_relate (in, out)` 的前缀，这一句是整表扫（`unit_room_snapshot` 记的量：15.7 万条
/// 边上约 0.7 秒一句），每个 Ref0 一句。整库模型清理是低频的人工 / 初始化入口操作，付得起；它不读 `pe`（本库 `pe`
/// 一行都没有的残留档照样圈得住），也不靠边是不是登记成了图边。
fn room_member_scope_of(ref0: &str) -> String {
    format!("{ROOM_MEMBER_EDGE_TABLE} WHERE out >= pe:{ref0}_0 AND out <= pe:{ref0}_{RANGE_END}")
}

/// 本库的房间面板锚点：`room_panel_anchor` 的记录 id 是面板的 `<ref0>_<ref1>`（归属面板所在库）。
///
/// 同时匹配 `dbnum = {dbnum}`（`room_anchor_sync` 写入的面板库号，房间库尚未属性解析入库、`pe` 无行时
/// 也能精准圈到本库）与 `type::thing('pe', record::id(id)).dbnum = {dbnum}`（兜底此前未带 `dbnum` 列的
/// 历史锚点行）。两支都只认本库 `dbnum`，绝不误删其它库的锚点；不含 `SELECT`，满足回退 W3 纪律。
fn room_panel_anchor_scope_of(dbnum: u32) -> String {
    format!(
        "room_panel_anchor WHERE dbnum = {dbnum} OR type::thing('pe', record::id(id)).dbnum = {dbnum}"
    )
}

/// 整库模型清理里按 id 的 Ref0 区间删 / 数的表：模型面的表去掉 `room_relate`。
fn is_ranged_model_face_table(table: &str) -> bool {
    is_model_face_range_table(table) && table != ROOM_MEMBER_EDGE_TABLE
}

/// 整库模型面要删 / 要改的语句。区间删的表清单就是 `RANGE_TABLES` 去掉 `pe` / `ref_rev`
/// （不另抄一份），其中 `room_relate` 不按 id 区间删、按构件端删（[`room_member_scope_of`]）；
/// `room_panel_relate` 再按 `in.dbnum` 删一次——边上没有 `dbnum` 列，Ref0 区间够不着「id 前缀不在
/// 本库 Ref0 集合里」的边。元数据是 spatial epoch 与模型水位半边，并让 `state_revision` 前进一步。
pub(crate) struct ModelFaceRender {
    /// 复合键的两张边表（GitHub #147）：管身边连同它们指着的盒与变换（[`render_tube_wipe`]）、几何边
    /// （[`geo_edge_range_of`]）。**排在 `range_deletes` 之前执行**：管身的盒与变换只有顺着还在的管身行才找得到。
    /// 整库清库的三段语句（[`render_delete_phases`]）不取这一栏；它的执行入口（[`wipe_dbnum_rows_on`]）在删任何
    /// 东西之前单独发这一栏——那条路还要赶在 `pe` 顶点被删之前。
    pub composite_deletes: Vec<String>,
    /// 模型面的表按 id 的 Ref0 区间删的那些——`room_relate` 不在里面（[`is_ranged_model_face_table`]）。
    pub range_deletes: Vec<String>,
    /// 房间边与面板锚点按谓词删的那几句：`room_relate` 每个 Ref0 一句、按构件端（[`room_member_scope_of`]）；
    /// `room_panel_relate` 一句、按 `in.dbnum`（房间与它的面板同库，id 区间之外再兜一次）；
    /// `room_panel_anchor` 一句、按面板所在库（[`room_panel_anchor_scope_of`]，无 `pe` / 历史行都能圈到本库）。
    pub room_predicates: Vec<String>,
    pub metadata: Vec<String>,
}

pub(crate) fn render_model_face_wipe(dbnum: u32, ref0s: &[String]) -> ModelFaceRender {
    let mut composite_deletes = render_tube_wipe(dbnum, ref0s);
    composite_deletes.extend(
        ref0s
            .iter()
            .map(|ref0| format!("DELETE {};", geo_edge_range_of(ref0))),
    );
    let mut range_deletes = Vec::new();
    for ref0 in ref0s {
        for table in RANGE_TABLES
            .iter()
            .copied()
            .filter(|table| is_ranged_model_face_table(table))
        {
            range_deletes.push(format!("DELETE {};", range_of(table, ref0)));
        }
    }
    let mut room_predicates: Vec<String> = ref0s
        .iter()
        .map(|ref0| format!("DELETE {};", room_member_scope_of(ref0)))
        .collect();
    room_predicates.push(format!(
        "DELETE room_panel_relate WHERE in.dbnum = {dbnum};"
    ));
    room_predicates.push(format!(
        "DELETE room_panel_relate WHERE out.dbnum = {dbnum};"
    ));
    room_predicates.push(format!("DELETE {};", room_panel_anchor_scope_of(dbnum)));
    let metadata = vec![
        crate::fast_model::aabb_tree::render_spatial_epoch_bump(),
        format!(
            "UPDATE dbnum_watermark:{dbnum} SET {MODEL_WATERMARK_RESET}, \
             state_revision = (state_revision ?? 0) + 1;"
        ),
    ];
    ModelFaceRender {
        composite_deletes,
        range_deletes,
        room_predicates,
        metadata,
    }
}

/// Render separate checked phases. A giant optimistic transaction conflicts
/// with the watcher's periodic observation write on large DBNUMs. Metadata is
/// deliberately last, so a failed data phase never advertises an initialized
/// database as cleanly deleted; within it the watermark disposal is the final
/// statement — it is the wipe's commit point, so a half-done wipe keeps the
/// old watermark and the next verdict retries idempotently.
///
/// 模型面的区间删与 spatial epoch 来自 [`render_model_face_wipe`]，和整库模型清理
/// 是同一份渲染。`ref_rev` / noun / `pe` 仍是数据面，按原顺序插回去，整段语句与
/// 抽出之前逐字相同。
///
/// `room_relate` 例外（2026-11-22）：整库模型清理改按构件端删它，那一句不在 `range_deletes` 里；这里照旧自己渲
/// id 区间那一句，三种处置的语句与此前逐字相同（`the_whole_library_wipe_still_deletes_room_relate_by_its_id_range`）。
/// 整库清库连 `pe` 一起删，登记成图边的 `room_relate` 只要有一端是本库的 `pe` 就跟着顶点一起没了——别的库的
/// 构件算在本库面板名下的边也在其中，而随后的重新初始化只重算本库的构件。那是这条路此前就有的行为，
/// 按构件端圈也改不了它（删的是顶点），这次没有动。
fn render_delete_phases(
    dbnum: u32,
    ref0s: &[String],
    noun_tables: &[String],
    watermark: WatermarkDisposal,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let model = render_model_face_wipe(dbnum, ref0s);
    let mut model_deletes = model.range_deletes.iter();
    let mut relations = Vec::new();
    let mut ranges = Vec::new();
    for ref0 in ref0s {
        relations.push(format!("DELETE {};", owner_range_of(ref0)));
        for table in RANGE_TABLES.iter().copied().filter(|table| *table != "pe") {
            // `render_model_face_wipe` 渲好的区间删只有这些表的；`room_relate` 不在其中（那条路按构件端删），
            // 与数据面的 `ref_rev` 一样在这里自己按 id 区间渲。
            let from_model_face = is_ranged_model_face_table(table);
            if watermark == WatermarkDisposal::RestartInitializationData && table != "ref_rev" {
                if from_model_face {
                    let _ = model_deletes.next();
                }
                continue;
            }
            if from_model_face {
                ranges.push(
                    model_deletes
                        .next()
                        .expect("model-face range delete")
                        .clone(),
                );
            } else {
                ranges.push(format!("DELETE {};", range_of(table, ref0)));
            }
        }
        for table in noun_tables {
            ranges.push(format!("DELETE {};", range_of(table, ref0)));
        }
        // `ATT_UDA` 不是 `pe.noun`，也不进 `RANGE_TABLES`（那份清单会流进整库模型清理）。
        // 基线重解析是 `INSERT IGNORE`，不清它的话旧属性行会赢，删掉的元件留下孤儿。
        // 三种水位处置都清：它是数据面，`RestartInitializationData` 同样要清数据面。
        ranges.push(format!("DELETE {};", range_of("ATT_UDA", ref0)));
        ranges.push(format!("DELETE {};", range_of("pe", ref0)));
    }
    debug_assert!(model_deletes.next().is_none());
    // 第二条异步账的三张表（模型意图队列 / 恢复记录 / 副作用队列）不再逐库清：它们整体退役
    // （ADR-072 D5），随 `retire_publish_run_tables` 的 `REMOVE TABLE IF EXISTS` 一次删掉，
    // 清库路上再点名它们只是给退役表续命。
    // 逐根凭证行不再有（`gen_root` 退役，ADR-079）：整库 wipe / 删库之后「这根已经生成到 T」的旧说法
    // 只可能活在进程内账本里，由调用方 `model_root_ledger::forget_dbnum` 一页作废（`wipe_dbnum_for_reinit`
    // 的调用方与删库口都做）。
    let mut metadata = Vec::new();
    match watermark {
        WatermarkDisposal::DropRow => {
            metadata.push(format!("DELETE dbnum_watermark:{dbnum};"));
        }
        WatermarkDisposal::ResetForReinit | WatermarkDisposal::RestartInitializationData => {
            // 清库删掉了 room_relate / inst_relate 行：epoch 不递增的话，崩溃
            // 重启会按指纹相等复用一棵还留着被删构件包围盒的树（ADR-010 D4 的
            // 幽灵形态借崩溃复活）。放在水位处置之前、同一元数据阶段提交。
            // 与整库模型清理同一句 epoch。模型水位半边接在数据水位后面，仍是同一句
            // UPDATE（分开写就有半清状态）。四格计数回到 NONE 而不是 0——清完还没
            // 观察过，「未观察」不是「观察到零个」（M5）。
            metadata.push(model.metadata[0].clone());
            metadata.push(format!(
                "UPDATE dbnum_watermark:{dbnum} SET applied_sesno = 0, sesno = 0, \
                 applied_sesno_time = NONE, confirmed_empty_baseline_sesno = NONE, \
                 {MODEL_WATERMARK_RESET};"
            ));
        }
    }
    (relations, ranges, metadata)
}

/// 清库后置条件：PE 归零，且每个 Ref0 的 `pe_owner` 区间也归零。
///
/// 边现在按 id 区间删，残留检查就落在同一套坐标里——一次区间扫描的代价，换来
/// 这条语句自证：只数 PE 的话，删边语句写歪（区间圈错、上界漏写被引擎默默接受）
/// 不会让任何东西喊一声。语句顺序与 `ref0s` 一致，调用方按下标逐个取。
fn render_verify_query(dbnum: u32, ref0s: &[String]) -> String {
    let mut sql = format!("SELECT count() AS count FROM pe WHERE dbnum = {dbnum} GROUP ALL;");
    for ref0 in ref0s {
        sql.push_str(&format!(
            "\nSELECT count() AS count FROM {} GROUP ALL;",
            owner_range_of(ref0)
        ));
    }
    sql
}

async fn execute_phase(
    db: &Surreal<Any>,
    label: &str,
    statements: &[String],
) -> anyhow::Result<()> {
    if statements.is_empty() {
        return Ok(());
    }
    db.query(statements.join("\n"))
        .await
        .with_context(|| format!("{label} transport failed"))?
        .check()
        .with_context(|| format!("{label} statement failed"))?;
    Ok(())
}

fn render_transactional_phase(statements: &[String]) -> Option<String> {
    (!statements.is_empty()).then(|| {
        format!(
            "BEGIN TRANSACTION;\n{}\nCOMMIT TRANSACTION;",
            statements.join("\n")
        )
    })
}

async fn execute_transactional_phase(
    db: &Surreal<Any>,
    label: &str,
    statements: &[String],
) -> anyhow::Result<()> {
    let Some(sql) = render_transactional_phase(statements) else {
        return Ok(());
    };
    db.query(sql)
        .await
        .with_context(|| format!("{label} transport failed"))?
        .check()
        .with_context(|| format!("{label} statement failed"))?;
    Ok(())
}

/// Delete all persisted rows owned by `dbnum` using Ref0 record-id ranges.
///
/// The HTTP caller stops dispatch first. These locks additionally serialize
/// against staged commit and scan-observation writes for internal callers.
///
/// 库里的行没了，进程里记着「这个库有什么」的两份记忆也得跟着作废——与 [`wipe_dbnum_for_reinit`]
/// 同一条纪律：模型投影 `clear_dbnum`；CATA 已落库 memo（plan 2026-09-15 D6）整份忘掉。删的若是
/// 目录库，它的依赖行正是别的任务会因 memo 跳过不发的那些；删的是 DESI 库时按目录库分不出哪些该留。
/// 不作废的话这个进程剩下的任务都当那些行还在，缺行要等到重启才补得回来。
pub async fn delete_dbnum_fast(dbnum: u32) -> anyhow::Result<FastDeleteDbnumResult> {
    let mut result = wipe_dbnum_rows(dbnum, WatermarkDisposal::DropRow).await?;
    // 上面那一趟的范围取自本库 `pe` 行；`pe` 从来没圈到过的模型行（按需生成对基线没落的库落的、初始化中途
    // 留下的）它够不着，此前这里回成功、那些行原样留着（GitHub #146）。整库删除不该把它们留下。
    result.model_residue_rows = wipe_model_residue_after_delete_on(&SUL_DB, dbnum).await?;
    crate::data_interface::projection_removal::clear_dbnum(dbnum, false)?;
    // 生成根账本这一页随库一起没了（ADR-079）：库里没有逐根的行，进程里也不该再记着它们。
    crate::data_interface::model_root_ledger::forget_dbnum(dbnum);
    crate::data_interface::cata_dependency::forget_persisted_catalogue_rows(
        crate::data_interface::cata_dependency::ForgetScope::Everything,
    );
    Ok(result)
}

/// 回退整库重建的清库半边（ADR-021）：数据、派生行、noun 行与队列残留
/// 全删，但水位行**清值不删行**（登记身份保留、`applied_sesno = 0`）并在同一
/// 元数据阶段递增 spatial epoch。清完恰好落进 worker 现成的
/// `needs_initial_load` → `initialize_dbnum_baseline` 分支，由基线按首次导入
/// 重新解析当前文件。
///
/// 调用方限定：只在冻结点复核仍判回退（`FileAnomaly::requires_reinit`）时由
/// 数据批次 worker 执行体调用——扫描路径只分类入队，破坏性动作必须留在
/// `startup_autorun` / 队列暂停这道闸门之内（源码钉 `scan_paths_never_wipe`）。
/// 失败时水位处置尚未执行（它是元数据阶段的最后一句），下一轮仍判回退、
/// 幂等重放。
pub(crate) async fn wipe_dbnum_for_reinit(dbnum: u32) -> anyhow::Result<FastDeleteDbnumResult> {
    wipe_dbnum_for_reinit_on(&SUL_DB, dbnum).await
}

/// 同 [`wipe_dbnum_for_reinit`]，删的是 `db` 那个库的行（`pe` 事件核对查 `db`，两把写库锁照拿）。
/// 进程内那两份记忆是本进程的，照样作废。
pub(crate) async fn wipe_dbnum_for_reinit_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<FastDeleteDbnumResult> {
    let result = wipe_dbnum_rows_guarded_on(db, dbnum, WatermarkDisposal::ResetForReinit).await?;
    // 进程内模型面与整库模型清理同一串。目录 memo 是数据面，只有整库重建才作废。
    forget_dbnum_model_in_process(dbnum, false)?;
    crate::data_interface::cata_dependency::forget_persisted_catalogue_rows(
        crate::data_interface::cata_dependency::ForgetScope::Everything,
    );
    Ok(result)
}

/// 进程内「这个库的模型」作废：投影（走删除入口，`spool_tombstones` 时先落读透墓碑，落不下就一样都
/// 不动）、生成根账本、空间树，并把读路由翻到内存。整库重建与整库模型清理共用；**不**动目录 memo
/// （那是数据面）。
fn forget_dbnum_model_in_process(dbnum: u32, spool_tombstones: bool) -> anyhow::Result<()> {
    crate::data_interface::projection_removal::clear_dbnum(dbnum, spool_tombstones)?;
    crate::data_interface::model_root_ledger::forget_dbnum(dbnum);
    crate::fast_model::aabb_tree::mark_aabb_tree_dirty();
    crate::data_interface::model_read_route::announce_source_changed(
        dbnum,
        crate::data_interface::model_read_route::ModelReadSource::Memory,
    );
    Ok(())
}

/// 升级批次的清库：与 [`wipe_dbnum_for_reinit`] 清同一份解析行和模型行，另外删掉这个库
/// 引用过的内容寻址几何（`inst_geo`、哈希 `aabb`、`.mesh`）。
///
/// 网格键在生成锁和写库锁之内、删行之前从库上的 `inst_relate` 收。`inst_geo` 不按 Ref0
/// 寻址，行一删就收不出来。升级当时读路由经常是内存，投影里没有这一代的键，所以这里
/// 固定收库上那一份，不看路由。几何文件排在删行之后。单位几何 1、2、3 不删。
/// 人工重新解析和回退重建不走这里。
pub async fn wipe_dbnum_for_upgrade(dbnum: u32) -> anyhow::Result<FastDeleteDbnumResult> {
    wipe_dbnum_for_upgrade_on(&SUL_DB, dbnum).await
}

/// [`wipe_dbnum_for_upgrade`] 的库那一半：删的是 `db` 那个库的行与几何，锁与进程内作废
/// 与公开入口同一串（那些是本进程的，与哪个库无关）。
pub(crate) async fn wipe_dbnum_for_upgrade_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<FastDeleteDbnumResult> {
    if dbnum == 0 {
        bail!("dbnum must be greater than zero");
    }
    let _generation = match crate::fast_model::e3d_model_service::try_lock_db_generation(dbnum) {
        Ok(guard) => guard,
        Err(_) => bail!("dbnum {dbnum} 有生成在飞，升级清库拒绝、一行不删"),
    };
    // 任务在飞锁不试：升级清库只在任务自己的重建阶段里跑，那把锁就在调用方手里。
    let queued = match crate::fast_model::model_write_behind::quiesce_dbnum_for_wipe(dbnum) {
        Ok(queued) => queued,
        Err(busy) => bail!("{busy}，升级清库拒绝、一行不删"),
    };
    if queued.purged + queued.stale > 0 {
        println!(
            "[upgrade-wipe] dbnum={dbnum} 摘掉写后台排队 {} 根（顺带摘掉过期条目 {} 根）",
            queued.purged, queued.stale
        );
    }
    super::pe_batch::require_no_event_on(db).await?;
    let started = Instant::now();
    let commit_guard = crate::data_interface::batch_worker::DATA_COMMIT_SERIAL
        .lock()
        .await;
    let state_guard = crate::data_interface::dbnum_state::DBNUM_STATE_WRITE_GATE
        .write()
        .await;
    // 升级清的是库上这一代。读路由这时常常已经是内存（模型水位落后，或重新解析任务在飞），
    // 进程内投影还没有键。键必须从即将删掉的 `inst_relate` 上收，不能按路由跳过。
    // 整库模型清理仍看路由：那条路在「只写内存」时不该去删库上另一代的几何。
    let keys = mesh_purge::dbnum_mesh_ids_on(db, dbnum).await?;
    let mut result = wipe_dbnum_rows_on(db, dbnum, WatermarkDisposal::ResetForReinit).await?;
    forget_dbnum_model_in_process(dbnum, false)?;
    crate::data_interface::cata_dependency::forget_persisted_catalogue_rows(
        crate::data_interface::cata_dependency::ForgetScope::Everything,
    );
    drop(state_guard);
    drop(commit_guard);
    let geometry = mesh_purge::purge_geometry(db, keys.clone(), true).await?;
    delete_aabb_mesh_rows(db, &keys).await?;
    println!(
        "存储架构升级：dbnum={dbnum} 已清网格几何（{}）",
        geometry.note()
    );
    result.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(result)
}

/// 整库升级前清掉的共享解析数据。`rows` 是这些目录库清掉之前的 `pe` 行数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedParseWipeReport {
    pub catalogues: usize,
    pub rows: usize,
}

/// 目录库号：依赖状态行 ∪ MDB 里的 CATA 库，去掉 0，升序去重。
pub(crate) fn union_catalogue_dbnums(
    from_state: impl IntoIterator<Item = u32>,
    from_mdb: impl IntoIterator<Item = u32>,
) -> Vec<u32> {
    let mut dbnums = from_state
        .into_iter()
        .chain(from_mdb)
        .filter(|dbnum| *dbnum != 0)
        .collect::<Vec<_>>();
    dbnums.sort_unstable();
    dbnums.dedup();
    dbnums
}

/// 整库升级开始时清共享解析数据：目录库的 `pe` / noun / `ATT_UDA` / `pe_owner` / `ref_rev`、
/// `cata_dependency_state`、全部 `parse_error`，然后作废目录 memo。
///
/// 不动 `dbnum_watermark` 和交付台账。失败时调用方不得排重新解析批次；再发起一次是幂等的。
/// 锁序与 [`wipe_dbnum_rows`] 相同。
pub async fn wipe_shared_parse_rows_for_upgrade() -> anyhow::Result<SharedParseWipeReport> {
    super::pe_batch::require_no_event_on(&SUL_DB).await?;
    let _commit_guard = crate::data_interface::batch_worker::DATA_COMMIT_SERIAL
        .lock()
        .await;
    let _state_guard = crate::data_interface::dbnum_state::DBNUM_STATE_WRITE_GATE
        .write()
        .await;
    let dbnums = catalogue_dbnums_for_upgrade().await?;
    let report = wipe_shared_parse_rows_on(&SUL_DB, &dbnums).await?;
    crate::data_interface::cata_dependency::forget_persisted_catalogue_rows(
        crate::data_interface::cata_dependency::ForgetScope::Everything,
    );
    Ok(report)
}

/// [`wipe_shared_parse_rows_for_upgrade`] 的库那一半，给 `mem://` 用例在自己的实例上跑。
/// 不碰进程内目录 memo，也不读 MDB：目录库号由调用方传入。
pub(crate) async fn wipe_shared_parse_rows_on(
    db: &Surreal<Any>,
    catalogue_dbnums: &[u32],
) -> anyhow::Result<SharedParseWipeReport> {
    let dbnums = union_catalogue_dbnums(catalogue_dbnums.iter().copied(), std::iter::empty());
    let mut planned = Vec::with_capacity(dbnums.len());
    let mut rows = 0usize;
    for dbnum in &dbnums {
        let (pe_rows, ref0s, noun_tables) = collect_dbnum_ref0s_on(db, *dbnum).await?;
        rows += pe_rows;
        let (relations, ranges) = render_catalogue_parse_wipe(&ref0s, &noun_tables);
        planned.push((*dbnum, ref0s, relations, ranges));
    }
    for (dbnum, _, relations, ranges) in &planned {
        execute_phase(db, "delete catalogue owner relations", relations).await?;
        execute_phase(db, "delete catalogue parse ranges", ranges).await?;
        execute_phase(
            db,
            "delete catalogue dependency state",
            &[format!("DELETE cata_dependency_state:{dbnum};")],
        )
        .await?;
    }
    execute_phase(
        db,
        "delete parse errors",
        &["DELETE parse_error;".to_string()],
    )
    .await?;
    for (dbnum, ref0s, _, _) in &planned {
        assert_parse_face_gone(db, *dbnum, ref0s).await?;
        crate::data_interface::dbnum_state::DbnumState::invalidate_mirrored_on(db, *dbnum);
    }
    Ok(SharedParseWipeReport {
        catalogues: dbnums.len(),
        rows,
    })
}

/// 目录库的解析行。不含模型面，也不动水位和交付台账：那些行按目录库号存放，
/// 设计库自己的清库够不着它们。
fn render_catalogue_parse_wipe(
    ref0s: &[String],
    noun_tables: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut relations = Vec::new();
    let mut ranges = Vec::new();
    for ref0 in ref0s {
        relations.push(format!("DELETE {};", owner_range_of(ref0)));
        ranges.push(format!("DELETE {};", range_of("ref_rev", ref0)));
        for table in noun_tables {
            if table == "ATT_UDA" {
                continue;
            }
            ranges.push(format!("DELETE {};", range_of(table, ref0)));
        }
        ranges.push(format!("DELETE {};", range_of("ATT_UDA", ref0)));
        ranges.push(format!("DELETE {};", range_of("pe", ref0)));
    }
    (relations, ranges)
}

async fn catalogue_dbnums_for_upgrade() -> anyhow::Result<Vec<u32>> {
    let from_state = dependency_state_dbnums_on(&SUL_DB).await?;
    let from_mdb = catalogue_dbnums_declared().await?;
    Ok(union_catalogue_dbnums(from_state, from_mdb))
}

async fn dependency_state_dbnums_on(db: &Surreal<Any>) -> anyhow::Result<Vec<u32>> {
    let mut response = db
        .query("SELECT VALUE dbnum FROM cata_dependency_state;")
        .await
        .context("读取 cata_dependency_state 失败")?
        .check()
        .context("读取 cata_dependency_state 失败")?;
    let dbnums: Vec<Option<u32>> = response
        .take(0)
        .context("解码 cata_dependency_state 的库号失败")?;
    Ok(dbnums.into_iter().flatten().collect())
}

async fn catalogue_dbnums_declared() -> anyhow::Result<Vec<u32>> {
    let option = aios_core::get_db_option().clone();
    tokio::task::spawn_blocking(move || {
        let membership = match crate::data_interface::mdb_membership::get(
            &option.project_name,
            &option.mdb_name,
        ) {
            Some(membership) => membership,
            None => std::sync::Arc::new(crate::data_interface::mdb_membership::resolve(
                &option,
                &option.project_name,
                &option.mdb_name,
            )?),
        };
        Ok::<_, anyhow::Error>(
            membership
                .of_type(crate::data_interface::mdb_membership::CATA_STYP)
                .map(|database| database.dbnum)
                .collect::<Vec<_>>(),
        )
    })
    .await
    .map_err(|error| anyhow::anyhow!("读取 MDB 目录库的阻塞任务异常: {error}"))?
}

async fn assert_parse_face_gone(
    db: &Surreal<Any>,
    dbnum: u32,
    ref0s: &[String],
) -> anyhow::Result<()> {
    let mut verify = db
        .query(render_verify_query(dbnum, ref0s))
        .await
        .context("核对目录库清库")?
        .check()
        .context("核对目录库清库失败")?;
    let remaining = verify
        .take::<Vec<CountRow>>(0)
        .context("解码目录库 PE 残留")?
        .first()
        .map(|row| row.count)
        .unwrap_or_default();
    if remaining != 0 {
        bail!("目录库 {dbnum} 清库未完成：还剩 {remaining} 行 PE");
    }
    let mut edges = 0usize;
    for (offset, ref0) in ref0s.iter().enumerate() {
        edges += verify
            .take::<Vec<CountRow>>(offset + 1)
            .with_context(|| format!("解码目录库 {dbnum} 的 pe_owner 残留 {ref0}"))?
            .first()
            .map(|row| row.count)
            .unwrap_or_default();
    }
    if edges != 0 {
        bail!("目录库 {dbnum} 清库未完成：Ref0 区间里还剩 {edges} 条 pe_owner");
    }
    Ok(())
}

const MESH_KEY_DELETE_BATCH: usize = 500;

fn render_aabb_mesh_delete(keys: &[String]) -> String {
    keys.iter()
        .filter(|key| crate::fast_model::e3d_mesh_store::is_valid_mesh_key(key))
        .filter(|key| !mesh_purge::is_shared_unit_key(key))
        .map(|key| format!("DELETE aabb:⟨{key}⟩;"))
        .collect::<Vec<_>>()
        .join("\n")
}

async fn delete_aabb_mesh_rows(
    db: &Surreal<Any>,
    ids: &std::collections::BTreeSet<String>,
) -> anyhow::Result<()> {
    let keys = ids
        .iter()
        .filter(|key| crate::fast_model::e3d_mesh_store::is_valid_mesh_key(key))
        .filter(|key| !mesh_purge::is_shared_unit_key(key))
        .cloned()
        .collect::<Vec<_>>();
    for chunk in keys.chunks(MESH_KEY_DELETE_BATCH) {
        let sql = render_aabb_mesh_delete(chunk);
        if sql.is_empty() {
            continue;
        }
        db.query(sql)
            .await
            .context("delete hashed aabb rows")?
            .check()
            .context("delete hashed aabb rows")?;
    }
    Ok(())
}

/// 整库模型清理拿不到这个库：有按需 / 整库生成在飞（生成锁）、有任务在飞（写入标记到收尾之间），
/// 或写后台正在写这个库的一批根。一行都不删。
#[derive(Debug)]
pub struct ModelFaceGenerationBusy {
    pub dbnum: u32,
    /// 占着这个库的是谁：「生成」「任务」「写后台批次」。
    pub holder: &'static str,
}

impl std::fmt::Display for ModelFaceGenerationBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "dbnum {} 有{}在飞，整库模型清理拒绝、一行不删",
            self.dbnum, self.holder
        )
    }
}

impl std::error::Error for ModelFaceGenerationBusy {}

/// `DELETE /api/v1/dbnums/{dbnum}/model` 的回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ModelFaceWipeResult {
    pub dbnum: u32,
    pub ref0s: Vec<String>,
    pub range_statements: usize,
    pub elapsed_ms: u64,
    /// 库上那一侧做了什么。`untouched` 时 `ref0s` 为空、`range_statements` 为 0——那不是「清了、没东西」，
    /// 是这一档根本不动库。
    pub database: ModelFaceDatabase,
    /// `purge_meshes=true` 那一格的账（`inst_geo` 行 + `.mesh`）；不勾时 `None`。回执里由 handler
    /// 逐格展开，不整件序列化。
    #[serde(skip)]
    pub geometry: Option<MeshPurgeReport>,
}

/// 整库模型清理在库上那一侧做了什么（回执的 `database` 一格）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelFaceDatabase {
    /// `Database` 路由：库是权威面，按本库 `pe` 圈到的 Ref0 清模型面。
    ModelFace,
    /// 基线还没落的库（读路由是内存）：库里的模型行是残留——按需生成经写后台落的、初始化中途留下的——
    /// 连 `pe` 圈不到的一并清（[`wipe_unbaselined_model_face_on`]）。
    Residue,
    /// 库上一行没动：读透，或者内存路由的其余几档（任务在飞 / 模型落后 / 水位缺席或倒挂——库里那份是已收尾任务
    /// 落过的旧快照，不归这条清理管）。只作废了进程内投影。
    Untouched,
}

impl ModelFaceDatabase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ModelFace => "model_face",
            Self::Residue => "residue",
            Self::Untouched => "untouched",
        }
    }
}

/// 读路由是内存、库上却有这个库的模型行要清的那一档：摄入形态、基线还没落（`applied_sesno <= 0`），而且持久层是
/// 外部那台库。这种库没有已收尾的快照——库里的模型行只可能是残留（[`model_face_scope_on`]）。内嵌 kv-mem 下
/// 按需生成不经写后台、不落这些行，不算。
fn holds_unbaselined_model_rows(
    route: &crate::data_interface::model_read_route::ModelReadRoute,
    store_is_durable: bool,
) -> bool {
    store_is_durable
        && route.reason
            == Some(
                crate::data_interface::model_read_route::MemoryReason::DataWatermarkUnestablished,
            )
}

/// 只清一个库的模型面：模型表区间、房间两边（本库构件的房间归属、本库的房间 → 面板；别的库的构件算在本库面板
/// 名下的归属不动，[`room_member_scope_of`]）、模型水位归零。不碰 `pe` / noun / 数据水位 /
/// 目录 memo。库上动不动看路由（[`ModelFaceDatabase`]）：`Database` 路由清库上的模型面；基线还没落的库
/// 读路由是内存，但库里可能有按需生成落下的行，连 `pe` 圈不到的一并清（2026-11-11，GitHub #146；此前这一档
/// 回成功、库上一行没删）；其余只作废进程内投影，读透另把每个根渲成 spool 墓碑。
///
/// `geometry = Purge`（库行「清理模型（整库）」的 `purge_meshes=true`）时连这个库引用过的几何一起清：
/// 键在生成锁之内、删行之前收（`inst_geo` 不按 Ref0 寻址，行一删就再也收不出来；收不动整趟中止、
/// 一行不删），`inst_geo` 行与 `.mesh` 在删行之后清。库上有行要清的两档（上面前两种）才收、删库上那一份；
/// 其余路由只删投影指向的文件。口径与单位几何的例外见 [`mesh_purge`] 模块文档。
pub async fn wipe_dbnum_model_face(
    dbnum: u32,
    geometry: ClearGeometry,
) -> anyhow::Result<ModelFaceWipeResult> {
    if dbnum == 0 {
        bail!("dbnum must be greater than zero");
    }
    let busy = |holder| ModelFaceGenerationBusy { dbnum, holder };
    let _generation = crate::fast_model::e3d_model_service::try_lock_db_generation(dbnum)
        .map_err(|_| busy("生成"))?;
    let _task = crate::data_interface::batch_worker::try_lock_dbnum_task(dbnum)
        .map_err(|_| busy("任务"))?;
    let queued = crate::fast_model::model_write_behind::quiesce_dbnum_for_wipe(dbnum)
        .map_err(|_| busy("写后台批次"))?;
    if queued.purged + queued.stale > 0 {
        println!(
            "[model-face-wipe] dbnum={dbnum} 摘掉写后台排队 {} 根（顺带摘掉过期条目 {} 根）",
            queued.purged, queued.stale
        );
    }
    let _commit_guard = crate::data_interface::batch_worker::DATA_COMMIT_SERIAL
        .lock()
        .await;
    let _state_guard = crate::data_interface::dbnum_state::DBNUM_STATE_WRITE_GATE
        .write()
        .await;
    let started = Instant::now();
    let route = crate::data_interface::model_read_route::route_for(dbnum).await?;
    let database = if route.is_database() {
        ModelFaceDatabase::ModelFace
    } else if holds_unbaselined_model_rows(&route, crate::options::store_mode().is_durable()) {
        ModelFaceDatabase::Residue
    } else {
        ModelFaceDatabase::Untouched
    };
    // 库上有这个库的模型行要清——权威面，或基线没落的库里的残留——才收、删库上那一份。
    let on_database = database != ModelFaceDatabase::Untouched;
    // 几何键在删行之前收（已在生成锁之内，没有生成收尾能插进来换路由）：行一删掉，库与投影
    // 都再也说不出这个库引用过哪些网格。收不动就整趟中止（一行不删）。
    let keys = if geometry.purges() {
        Some(mesh_purge::dbnum_mesh_ids(dbnum, on_database).await?)
    } else {
        None
    };
    let line_keys = if geometry.purges() {
        Some(mesh_purge::dbnum_line_ids(dbnum, on_database).await?)
    } else {
        None
    };
    let mut result = match database {
        ModelFaceDatabase::ModelFace => {
            let result = wipe_dbnum_model_face_on(&SUL_DB, dbnum).await?;
            forget_dbnum_model_in_process(dbnum, false)?;
            result
        }
        ModelFaceDatabase::Residue => {
            let result = wipe_unbaselined_model_face_on(&SUL_DB, dbnum).await?;
            forget_dbnum_model_in_process(dbnum, false)?;
            result
        }
        ModelFaceDatabase::Untouched => {
            forget_dbnum_model_in_process(dbnum, crate::options::data_face().is_read_through())?;
            ModelFaceWipeResult {
                dbnum,
                ref0s: Vec::new(),
                range_statements: 0,
                elapsed_ms: 0,
                database,
                geometry: None,
            }
        }
    };
    result.database = database;
    // 几何排在库行之后：反过来会先把模型还要用的几何删掉、而产物还在。整库的文件可能几万个，
    // 写库串行闸与水位写门到这里已经没有用，先放掉，别让数据任务等一轮删盘；生成锁照持，删文件期间
    // 不许有生成往这个库写新键。
    drop(_state_guard);
    drop(_commit_guard);
    if let Some(keys) = keys {
        let mut report = mesh_purge::purge_geometry(&SUL_DB, keys, on_database).await?;
        if let Some(line_keys) = line_keys {
            let (removed, kept) =
                mesh_purge::purge_line_files(&SUL_DB, line_keys, on_database).await?;
            report.lines_removed = removed;
            report.lines_in_use_kept = kept;
        }
        result.geometry = Some(report);
    }
    result.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(result)
}

/// [`wipe_dbnum_model_face`] 的库那一半，给 `mem://` 行为用例在自己的实例上跑同一份渲染。
pub(crate) async fn wipe_dbnum_model_face_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<ModelFaceWipeResult> {
    if dbnum == 0 {
        bail!("dbnum must be greater than zero");
    }
    let (_pe_rows, ref0s, _noun_tables) = collect_dbnum_ref0s_on(db, dbnum).await?;
    wipe_model_face_ranges_on(db, dbnum, ref0s).await
}

/// 初始化入口清模型面残留用（`dbnum_initialize::clear_model_face_before_initial_on`）：Ref0 由调用方给。
///
/// [`wipe_dbnum_model_face_on`] 的 Ref0 取自本库 `pe` 行的 id 前缀；本库 `pe` 一行都没有、模型面却有行时
/// （按需生成对还没初始化的库照样落库；初始化中途库进程死掉也会留下）它圈不到任何区间。这里换成调用方
/// 从残留行自己的 id 圈出来、并逐个核对过归属的 Ref0，渲染仍是同一份。
///
/// 管身边（`tubi_relate` 的 id 是复合键 `[pe:⟨分支⟩, 槽位]`，落不进 `RANGE_TABLES` 那条字符串区间）在两个入口
/// 共用的那一半里删（[`ModelFaceRender::composite_deletes`]）：#146 给这一档单加的那句按 `dbnum` 列删，
/// #147 之后已初始化的那一档也要，就挪了过去，并补上顺着指针删盒与变换。
pub(crate) async fn wipe_model_face_residue_on(
    db: &Surreal<Any>,
    dbnum: u32,
    ref0s: Vec<String>,
) -> anyhow::Result<ModelFaceWipeResult> {
    if dbnum == 0 {
        bail!("dbnum must be greater than zero");
    }
    if let Some(invalid) = ref0s
        .iter()
        .find(|ref0| ref0.is_empty() || !ref0.bytes().all(|byte| byte.is_ascii_digit()))
    {
        bail!("invalid Ref0 for dbnum {dbnum} model face wipe: {invalid}");
    }
    wipe_model_face_ranges_on(db, dbnum, ref0s).await
}

/// 两个入口共用的那一半：按给定 Ref0 渲染、删、复位模型水位、核对。
///
/// 删的先后：复合键的两张边表在前（管身的盒与变换要顺着还在的管身行找），字符串区间与房间那几句在后。
async fn wipe_model_face_ranges_on(
    db: &Surreal<Any>,
    dbnum: u32,
    ref0s: Vec<String>,
) -> anyhow::Result<ModelFaceWipeResult> {
    let started = Instant::now();
    let rendered = render_model_face_wipe(dbnum, &ref0s);
    let mut statements = rendered.composite_deletes;
    statements.extend(rendered.range_deletes);
    statements.extend(rendered.room_predicates);
    execute_phase(db, "delete model face", &statements).await?;
    db.query(crate::fast_model::line_rows::render_dbnum_clear(dbnum))
        .await?
        .check()?;
    execute_transactional_phase(db, "reset model watermark", &rendered.metadata).await?;

    verify_model_face_gone_on(db, dbnum, &ref0s).await?;
    crate::data_interface::dbnum_state::DbnumState::invalidate_mirrored_on(db, dbnum);
    if std::ptr::eq(db, &*aios_core::SUL_DB) {
        crate::fast_model::room_anchor_sync::invalidate_synced_generation();
    }
    Ok(ModelFaceWipeResult {
        dbnum,
        ref0s,
        range_statements: statements.len(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        // 这一半只管删；是哪一档由公开入口（`wipe_dbnum_model_face`）按路由填。
        database: ModelFaceDatabase::ModelFace,
        geometry: None,
    })
}

/// 清完的核对那一步：模型面逐处数一遍，哪一处不为零就报错、点名是哪张表的哪一段。
///
/// 单拎出来是为了能对着一个故意留了行的库直接问它——「清理说干净了」要靠这一步兜底，它自己数不到的地方
/// 就是 #147 那样「回成功、一行没少」的地方。
pub(crate) async fn verify_model_face_gone_on(
    db: &Surreal<Any>,
    dbnum: u32,
    ref0s: &[String],
) -> anyhow::Result<()> {
    let checks = render_model_face_verify(dbnum, ref0s);
    let sql = checks
        .iter()
        .map(|scope| format!("SELECT count() AS count FROM {scope} GROUP ALL;"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut verify = db
        .query(sql)
        .await
        .context("verify model face wipe")?
        .check()
        .context("verify model face wipe statement")?;
    for (index, scope) in checks.iter().enumerate() {
        let remaining = verify
            .take::<Vec<CountRow>>(index)
            .with_context(|| format!("decode model face residue of {scope}"))?
            .first()
            .map(|row| row.count)
            .unwrap_or_default();
        if remaining != 0 {
            bail!("dbnum {dbnum} model face wipe incomplete: `{scope}` still has {remaining} rows");
        }
    }
    Ok(())
}

/// 核对要数的地方，每一项是一句 `SELECT count() … FROM <这一项>` 的 `FROM` 后半句（也是报错时点的名）：
/// 每张模型面表在每个 Ref0 上的字符串区间——`room_relate` 例外，与删的那一句同一把尺子、按构件端数
/// （[`room_member_scope_of`]：别的库的构件算在本库面板名下的边不是本库的残留）；复合键的两张边表在每个 Ref0 上的
/// 区间；管身行按 `dbnum` 列；`room_panel_relate` 按 `in.dbnum`。
///
/// 管身的盒与变换数不了：它们按身份哈希做键，行一删就没有东西指得到它们——删的那一步顺着指针删，这里不重复。
fn render_model_face_verify(dbnum: u32, ref0s: &[String]) -> Vec<String> {
    let mut checks = Vec::new();
    for table in RANGE_TABLES
        .iter()
        .copied()
        .filter(|table| is_model_face_range_table(table))
    {
        for ref0 in ref0s {
            checks.push(if is_ranged_model_face_table(table) {
                range_of(table, ref0)
            } else {
                room_member_scope_of(ref0)
            });
        }
    }
    for ref0 in ref0s {
        checks.push(tube_range_of(ref0));
        checks.push(geo_edge_range_of(ref0));
    }
    checks.push(format!("tubi_relate WHERE dbnum = {dbnum}"));
    // `room_relate` 已在上面按构件端 Ref0 区间（`room_member_scope_of`）计入：只清本库构件的边，
    // 不清别库构件算在本库面板名下的边（2026-11-22）。`room_panel_relate` 两端各数一遍，防跨库面板残留。
    checks.push(format!("room_panel_relate WHERE in.dbnum = {dbnum}"));
    checks.push(format!("room_panel_relate WHERE out.dbnum = {dbnum}"));
    checks.push(room_panel_anchor_scope_of(dbnum));
    checks
}

async fn wipe_dbnum_rows(
    dbnum: u32,
    watermark: WatermarkDisposal,
) -> anyhow::Result<FastDeleteDbnumResult> {
    wipe_dbnum_rows_guarded_on(&SUL_DB, dbnum, watermark).await
}

/// [`wipe_dbnum_rows`] 删 `db` 那个库：`pe` 事件核对查的是 `db`，两把写库锁照拿。
async fn wipe_dbnum_rows_guarded_on(
    db: &Surreal<Any>,
    dbnum: u32,
    watermark: WatermarkDisposal,
) -> anyhow::Result<FastDeleteDbnumResult> {
    if dbnum == 0 {
        bail!("dbnum must be greater than zero");
    }
    super::pe_batch::require_no_event_on(db).await?;
    let started = Instant::now();
    let _commit_guard = crate::data_interface::batch_worker::DATA_COMMIT_SERIAL
        .lock()
        .await;
    let _state_guard = crate::data_interface::dbnum_state::DBNUM_STATE_WRITE_GATE
        .write()
        .await;

    let result = wipe_dbnum_rows_on(db, dbnum, watermark).await?;
    Ok(FastDeleteDbnumResult {
        elapsed_ms: started.elapsed().as_millis() as u64,
        ..result
    })
}

/// `wipe_dbnum_rows_on` 开头那两句：PE 前缀与 noun。
/// 整库快删与整库模型清理共用，避免两份圈定。
pub(crate) async fn collect_dbnum_ref0s_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<(usize, Vec<String>, Vec<String>)> {
    let mut response = db
        .query(format!(
            "SELECT string::split(<string>id, '_')[0] AS prefix, count() AS count \
             FROM pe WHERE dbnum = {dbnum} GROUP BY prefix;\n\
             SELECT noun FROM pe WHERE dbnum = {dbnum} GROUP BY noun;"
        ))
        .await
        .context("inspect dbnum rows for fast delete")?
        .check()
        .context("inspect dbnum rows for fast delete statement")?;
    let prefix_rows = response
        .take::<Vec<Ref0Row>>(0)
        .context("decode Ref0 groups")?;
    let noun_rows = response
        .take::<Vec<NounRow>>(1)
        .context("decode noun groups")?;
    // Ref0 取自本库 PE 行的 id 前缀。不能把 dbnum 数值直接拼进 record range：一个库每个
    // extent 一个 `word0`，例如 dbnum=7333 的 Ref0 是 23717/31909（「RefNo 库归属」）。
    let (pe_rows, ref0s) = collect_ref0s(prefix_rows)
        .with_context(|| format!("resolve Ref0 ranges for dbnum {dbnum}"))?;
    let mut noun_tables = noun_rows
        .into_iter()
        .map(|row| row.noun)
        .collect::<Vec<_>>();
    noun_tables.sort_unstable();
    noun_tables.dedup();
    if let Some(invalid) = noun_tables.iter().find(|name| !valid_table_name(name)) {
        bail!("invalid noun table name for dbnum {dbnum}: {invalid}");
    }
    Ok((pe_rows, ref0s, noun_tables))
}

/// 本库模型面残留行（`dbnum` 列点得到的 `inst_relate` / `tubi_relate`）各自落在哪个 Ref0 上，连同行数。
///
/// 给「`pe` 圈不到」的时候用（[`collect_dbnum_ref0s_on`] 取的是 `pe` 的 id 前缀）：`inst_relate` 的 id 与
/// `pe` 同键 `<ref0>_<ref1>`；`tubi_relate` 的 id 是复合键 `[pe:⟨分支⟩, 槽位]`，取 `in`（分支）。
/// 认不出 Ref0 的行报错——调用方据此拒绝开工，而不是把它跳过去。归属（这个 Ref0 是不是本库的）
/// 不在这里判，由调用方按位解码核对。
pub(crate) async fn model_face_residue_ref0s_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<Vec<(String, usize)>> {
    const TABLES: [&str; 2] = ["inst_relate", "tubi_relate"];
    // 取 `record::id(..)` 再切：`inst_relate` 这个表名自己就带下划线，像 `pe` 那样直接切 `<string>id`
    // 切出来的第一段是 `inst`。
    let mut response = db
        .query(format!(
            "SELECT string::split(<string>record::id(id), '_')[0] AS prefix, count() AS count \
             FROM inst_relate WHERE dbnum = {dbnum} GROUP BY prefix;\n\
             SELECT string::split(<string>record::id(in), '_')[0] AS prefix, count() AS count \
             FROM tubi_relate WHERE dbnum = {dbnum} GROUP BY prefix;"
        ))
        .await
        .context("inspect model face residue")?
        .check()
        .context("inspect model face residue statement")?;
    let mut by_ref0 = std::collections::BTreeMap::<String, usize>::new();
    for (index, table) in TABLES.into_iter().enumerate() {
        let rows = response
            .take::<Vec<Ref0Row>>(index)
            .with_context(|| format!("decode {table} residue Ref0 groups"))?;
        for row in rows {
            let ref0 = residue_ref0(&row.prefix).with_context(|| {
                format!(
                    "unexpected {table} id prefix for dbnum {dbnum}: {}",
                    row.prefix
                )
            })?;
            *by_ref0.entry(ref0).or_default() += row.count;
        }
    }
    Ok(by_ref0.into_iter().collect())
}

/// `24381`（`record::id(..)` 切出来的第一段）→ `24381`；带着表名、带着 `⟨` 的写法（`pe:⟨24381`）也认；
/// 不是纯数字的给 `None`。
fn residue_ref0(prefix: &str) -> Option<String> {
    let key = prefix
        .rsplit_once(':')
        .map_or(prefix, |(_, key)| key)
        .trim_start_matches('⟨');
    (!key.is_empty() && key.bytes().all(|byte| byte.is_ascii_digit())).then(|| key.to_owned())
}

/// 本库按 `dbnum` 列点得到的模型面行数（`inst_relate` + `tubi_relate`）。
pub(crate) async fn model_face_residue_rows_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<usize> {
    let mut total = 0usize;
    for table in ["inst_relate", "tubi_relate"] {
        let mut response = db
            .query(format!(
                "SELECT count() AS count FROM {table} WHERE dbnum = {dbnum} GROUP ALL"
            ))
            .await
            .with_context(|| format!("count {table} rows for dbnum {dbnum}"))?
            .check()
            .with_context(|| format!("count {table} statement for dbnum {dbnum}"))?;
        total += response
            .take::<Vec<CountRow>>(0)
            .context("decode model-face row count")?
            .first()
            .map(|row| row.count)
            .unwrap_or_default();
    }
    Ok(total)
}

/// 一个库的模型面该按哪些 Ref0 清（[`model_face_scope_on`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModelFaceScope {
    /// 要清的 Ref0：本库 `pe` 行圈到的，加上残留行自己的 id 圈出来、按位解码确认属于本库的。升序。
    pub ref0s: Vec<String>,
    /// 按 `dbnum` 列看见的模型面行数（`inst_relate` + `tubi_relate`）。
    pub residue_rows: usize,
    /// `ref0s` 里 `pe` 没圈到、靠按位解码认下来的那几个。
    pub vouched_by_decoding: Vec<String>,
}

impl ModelFaceScope {
    /// `pe` 没圈到任何 Ref0、模型面也没有行：没有东西可清。
    pub(crate) fn is_empty(&self) -> bool {
        self.ref0s.is_empty() && self.residue_rows == 0
    }
}

/// 圈出一个库的模型面清理范围，**连 `pe` 圈不到的行也算上**。
///
/// [`collect_dbnum_ref0s_on`] 的 Ref0 取自本库 `pe` 行的 id 前缀。「`pe` 没有行、模型面有行」这个状态系统自己
/// 就造得出来：按需生成对基线还没落的库照样经写后台落库（2026-11-11 用户定：允许），初始化中途库进程死掉也会
/// 留下。只认 `pe` 的话这些行谁也清不掉——初始化入口拒绝开工（2026-11-10 / 11 的 7997），两个清理接口回成功、
/// 实际一行没删（GitHub #146）。所以另从残留行自己的 id 取 Ref0（[`model_face_residue_ref0s_on`]），逐个按位
/// 解码核对归属（`refno_route`：RefNo → dbnum 唯一的解法）：解出来是本库才进范围；解到别的库说明这些行的
/// `dbnum` 列与 id 对不上，按区间删会删到别人的行——报错、点名，调用方据此一行不删。
///
/// 三个调用方共用这一份：初始化入口（`dbnum_initialize::clear_model_face_before_initial_on`）、基线没落的库上的
/// 整库模型清理（[`wipe_unbaselined_model_face_on`]）、整库删除（[`wipe_model_residue_after_delete_on`]）。
pub(crate) async fn model_face_scope_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<ModelFaceScope> {
    if dbnum == 0 {
        bail!("dbnum must be greater than zero");
    }
    let (_pe_rows, pe_ref0s, _noun_tables) = collect_dbnum_ref0s_on(db, dbnum).await?;
    let residue_rows = model_face_residue_rows_on(db, dbnum).await?;
    let mut scope: std::collections::BTreeSet<String> = pe_ref0s.into_iter().collect();
    let mut vouched_by_decoding = Vec::new();
    if residue_rows > 0 {
        for (ref0, rows) in model_face_residue_ref0s_on(db, dbnum).await? {
            if scope.contains(&ref0) {
                continue;
            }
            let owner = ref0.parse::<u32>().ok().and_then(|word0| {
                crate::data_interface::refno_route::refno_dbnum(aios_core::RefU64::from_two_nums(
                    word0, 0,
                ))
            });
            if owner != Some(dbnum) {
                bail!(
                    "dbnum={dbnum} 仍有 {residue_rows} 行模型面残留，其中 {rows} 行落在 Ref0 {ref0} 上，\
                     按位解码{}，不是本库的 Ref0；按区间清会删到别的库",
                    owner.map_or_else(
                        || "不属于任何库".to_owned(),
                        |owner| format!("属于 dbnum {owner}")
                    )
                );
            }
            vouched_by_decoding.push(ref0.clone());
            scope.insert(ref0);
        }
    }
    Ok(ModelFaceScope {
        ref0s: scope.into_iter().collect(),
        residue_rows,
        vouched_by_decoding,
    })
}

/// [`wipe_dbnum_model_face`] 在**基线还没落**的库上的库那一半：读路由是内存，库里却可能有这个库的模型行
/// （[`model_face_scope_on`] 说的那两种来历）。范围按那一份圈，删法与初始化入口同一条
/// （[`wipe_model_face_residue_on`]：Ref0 区间 + 房间两边 + 管身边按 `dbnum` 列 + 模型水位复位 + 核对）。
/// 圈到别的库的 Ref0 上就拒绝，一行不删。
pub(crate) async fn wipe_unbaselined_model_face_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<ModelFaceWipeResult> {
    let scope = model_face_scope_on(db, dbnum)
        .await
        .context("整库模型清理拒绝、一行不删（先人工核对这些行）")?;
    if !scope.vouched_by_decoding.is_empty() {
        println!(
            "[model-face-wipe] dbnum={dbnum} 模型面有 {} 行落在 pe 圈不到的 Ref0 {:?} 上（按位解码确认属于本库），一并清",
            scope.residue_rows, scope.vouched_by_decoding
        );
    }
    wipe_model_face_residue_on(db, dbnum, scope.ref0s).await
}

/// 整库删除（[`delete_dbnum_fast`]）之后补的一刀：`pe` 已经删光，模型面要是还有这个库的行（`pe` 从来没圈到过
/// 的那些，见 [`model_face_scope_on`]），照同一份范围清掉。返回清之前按 `dbnum` 列看见的行数；没有就不动库。
///
/// 模型水位那半句照常发出去：水位行这时已经删了，`UPDATE` 一条不存在的记录不建行（SurrealDB 2.x）。
pub(crate) async fn wipe_model_residue_after_delete_on(
    db: &Surreal<Any>,
    dbnum: u32,
) -> anyhow::Result<usize> {
    let scope = model_face_scope_on(db, dbnum)
        .await
        .context("整库删除之后模型面还有残留，但清不得（先人工核对这些行）")?;
    if scope.is_empty() {
        return Ok(0);
    }
    println!(
        "[fast-delete] dbnum={dbnum} 的 pe 已删光，模型面还有 {} 行（Ref0 {:?}，pe 从没圈到过；按位解码确认属于本库），一并清",
        scope.residue_rows, scope.ref0s
    );
    let residue_rows = scope.residue_rows;
    wipe_model_face_residue_on(db, dbnum, scope.ref0s).await?;
    Ok(residue_rows)
}

/// [`wipe_dbnum_rows`] 的持久层那一半：Ref0 区间圈定 → 三个删除阶段 → 核对，在给定实例上跑。
///
/// 单拎出来是为了让 `mem://` 崩溃点重放对拍能在自己的实例上跑同一份渲染——初始化在第 k 块
/// kill → 回退 = 整库 wipe → 重排（计划 §4.3-1），对拍的是生产写法，不是测试自己拼的 SQL。
/// 锁、`pe` 事件核对与按需读路翻面都在公开入口那边；镜像作废按实例判（`_on` 纪律）。
pub(crate) async fn wipe_dbnum_rows_on(
    db: &Surreal<Any>,
    dbnum: u32,
    watermark: WatermarkDisposal,
) -> anyhow::Result<FastDeleteDbnumResult> {
    if dbnum == 0 {
        bail!("dbnum must be greater than zero");
    }
    let started = Instant::now();
    let (pe_rows, ref0s, noun_tables) = collect_dbnum_ref0s_on(db, dbnum).await?;

    let (relations, ranges, metadata) =
        render_delete_phases(dbnum, &ref0s, &noun_tables, watermark);
    // 复合键的两张边表先清——管身边连同它指着的盒与变换、几何边，整库模型清理的同一栏
    // （[`ModelFaceRender::composite_deletes`]）。**必须赶在 `pe` 顶点被删之前**：登记成图边的管身行会跟着顶点
    // 一起没了，而管身的盒与变换按身份哈希做键、不在任何 Ref0 区间里，只有顺着还在的管身行才找得到。把它们留在
    // 库里，随后的初始化（`INSERT IGNORE`）写不进新盒、新变换：回退重建之后，身份没变、几何变了的管身停在回退
    // 之前的位置，直到那根分支下一次被重算（修 GitHub #147 时查出，钉在
    // `a_tube_republished_after_a_whole_library_wipe_gets_its_new_box`）。
    // `RestartInitializationData` 不清模型面（几何行归还活着的初始化管），这一段也不发。
    let composite = if watermark == WatermarkDisposal::RestartInitializationData {
        Vec::new()
    } else {
        render_model_face_wipe(dbnum, &ref0s).composite_deletes
    };
    // 层级索引先退（`tree_idx` 模块文档）：状态行在任何一行 `pe` 被删之前作废，读的人从这一刻起不再用这个库的索引；
    // 索引行随后整段删掉，重新初始化之后由对账按新的 `pe` 行重建。三种水位处置都删 `pe`，所以都发。
    execute_phase(
        db,
        "retire tree index",
        &crate::data_interface::tree_idx::render_wipe(dbnum),
    )
    .await?;
    // 本库 `room_panel_anchor` 在删 `pe` 之前先按 `dbnum` / `pe.dbnum` 谓词兜底清一次：
    // 即使库尚无 `pe` 行（未建基线的房间库 / 重试中途）或历史锚点行未落 `dbnum` 列，也能精准清干净而不碰它库；
    // `RestartInitializationData` 不动模型面，跳过。
    let anchor_deletes = if watermark == WatermarkDisposal::RestartInitializationData {
        Vec::new()
    } else {
        vec![format!("DELETE {};", room_panel_anchor_scope_of(dbnum))]
    };
    execute_phase(db, "delete composite-keyed model edges", &composite).await?;
    execute_phase(db, "delete room panel anchors", &anchor_deletes).await?;
    execute_phase(db, "delete owner relations", &relations).await?;
    execute_phase(db, "delete Ref0 ranges", &ranges).await?;
    execute_transactional_phase(db, "delete dbnum metadata", &metadata).await?;
    if std::ptr::eq(db, &*aios_core::SUL_DB) {
        crate::fast_model::room_anchor_sync::invalidate_synced_generation();
    }

    let mut verify = db
        .query(render_verify_query(dbnum, &ref0s))
        .await
        .context("verify fast delete")?
        .check()
        .context("verify fast delete statement")?;
    let remaining = verify
        .take::<Vec<CountRow>>(0)
        .context("decode fast delete verification")?
        .first()
        .map(|row| row.count)
        .unwrap_or_default();
    if remaining != 0 {
        bail!("dbnum {dbnum} fast delete incomplete: {remaining} PE rows remain");
    }
    let mut remaining_owner_edges = 0usize;
    for (offset, ref0) in ref0s.iter().enumerate() {
        remaining_owner_edges += verify
            .take::<Vec<CountRow>>(offset + 1)
            .with_context(|| format!("decode pe_owner residue for Ref0 {ref0}"))?
            .first()
            .map(|row| row.count)
            .unwrap_or_default();
    }
    if remaining_owner_edges != 0 {
        bail!(
            "dbnum {dbnum} fast delete incomplete: {remaining_owner_edges} pe_owner edges remain in the Ref0 id ranges"
        );
    }

    crate::data_interface::dbnum_state::DbnumState::invalidate_mirrored_on(db, dbnum);

    Ok(FastDeleteDbnumResult {
        dbnum,
        ref0s,
        pe_rows,
        noun_tables: noun_tables.len(),
        range_statements: ranges.len(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        model_residue_rows: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_interface::write_state::WriteIntent;

    #[test]
    fn renders_ref0_ranges_and_keeps_metadata_last() {
        let (relations, ranges, metadata) = render_delete_phases(
            7997,
            &["24381".into()],
            &["EQUI".into(), "PANE".into()],
            WatermarkDisposal::DropRow,
        );
        assert_eq!(
            relations,
            vec!["DELETE pe_owner:[pe:24381_0, NONE]..=[pe:24381_9999999999, ..];".to_string()]
        );
        assert!(ranges.contains(&"DELETE EQUI:24381_0..24381_9999999999;".into()));
        assert!(ranges.contains(&"DELETE inst_relate:24381_0..24381_9999999999;".into()));
        // 几何行的三张伴生表同样按 Ref0 区间清（空库初始化 `Initial` 只插不删的前提）。
        for table in ["inst_info", "aabb", "trans"] {
            assert!(
                ranges.contains(&format!("DELETE {table}:24381_0..24381_9999999999;")),
                "{table} 必须随清库一起走: {ranges:?}"
            );
        }
        assert_eq!(
            ranges.last().unwrap(),
            "DELETE pe:24381_0..24381_9999999999;"
        );
        assert_eq!(metadata.last().unwrap(), "DELETE dbnum_watermark:7997;");
    }

    /// 重启初始化数据（`RestartInitializationData`）只清数据面与 `ref_rev`，模型面的六张表
    /// （含新加的 aabb / trans / inst_info）一张都不碰——那一档下初始化发布 run 还活着、几何行归它管。
    #[test]
    fn restarting_initialization_data_leaves_every_model_table_alone() {
        let (_, ranges, _) = render_delete_phases(
            7997,
            &["24381".into()],
            &["EQUI".into()],
            WatermarkDisposal::RestartInitializationData,
        );
        for table in [
            "inst_relate",
            "tubi_relate",
            "geo_relate",
            "inst_info",
            "aabb",
            "trans",
            "pe_ptset",
        ] {
            assert!(
                !ranges
                    .iter()
                    .any(|sql| sql.starts_with(&format!("DELETE {table}:"))),
                "{table} 不该在 RestartInitializationData 里被清: {ranges:?}"
            );
        }
        assert!(ranges.contains(&"DELETE ref_rev:24381_0..24381_9999999999;".into()));
        assert!(ranges.contains(&"DELETE EQUI:24381_0..24381_9999999999;".into()));
        assert!(ranges.contains(&"DELETE ATT_UDA:24381_0..24381_9999999999;".into()));
    }

    /// 升级之后按首次导入重写，写法是 `INSERT IGNORE`。`ATT_UDA` 不在 `pe.noun` 里，
    /// 也不在 `RANGE_TABLES` 里；三种水位处置都要按 Ref0 区间删掉它，并且排在 `pe` 之前。
    #[test]
    fn every_disposal_deletes_att_uda_before_pe() {
        for disposal in [
            WatermarkDisposal::DropRow,
            WatermarkDisposal::ResetForReinit,
            WatermarkDisposal::RestartInitializationData,
        ] {
            let (_, ranges, _) = render_delete_phases(
                7997,
                &["24381".into(), "31909".into()],
                &["EQUI".into()],
                disposal,
            );
            for ref0 in ["24381", "31909"] {
                let uda = format!("DELETE ATT_UDA:{ref0}_0..{ref0}_{RANGE_END};");
                let pe = format!("DELETE pe:{ref0}_0..{ref0}_{RANGE_END};");
                let uda_at = ranges
                    .iter()
                    .position(|sql| sql == &uda)
                    .unwrap_or_else(|| panic!("{disposal:?} 缺少 {uda}: {ranges:?}"));
                let pe_at = ranges
                    .iter()
                    .position(|sql| sql == &pe)
                    .unwrap_or_else(|| panic!("{disposal:?} 缺少 {pe}: {ranges:?}"));
                assert!(
                    uda_at < pe_at,
                    "{disposal:?} 的 ATT_UDA 必须排在 pe 之前: {ranges:?}"
                );
            }
        }
        assert!(
            !RANGE_TABLES.contains(&"ATT_UDA"),
            "ATT_UDA 是数据面，不能进模型面那份清单"
        );
    }

    /// owner 边走复合 id 区间，整库清理的 SQL 里不该再剩任何图遍历。
    ///
    /// 遍历要先把边 id 全捞进内存（百万级 PE 的库上就是清库耗时的大头），而且它读
    /// `pe`：上一次清库半途失败、`pe` 行已没而边还在时，从空区间出发的遍历再也够
    /// 不着那些边。
    #[test]
    fn the_owner_edges_go_by_id_range_not_by_graph_traversal() {
        let ref0s = ["23717".to_string(), "31909".to_string()];
        let (relations, ranges, metadata) = render_delete_phases(
            7333,
            &ref0s,
            &["EQUI".into()],
            WatermarkDisposal::ResetForReinit,
        );
        let rendered = [relations.clone(), ranges, metadata].concat().join("\n");
        assert!(
            !rendered.contains("->pe_owner") && !rendered.contains("<-pe_owner"),
            "整库清理不得再走 pe_owner 图遍历: {rendered}"
        );
        assert_eq!(
            relations,
            ref0s
                .iter()
                .map(|ref0| format!("DELETE {};", owner_range_of(ref0)))
                .collect::<Vec<_>>(),
            "每个 Ref0 只出一条 owner 区间删除"
        );
    }

    /// 上界漏写与跨 Ref0 是这条语句仅有的两个致命写法：前者一路删到表尾，后者圈到
    /// 别人头上，两者执行时都不报错。`statement_check::is_owner_scoped_range`
    /// 拦下过的正是这两发（其一 2026-08-07 真漏进过工作区），但快删不走 staging、
    /// 没有那道闸门，断言只能留在这里。
    #[test]
    fn the_owner_range_is_ref0_scoped_and_never_open_ended() {
        for ref0 in ["24381", "23717", "4294967294"] {
            let sql = owner_range_of(ref0);
            let (beg, end) = sql
                .strip_prefix("pe_owner:[")
                .and_then(|rest| rest.strip_suffix(']'))
                .and_then(|rest| rest.split_once("]..=["))
                .unwrap_or_else(|| panic!("闭区间的两端都必须写出来: {sql}"));
            let (low, low_slot) = beg.split_once(", ").expect("下界是 [owner, 槽位]");
            let (high, high_slot) = end.split_once(", ").expect("上界是 [owner, 槽位]");
            assert_eq!(low, format!("pe:{ref0}_0"), "{sql}");
            assert_eq!(high, format!("pe:{ref0}_{RANGE_END}"), "{sql}");
            assert_eq!(
                low.rsplit_once('_').map(|(prefix, _)| prefix),
                high.rsplit_once('_').map(|(prefix, _)| prefix),
                "两端必须同一个 Ref0，否则圈到相邻库头上: {sql}"
            );
            assert_eq!((low_slot, high_slot), ("NONE", ".."), "{sql}");
        }
    }

    /// 后置条件必须连 owner 边一起数。只数 PE 的话，删边语句圈错区间不会有任何
    /// 东西喊——清库照样报成功，残留边留给下一次重建去撞。
    #[test]
    fn the_postcondition_counts_owner_edges_in_every_ref0_range() {
        let ref0s = ["23717".to_string(), "31909".to_string()];
        let sql = render_verify_query(7333, &ref0s);
        let statements = sql.lines().collect::<Vec<_>>();
        assert_eq!(statements.len(), 1 + ref0s.len(), "{sql}");
        assert!(
            statements[0].contains("FROM pe WHERE dbnum = 7333"),
            "{sql}"
        );
        for (offset, ref0) in ref0s.iter().enumerate() {
            assert_eq!(
                statements[offset + 1],
                format!(
                    "SELECT count() AS count FROM {} GROUP ALL;",
                    owner_range_of(ref0)
                ),
                "语句顺序必须与 ref0s 一致，调用方按下标取残留数: {sql}"
            );
        }
    }

    /// 回退重建变体（ADR-021）：数据阶段与快删完全同源，元数据阶段的差别是
    /// 承诺——水位行清值不删行（登记身份保留）、spatial epoch
    /// 同批递增，且水位处置是最后一句（清库的提交点：半途失败时水位未动，
    /// 下一轮仍判回退、幂等重放）。
    #[test]
    fn the_reinit_wipe_keeps_the_identity_row_and_bumps_the_epoch() {
        let (_, drop_ranges, _) = render_delete_phases(
            7997,
            &["24381".into()],
            &["EQUI".into()],
            WatermarkDisposal::DropRow,
        );
        let (_, ranges, metadata) = render_delete_phases(
            7997,
            &["24381".into()],
            &["EQUI".into()],
            WatermarkDisposal::ResetForReinit,
        );
        assert_eq!(
            ranges, drop_ranges,
            "数据阶段必须与快删同源，不许自己长一套"
        );
        assert!(
            metadata
                .iter()
                .all(|sql| !sql.contains("DELETE dbnum_watermark")),
            "登记身份必须原地留下: {metadata:?}"
        );
        assert!(
            metadata
                .iter()
                .all(|sql| !sql.contains("dbnum_info_table") && !sql.contains("dbnum_stats_state")),
            "Ref0 统计已退役（两张表启动时整表删除），清库不再点名它们: {metadata:?}"
        );
        assert!(
            metadata
                .iter()
                .any(|sql| sql.contains("spatial_epoch:current")),
            "清库必须留下库侧空间痕迹（epoch bump）: {metadata:?}"
        );
        assert_eq!(
            metadata.last().unwrap(),
            "UPDATE dbnum_watermark:7997 SET applied_sesno = 0, sesno = 0, \
             applied_sesno_time = NONE, confirmed_empty_baseline_sesno = NONE, \
             model_sesno = 0, model_sesno_time = NONE, model_settled_at = NONE, \
             model_lazy_roots = NONE, model_dead_roots = NONE, \
             model_roots_observed_at = NONE;",
            "水位清值必须是元数据阶段的最后一句（清库的提交点）"
        );
        // ADR-060 D8：模型水位与数据水位同一句、同一事务归零。分开写就有半清状态，
        // 而两枚水位「相等」正是一致性判据本身——一枚归零一枚没归，判出来的一致是假的。
        assert!(
            metadata.last().unwrap().contains("model_sesno = 0"),
            "模型水位必须与数据水位同一句归零: {metadata:?}"
        );
    }

    #[test]
    fn metadata_is_one_explicit_transaction_with_the_watermark_last() {
        let (_, _, metadata) = render_delete_phases(
            7997,
            &["24381".into()],
            &["EQUI".into()],
            WatermarkDisposal::ResetForReinit,
        );
        let sql = render_transactional_phase(&metadata).expect("metadata transaction");
        assert_eq!(sql.matches("BEGIN TRANSACTION;").count(), 1, "{sql}");
        assert_eq!(sql.matches("COMMIT TRANSACTION;").count(), 1, "{sql}");
        assert!(sql.starts_with("BEGIN TRANSACTION;\n"), "{sql}");
        assert!(sql.ends_with("\nCOMMIT TRANSACTION;"), "{sql}");
        let watermark = sql
            .rfind("UPDATE dbnum_watermark:7997")
            .expect("watermark update");
        let commit = sql.rfind("COMMIT TRANSACTION;").expect("commit");
        assert!(
            watermark < commit,
            "水位更新必须是事务内最后一条元数据语句: {sql}"
        );
        assert_eq!(
            sql[watermark..commit].matches(';').count(),
            1,
            "水位之后不得再有元数据语句: {sql}"
        );
    }

    /// 待确认-8：`room_panel_relate` 必须与 `room_relate` 一起纳入 Ref0 区间清库。
    ///
    /// 两者是同源姐妹边（同一面板重算入口先清后写、都是 Ref0 前缀 record id）。
    /// 只删 `room_relate` 而漏删 `room_panel_relate`，回退整库重建后会残留指向已删
    /// 房间/面板的悬空边（房间重算只对当前存在的实体先清后写，够不到孤儿）。
    /// 从 `RANGE_TABLES` 移除 `room_panel_relate` 即让本测试变红。
    #[test]
    fn the_wipe_deletes_room_panel_relate_alongside_room_relate() {
        for disposal in [
            WatermarkDisposal::DropRow,
            WatermarkDisposal::ResetForReinit,
        ] {
            let (_, ranges, _) =
                render_delete_phases(7997, &["24381".into()], &["PANE".into()], disposal);
            assert!(
                ranges.contains(&"DELETE room_relate:24381_0..24381_9999999999;".into()),
                "room_relate 应在 Ref0 区间清库集内: {ranges:?}"
            );
            assert!(
                ranges.contains(&"DELETE room_panel_relate:24381_0..24381_9999999999;".into()),
                "room_panel_relate 是 room_relate 的同源姐妹边，必须一并纳入 Ref0 \
                 区间清库，否则回退重建后残留孤儿边: {ranges:?}"
            );
        }
    }

    /// 交付台账不随库清（plan 2026-09-22 D7）：`datacenter_version` 是 rs-server 的提资状态账，
    /// `datacenter_delete` 是待交中台删的老位号——待删的老位号仍待删，与库重不重建无关。
    /// 两张表都**不在** `RANGE_TABLES`，三种水位处置渲出的清库语句一条都不点名它们；
    /// 往 `RANGE_TABLES` 加任一张即让本测试变红。
    #[test]
    fn the_wipe_never_touches_the_delivery_ledgers() {
        for ledger in ["datacenter_version", "datacenter_delete"] {
            assert!(
                !RANGE_TABLES.contains(&ledger),
                "{ledger} 是交付台账，不进 Ref0 区间清库集: {RANGE_TABLES:?}"
            );
        }
        for disposal in [
            WatermarkDisposal::DropRow,
            WatermarkDisposal::ResetForReinit,
            WatermarkDisposal::RestartInitializationData,
        ] {
            let (relations, ranges, metadata) =
                render_delete_phases(7997, &["24381".into()], &["BRAN".into()], disposal);
            for statement in relations.iter().chain(&ranges).chain(&metadata) {
                assert!(
                    !statement.contains("datacenter"),
                    "{disposal:?} 的清库语句不得碰交付台账: {statement}"
                );
            }
        }
    }

    fn rollback_sql(dbnum: u32, target: i32, nouns: &[&str]) -> String {
        let nouns = nouns
            .iter()
            .map(|n| (*n).to_string())
            .chain(std::iter::once("ATT_UDA".to_string()))
            .collect::<Vec<_>>();
        let render = render_rollback(dbnum, target, &nouns, WriteIntent::ApplyWindow);
        [render.deletes, render.control].concat().join("\n")
    }

    /// t-664 ⑥：ModelOnly 的 S 是模型水位，这类任务没写过数据面——回退只退模型面 + 房间边，
    /// `applied_sesno` / `sesno` 与 noun 行一个都不动，否则上一窗已收口的 (S, applied] 数据行被删、
    /// 重排的 ModelOnly 又不补数据。RoomOnly 更窄：只退房间边，水位一枚不动（ADR-073 D2）。
    #[test]
    fn a_model_only_or_room_only_rollback_leaves_the_data_face_alone() {
        let nouns: Vec<String> = vec!["ATT_UDA".into(), "EQUI".into()];
        let model_only = render_rollback(7997, 41, &nouns, WriteIntent::ModelOnly);
        let sql = [model_only.deletes.clone(), model_only.control.clone()]
            .concat()
            .join("\n");
        assert!(
            !sql.contains("DELETE EQUI") && !sql.contains("DELETE ATT_UDA"),
            "ModelOnly 不删数据面: {sql}"
        );
        for table in MODEL_FACE_TABLES {
            assert!(
                sql.contains(&format!(
                    "DELETE {table} WHERE dbnum = 7997 AND model_sesno > 41;"
                )),
                "ModelOnly 仍退模型面 {table}: {sql}"
            );
        }
        assert!(
            !sql.contains("gen_root"),
            "逐根凭证行随 gen_root 退役（ADR-079），回退没有它要删: {sql}"
        );
        assert!(sql.contains("DELETE room_relate WHERE in.dbnum = 7997;"));
        assert!(sql.contains("DELETE room_relate WHERE out.dbnum = 7997;"));
        assert!(sql.contains("DELETE room_panel_anchor WHERE dbnum = 7997 OR type::thing('pe', record::id(id)).dbnum = 7997;"));
        let watermark = &model_only.control[0];
        assert!(
            !watermark.contains("applied_sesno") && !watermark.contains(" sesno ="),
            "ModelOnly 不动数据水位: {watermark}"
        );
        assert!(watermark.contains("model_sesno = math::min([model_sesno ?: 0, 41])"));
        assert!(
            !watermark.contains("room_"),
            "库上没有房间水位可退: {watermark}"
        );
        assert!(watermark.contains("state_revision = (state_revision ?? 0) + 1"));
        assert_eq!(
            model_only.control.last().unwrap(),
            "DELETE dbnum_write_state:7997;"
        );

        let room_only = render_rollback(7997, 41, &nouns, WriteIntent::RoomOnly);
        let sql = [room_only.deletes.clone(), room_only.control.clone()]
            .concat()
            .join("\n");
        assert!(
            !sql.contains("DELETE EQUI")
                && MODEL_FACE_TABLES
                    .iter()
                    .all(|table| !sql.contains(&format!("DELETE {table} ")))
                && !sql.contains("gen_root"),
            "RoomOnly 只退房间面: {sql}"
        );
        assert!(sql.contains("DELETE room_relate WHERE in.dbnum = 7997;"));
        assert!(sql.contains("DELETE room_relate WHERE out.dbnum = 7997;"));
        assert!(sql.contains("DELETE room_panel_relate WHERE in.dbnum = 7997;"));
        assert!(sql.contains("DELETE room_panel_relate WHERE out.dbnum = 7997;"));
        assert!(sql.contains("DELETE room_panel_anchor WHERE dbnum = 7997 OR type::thing('pe', record::id(id)).dbnum = 7997;"));
        let watermark = &room_only.control[0];
        assert!(
            !watermark.contains("math::min"),
            "RoomOnly 不动任何一枚水位: {watermark}"
        );
        assert!(watermark.contains("state_revision = (state_revision ?? 0) + 1"));
        // 三种意图的 SQL 仍然一句 SELECT 都没有（W3）。
        for intent in [
            WriteIntent::ApplyWindow,
            WriteIntent::ModelOnly,
            WriteIntent::RoomOnly,
        ] {
            let render = render_rollback(7997, 41, &nouns, intent);
            let sql = [render.deletes, render.control].concat().join("\n");
            assert!(!sql.contains("SELECT"), "{intent:?}: {sql}");
        }
    }

    /// ADR-072 W3 的源码钉：回退全部是按 `(dbnum, sesno)` 的谓词 `DELETE`，一句 `SELECT`
    /// 都没有——老 `prune_above_watermark` 那套「SELECT id, noun FROM pe … → 逐键删」是
    /// 这条纪律要换掉的东西。
    #[test]
    fn the_rollback_never_selects_before_it_deletes() {
        let sql = rollback_sql(7997, 41, &["EQUI", "PANE"]);
        assert!(!sql.contains("SELECT"), "回退渲染不得含 SELECT:\n{sql}");
        assert!(
            !sql.contains("->pe_owner") && !sql.contains("<-pe_owner"),
            "也不得走图遍历逐键删:\n{sql}"
        );
    }

    /// §4.3 的 2–6 逐条：数据面 / 模型面 / 房间边 / 两水位 / 标记行，且顺序固定
    /// ——`pe` 顶点排在 noun 行之后（删顶点级联带走挂在它身上的边），标记行最后删
    /// （它是回退的提交点）。
    #[test]
    fn the_rollback_covers_every_face_and_ends_at_the_marker() {
        let render = render_rollback(
            7997,
            41,
            &["ATT_UDA".into(), "EQUI".into(), "PANE".into()],
            WriteIntent::ApplyWindow,
        );
        let sql = [render.deletes.clone(), render.control.clone()]
            .concat()
            .join("\n");
        let at = |needle: &str| {
            sql.find(needle)
                .unwrap_or_else(|| panic!("缺 {needle}\n{sql}"))
        };
        at("DELETE EQUI WHERE dbnum = 7997 AND sesno > 41;");
        at("DELETE PANE WHERE dbnum = 7997 AND sesno > 41;");
        at("DELETE ATT_UDA WHERE dbnum = 7997 AND sesno > 41;");
        for table in MODEL_FACE_TABLES {
            at(&format!(
                "DELETE {table} WHERE dbnum = 7997 AND model_sesno > 41;"
            ));
        }
        // P 点分表随模型面退（行上是发布时的 sesno）。
        at("DELETE pe_ptset WHERE dbnum = 7997 AND sesno > 41;");
        assert!(
            !sql.contains("gen_root"),
            "逐根凭证行随 gen_root 退役（ADR-079）:\n{sql}"
        );
        // 列上套 `<int>` 会让优化器整条放弃索引（证据页 §3.1），一处都不许有。
        assert!(
            !sql.contains("<int>"),
            "回退谓词不得给列套转型，否则每次回退都全表扫:\n{sql}"
        );
        // 房间边行上没有 dbnum 列，谓词落在两端解引用上：`in`（面板 / 房间那一端的 pe 行）
        // 与 `out`（构件那一端的 pe 行）。只发 `in` 会漏掉「本库构件、别库面板」的跨库成员边。
        // 面板锚点按 `dbnum` 列与历史无列回退 `pe.dbnum` 双条件精准落在本库。
        at("DELETE room_relate WHERE in.dbnum = 7997;");
        at("DELETE room_relate WHERE out.dbnum = 7997;");
        at("DELETE room_panel_relate WHERE in.dbnum = 7997;");
        at("DELETE room_panel_relate WHERE out.dbnum = 7997;");
        at("DELETE room_panel_anchor WHERE dbnum = 7997 OR type::thing('pe', record::id(id)).dbnum = 7997;");
        assert!(
            !sql.contains("DELETE room_relate WHERE dbnum ="),
            "边行没有 dbnum 列，那个谓词会静默删不掉任何东西:\n{sql}"
        );

        // 两水位一起退（D3 崩溃不分面），且是 min 不是赋值——已经更低的水位不许被抬上来；
        // 行上没有第三枚（ADR-073 W3）。
        let watermark = &render.control[0];
        assert!(!watermark.contains("room_"), "{watermark}");
        for field in ["applied_sesno", "model_sesno"] {
            assert!(
                watermark.contains(&format!("{field} = math::min([{field} ?: 0, 41])")),
                "{field} 必须 min 到 41: {watermark}"
            );
        }
        assert!(
            watermark.contains("state_revision = (state_revision ?? 0) + 1"),
            "{watermark}"
        );
        assert!(
            render.control[1].contains("spatial_epoch:current"),
            "回退删掉了 inst_relate / room_relate 行，epoch 必须递增: {:?}",
            render.control
        );
        assert_eq!(
            render.control.last().unwrap(),
            "DELETE dbnum_write_state:7997;",
            "标记行是回退的提交点，必须最后删: {:?}",
            render.control
        );
    }

    /// 计划 §9-1：回退按 `tx_limits` 合块，不再逐键一笔事务。
    #[test]
    fn the_rollback_batches_by_the_transaction_limits_instead_of_one_per_key() {
        let nouns = (0..300)
            .map(|index| format!("N{index}"))
            .collect::<Vec<_>>();
        let render = render_rollback(7997, 41, &nouns, WriteIntent::ApplyWindow);
        let roomy = chunk_into_transactions(
            &render.deletes,
            crate::data_interface::tx_limits::DataTxLimits::default(),
        );
        assert_eq!(roomy.len(), 1, "生效上限下 306 条谓词删只要一笔事务");
        assert!(roomy[0].starts_with("BEGIN TRANSACTION;\n"));
        assert!(roomy[0].ends_with("\nCOMMIT TRANSACTION;"));

        let tight = chunk_into_transactions(
            &render.deletes,
            crate::data_interface::tx_limits::DataTxLimits {
                max_write_rows: 50,
                ..Default::default()
            },
        );
        assert_eq!(tight.len(), render.deletes.len().div_ceil(50));
        for batch in &tight {
            assert_eq!(batch.matches("BEGIN TRANSACTION;").count(), 1, "{batch}");
            assert!(batch.matches("DELETE ").count() <= 50, "{batch}");
        }
        // 一条都不许漏：合块只是换包装。
        let packed = tight.join("\n");
        for statement in &render.deletes {
            assert!(packed.contains(statement.as_str()), "漏了 {statement}");
        }

        // 字节上限也管用：单条就撑爆时每条自成一笔，而不是拼成一个超限事务。
        let byte_capped = chunk_into_transactions(
            &render.deletes,
            crate::data_interface::tx_limits::DataTxLimits {
                max_bytes: 1,
                ..Default::default()
            },
        );
        assert_eq!(byte_capped.len(), render.deletes.len());
    }

    /// 意图决定走哪条清理路（§4.3-1）：初始化 / 重初始化没有「S 版本」可退，整库 wipe。
    #[test]
    fn initialize_and_reinitialize_take_the_wipe_path() {
        use crate::data_interface::write_state::WriteIntent;
        let source = include_str!("fast_delete.rs");
        let body = source
            .split_once("pub async fn rollback_to_watermark(")
            .expect("rollback entry")
            .1
            .split_once("\n}\n")
            .expect("body")
            .0;
        assert!(
            body.contains("if intent.wipes_whole_dbnum()")
                && body.contains("wipe_dbnum_for_reinit_on(db, dbnum)"),
            "初始化那一档必须走整库 wipe，且清的是传进来的那个库: {body}"
        );
        assert!(WriteIntent::Initialize.wipes_whole_dbnum());
        assert!(!WriteIntent::ApplyWindow.wipes_whole_dbnum());
    }

    /// 回退**不删 `pe` 顶点**（2026-09-10 翻转，见 `render_rollback` 文档）。
    ///
    /// 删顶点会级联带走「属主 → 本元素」那条 `pe_owner` 成员边，而边 id 里的槽位号只存在于
    /// 属主的成员表里，属主没进本窗口时重放补不回来（实测见证据页 §4）。数据面靠行幂等收敛，
    /// `pe` 不需要先删——这一条与 `element_batch` 模块头「pe 行为什么不删」是同一条纪律。
    ///
    /// 本测试同时钉住「没有任何一句重建入边」：真去删顶点了，就得先把这一半补上。
    #[test]
    fn the_rollback_never_deletes_the_pe_vertex_so_the_membership_edge_survives() {
        let sql = rollback_sql(7997, 41, &["EQUI"]);
        assert!(
            !sql.contains("DELETE pe WHERE"),
            "回退不得删 pe 顶点——级联会带走属主名下那条成员边:\n{sql}"
        );
        assert!(
            !sql.contains("DELETE pe:") && !sql.contains("DELETE pe;"),
            "任何形态的 pe 行删除都不许有:\n{sql}"
        );
        // 卫星行照删：它们没有边挂着，是「先删后插」的删那一半。
        assert!(
            sql.contains("DELETE EQUI WHERE dbnum = 7997 AND sesno > 41;"),
            "{sql}"
        );
        assert!(
            sql.contains("DELETE ATT_UDA WHERE dbnum = 7997 AND sesno > 41;"),
            "{sql}"
        );
        assert!(
            !sql.contains("INSERT RELATION"),
            "既然不删顶点就不必重建入边；哪天真要删顶点了，这两条断言得一起改:\n{sql}"
        );
    }

    #[test]
    fn rejects_dynamic_table_name_injection() {
        assert!(valid_table_name("STWALL"));
        assert!(valid_table_name("TYPE_2"));
        assert!(!valid_table_name("PANE; DELETE pe"));
        assert!(!valid_table_name("lower"));
    }

    /// Ref0 取自 PE 前缀：一个库每个 extent 一个 `word0`，dbnum=7333 的 Ref0 是 23717/31909，
    /// 两者按位解码都回到 7333（`refno_route`）。不能把 dbnum 冒充 Ref0。
    #[test]
    fn ref0_ranges_come_from_pe_prefixes_not_from_the_dbnum() {
        let (pe_rows, ref0s) = collect_ref0s(vec![
            Ref0Row {
                prefix: "pe:31909".into(),
                count: 2,
            },
            Ref0Row {
                prefix: "pe:23717".into(),
                count: 3,
            },
        ])
        .expect("valid Ref0 rows");

        assert_eq!(pe_rows, 5);
        assert_eq!(ref0s, vec!["23717", "31909"]);
        for ref0 in &ref0s {
            let word0: u32 = ref0.parse().unwrap();
            assert_eq!(
                crate::data_interface::refno_route::refno_dbnum(aios_core::RefU64::from_two_nums(
                    word0, 1
                )),
                Some(7333),
                "{ref0}"
            );
        }
        let (_, ranges, _) =
            render_delete_phases(7333, &ref0s, &[], WatermarkDisposal::ResetForReinit);
        assert!(ranges.contains(&"DELETE pe:23717_0..23717_9999999999;".into()));
        assert!(ranges.contains(&"DELETE pe:31909_0..31909_9999999999;".into()));
        assert!(
            ranges.iter().all(|sql| !sql.contains("pe:7333_")),
            "{ranges:?}"
        );
    }

    /// 模型面的表清单从 `RANGE_TABLES` 滤出来，不另抄一份。整库清库把 `ref_rev` 插回原位，
    /// 所以抽完之后三种处置的语句与抽出前逐字相同——这条钉住「清库语句里没有房间谓词删」。
    ///
    /// `room_relate` 是模型面的表，但整库模型清理不按 id 区间删它、按构件端删（2026-11-22，房间归属丢失：
    /// `the_entry_clear_keeps_other_libraries_members_under_this_librarys_panels`）。
    #[test]
    fn model_face_tables_are_range_tables_without_pe_and_ref_rev() {
        let filtered = RANGE_TABLES
            .iter()
            .copied()
            .filter(|table| is_model_face_range_table(table))
            .collect::<Vec<_>>();
        assert_eq!(
            filtered,
            vec![
                "inst_relate",
                "tubi_relate",
                "room_relate",
                "room_panel_relate",
                "room_panel_anchor",
                "geo_relate",
                "inst_info",
                "aabb",
                "trans",
                "pe_ptset",
            ]
        );
        let rendered = render_model_face_wipe(7997, &["24381".into()]);
        for table in &filtered {
            let ranged = rendered
                .range_deletes
                .iter()
                .any(|sql| sql.starts_with(&format!("DELETE {table}:")));
            assert_eq!(
                ranged,
                *table != "room_relate",
                "模型面的表按 id 区间删，只有 room_relate 例外（按构件端删）: {table} {:?}",
                rendered.range_deletes
            );
        }
        assert!(
            rendered
                .range_deletes
                .iter()
                .all(|sql| !sql.contains("WHERE"))
        );
        assert_eq!(
            rendered.room_predicates,
            vec![
                "DELETE room_relate WHERE out >= pe:24381_0 AND out <= pe:24381_9999999999;"
                    .to_string(),
                "DELETE room_panel_relate WHERE in.dbnum = 7997;".to_string(),
                "DELETE room_panel_relate WHERE out.dbnum = 7997;".to_string(),
                "DELETE room_panel_anchor WHERE dbnum = 7997 OR type::thing('pe', record::id(id)).dbnum = 7997;"
                    .to_string(),
            ]
        );
        let two = render_model_face_wipe(7997, &["24381".into(), "16189".into()]);
        assert_eq!(
            two.room_predicates,
            vec![
                "DELETE room_relate WHERE out >= pe:24381_0 AND out <= pe:24381_9999999999;"
                    .to_string(),
                "DELETE room_relate WHERE out >= pe:16189_0 AND out <= pe:16189_9999999999;"
                    .to_string(),
                "DELETE room_panel_relate WHERE in.dbnum = 7997;".to_string(),
                "DELETE room_panel_relate WHERE out.dbnum = 7997;".to_string(),
                "DELETE room_panel_anchor WHERE dbnum = 7997 OR type::thing('pe', record::id(id)).dbnum = 7997;"
                    .to_string(),
            ],
            "每个 Ref0 一句按构件端删，房间 → 面板两端与面板锚点各一句"
        );
        for disposal in [
            WatermarkDisposal::DropRow,
            WatermarkDisposal::ResetForReinit,
            WatermarkDisposal::RestartInitializationData,
        ] {
            let (relations, ranges, metadata) =
                render_delete_phases(7997, &["24381".into()], &["BRAN".into()], disposal);
            for statement in relations.iter().chain(&ranges).chain(&metadata) {
                assert!(
                    !statement.contains("WHERE in.dbnum") && !statement.contains("WHERE out"),
                    "整库清库仍走 Ref0 区间，不改用房间谓词: {statement}"
                );
            }
        }
    }

    /// 整库清库的区间删一句没变（2026-11-22 整库模型清理把 `room_relate` 改成按构件端删之后）：`room_relate` 照旧按 id
    /// 的 Ref0 区间删、排在原来的位置；`RestartInitializationData` 照旧不碰模型面。这条在改动之前的代码上先跑过一遍。
    #[test]
    fn the_whole_library_wipe_still_deletes_room_relate_by_its_id_range() {
        let range = |table: &str| format!("DELETE {table}:24381_0..24381_9999999999;");
        for disposal in [
            WatermarkDisposal::DropRow,
            WatermarkDisposal::ResetForReinit,
        ] {
            let (_, ranges, _) =
                render_delete_phases(7997, &["24381".into()], &["BRAN".into()], disposal);
            assert_eq!(
                ranges,
                [
                    "inst_relate",
                    "tubi_relate",
                    "room_relate",
                    "room_panel_relate",
                    "room_panel_anchor",
                    "ref_rev",
                    "geo_relate",
                    "inst_info",
                    "aabb",
                    "trans",
                    "pe_ptset",
                    "BRAN",
                    "ATT_UDA",
                    "pe",
                ]
                .map(range),
                "{disposal:?}"
            );
        }
        let (_, ranges, _) = render_delete_phases(
            7997,
            &["24381".into()],
            &["BRAN".into()],
            WatermarkDisposal::RestartInitializationData,
        );
        assert_eq!(ranges, ["ref_rev", "BRAN", "ATT_UDA", "pe"].map(range));
    }

    /// 模型水位半边与 `ResetForReinit` 逐字相同；整库模型清理不碰 pe、noun、交付台账、数据水位行。
    #[test]
    fn the_model_face_wipe_matches_the_reinit_watermark_and_leaves_the_data_face() {
        let (_, _, metadata) = render_delete_phases(
            7997,
            &["24381".into()],
            &["EQUI".into()],
            WatermarkDisposal::ResetForReinit,
        );
        let full = metadata.last().expect("watermark update");
        assert!(
            full.contains(MODEL_WATERMARK_RESET),
            "回退重建的水位句必须含同一段模型半边: {full}"
        );
        let rendered = render_model_face_wipe(7997, &["24381".into()]);
        assert_eq!(
            rendered.metadata[0],
            metadata
                .iter()
                .find(|sql| sql.contains("spatial_epoch:current"))
                .expect("epoch")
                .as_str()
        );
        assert!(
            rendered.metadata[1].contains(MODEL_WATERMARK_RESET),
            "模型清理的水位句必须是同一段: {}",
            rendered.metadata[1]
        );
        assert!(rendered.metadata[1].contains("state_revision = (state_revision ?? 0) + 1"));
        let sql = [
            rendered.composite_deletes.clone(),
            rendered.range_deletes.clone(),
            rendered.room_predicates.clone(),
            rendered.metadata.clone(),
        ]
        .concat()
        .join("\n");
        assert!(
            !sql.contains("DELETE pe:") && !sql.contains("DELETE pe;"),
            "{sql}"
        );
        assert!(!sql.contains("datacenter"), "{sql}");
        assert!(!sql.contains("dbnum_info_table"), "{sql}");
        assert!(!sql.contains("DELETE dbnum_watermark"), "{sql}");
        assert!(!sql.contains("applied_sesno"), "{sql}");
        for noun in ["EQUI", "BRAN", "PANE", "ATT_UDA"] {
            assert!(!sql.contains(&format!("DELETE {noun}")), "{noun}: {sql}");
        }
        assert!(
            !sql.contains("forget_persisted_catalogue_rows"),
            "渲染层不该点目录 memo"
        );
    }

    /// 整库清理连几何一起清的先后（2026-10-22）：收键 → 删库行 → 删几何。键在行前收（`inst_geo` 不按
    /// Ref0 寻址，行一删就收不出来），几何在行后删（反过来会先删掉模型还要用的）；库上有这个库的模型行要清
    /// ——权威面，或基线没落的库里的残留（2026-11-11）——才收、删库上那一份，两档同一个先后。
    /// 生成锁排在最前由行为测试钉（`projection_removal_contract`：同库在飞时一行不删）；
    /// 这三步要全局 `SUL_DB` 和盘上的 `.mesh`，单测里没有，只能按源码先后钉。
    #[test]
    fn the_model_face_wipe_collects_geometry_before_the_rows_and_purges_after() {
        let body = include_str!("fast_delete.rs")
            .split_once("pub async fn wipe_dbnum_model_face(")
            .expect("model face wipe exists")
            .1
            .split_once("pub(crate) async fn wipe_dbnum_model_face_on(")
            .expect("library half follows")
            .0;
        let collect = body
            .find("mesh_purge::dbnum_mesh_ids(dbnum, on_database)")
            .expect("收键");
        let wipe = body
            .find("wipe_dbnum_model_face_on(&SUL_DB, dbnum)")
            .expect("删库行");
        let residue = body
            .find("wipe_unbaselined_model_face_on(&SUL_DB, dbnum)")
            .expect("删库上的残留");
        let purge = body
            .find("mesh_purge::purge_geometry(&SUL_DB, keys, on_database)")
            .expect("删几何");
        assert!(
            collect < wipe && wipe < purge && collect < residue && residue < purge,
            "顺序必须是 收键 → 删库行 → 删几何: {body}"
        );
        assert!(
            body.contains("let database = if route.is_database() {")
                && body.contains(
                    "} else if holds_unbaselined_model_rows(&route, crate::options::store_mode().is_durable()) {"
                )
                && body.contains("let on_database = database != ModelFaceDatabase::Untouched;"),
            "库上有行要清的两档才收、删库上那一份；其余只作废投影: {body}"
        );
        assert!(
            body.contains("geometry.purges()"),
            "要不要连几何清由调用方的 ClearGeometry 定: {body}"
        );
        // 残留那一档与权威面那一档一样先摘写后台、攥着生成锁：清的时候不许有按需生成的根落进来。
        let quiesce = body
            .find("model_write_behind::quiesce_dbnum_for_wipe(dbnum)")
            .expect("摘写后台");
        assert!(quiesce < collect, "{body}");
    }

    /// 管身行的盒与变换的键：隐式管身没有 refno，记录号是身份的 SHA-256（`e3d_mesh_store::geometry_record_id`）——
    /// 64 位十六进制、不含下划线，落不进任何 `<ref0>_0..<ref0>_9999999999` 区间。`A` / `B` 是 8000 的两段，`Z` 是 8001 的。
    const TUBE_KEY_A: &str = "a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0";
    const TUBE_KEY_B: &str = "b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1b1";
    const TUBE_KEY_Z: &str = "c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9c9";

    /// 一只 `mem://` 库：8000（Ref0 24381）已初始化——有 `pe`、有水位——模型面是**生产的写法**
    /// （`model_db_adapter::RowBatch::render`）：
    /// - 构件行 `inst_relate` / `inst_info` / `aabb` / `trans` 的 id 是 `<ref0>_<ref1>`；
    /// - 管身边 `tubi_relate` 是 `INSERT RELATION`、复合键 `[pe:⟨分支⟩, 槽位]`，盒与变换按身份哈希做键；
    /// - 几何边 `geo_relate` 是 `INSERT RELATION`、复合键 `[inst_info:⟨键⟩, inst_geo:⟨网格⟩]`。
    ///
    /// 另有三种历史行：普通 `INSERT` 写的管身行与几何边（`in` 只是字段，不是图边，顶点删了它们不跟着走），
    /// 老的字符串 id。旁边是 8001（Ref0 31909）自己的一套，谁也不该碰。
    async fn initialized_model_face(name: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("initialized_model_face")
            .use_db(name)
            .await
            .unwrap();
        let seed = "CREATE pe:24381_1 SET dbnum = 8000, sesno = 4, noun = 'BRAN';\
             CREATE pe:24381_10 SET dbnum = 8000, noun = 'BRAN';\
             CREATE pe:24381_20 SET dbnum = 8000, noun = 'BRAN';\
             CREATE inst_relate:24381_10 SET in = pe:24381_10, dbnum = 8000;\
             CREATE inst_relate:24381_20 SET in = pe:24381_20, dbnum = 8000;\
             CREATE inst_info:24381_10 SET dbnum = 8000;\
             CREATE aabb:24381_10 SET dbnum = 8000;\
             CREATE trans:24381_10 SET dbnum = 8000;\
             CREATE ref_rev:24381_1 SET dbnum = 8000;\
             CREATE BRAN:24381_10 SET dbnum = 8000;\
             CREATE room_relate SET in = pe:24381_1, out = pe:24381_10;\
             CREATE room_panel_relate SET in = pe:24381_1, out = pe:24381_20;\
             CREATE aabb:deadbeef SET mesh = true;\
             CREATE aabb:⟨<A>⟩ SET d = {mins:[0,0,0],maxs:[100,10,10]};\
             CREATE trans:⟨<A>⟩ SET d = {translation:[50,5,5],rotation:[0,0,0,1],scale:[5,5,100]};\
             CREATE aabb:⟨<B>⟩ SET d = {mins:[100,0,0],maxs:[300,10,10]};\
             CREATE trans:⟨<B>⟩ SET d = {translation:[200,5,5],rotation:[0,0,0,1],scale:[5,5,200]};\
             CREATE aabb:⟨<Z>⟩ SET d = {mins:[0,0,0],maxs:[10,10,900]};\
             CREATE trans:⟨<Z>⟩ SET d = {translation:[5,5,450],rotation:[0,0,0,1],scale:[5,5,900]};\
             INSERT RELATION INTO tubi_relate [\
                {id: tubi_relate:[pe:⟨24381_20⟩, 0], in: pe:⟨24381_20⟩, out: inst_geo:tube, \
                 leave: pe:⟨24381_21⟩, arrive: pe:⟨24381_22⟩, aabb: aabb:⟨<A>⟩, world_trans: trans:⟨<A>⟩, \
                 anc: [1], dbnum: 8000, model_sesno: 4},\
                {id: tubi_relate:[pe:⟨24381_20⟩, 1], in: pe:⟨24381_20⟩, out: inst_geo:tube, \
                 leave: pe:⟨24381_22⟩, arrive: pe:⟨24381_23⟩, aabb: aabb:⟨<B>⟩, world_trans: trans:⟨<B>⟩, \
                 anc: [1], dbnum: 8000, model_sesno: 4},\
                {id: tubi_relate:[pe:⟨31909_1⟩, 0], in: pe:⟨31909_1⟩, out: inst_geo:tube, \
                 leave: pe:⟨31909_2⟩, arrive: pe:⟨31909_3⟩, aabb: aabb:⟨<Z>⟩, world_trans: trans:⟨<Z>⟩, \
                 anc: [2], dbnum: 8001, model_sesno: 9}];\
             INSERT INTO tubi_relate [\
                {id: tubi_relate:[pe:⟨24381_10⟩, 0], in: pe:⟨24381_10⟩, out: inst_geo:tube, dbnum: 8000}];\
             CREATE tubi_relate:24381_20 SET in = pe:24381_20, dbnum = 8000;\
             INSERT RELATION INTO geo_relate [\
                {id: geo_relate:[inst_info:⟨24381_10⟩, inst_geo:⟨mesh1⟩], in: inst_info:⟨24381_10⟩, out: inst_geo:⟨mesh1⟩},\
                {id: geo_relate:[inst_info:⟨31909_1⟩, inst_geo:⟨mesh1⟩], in: inst_info:⟨31909_1⟩, out: inst_geo:⟨mesh1⟩}];\
             INSERT INTO geo_relate [\
                {id: geo_relate:[inst_info:⟨24381_10⟩, inst_geo:⟨mesh2⟩], in: inst_info:⟨24381_10⟩, out: inst_geo:⟨mesh2⟩}];\
             CREATE geo_relate:24381_10 SET dbnum = 8000;\
             CREATE pe:31909_1 SET dbnum = 8001, noun = 'BRAN';\
             CREATE inst_relate:31909_1 SET in = pe:31909_1, dbnum = 8001;\
             CREATE inst_info:31909_1 SET dbnum = 8001;\
             CREATE dbnum_watermark:8000 SET applied_sesno = 4, sesno = 4, model_sesno = 4, \
                 state_revision = 2;"
            .replace("<A>", TUBE_KEY_A)
            .replace("<B>", TUBE_KEY_B)
            .replace("<Z>", TUBE_KEY_Z);
        db.query(seed).await.unwrap().check().unwrap();
        db
    }

    /// [`initialized_model_face`] 里管身行与两种边还剩多少：
    /// `(8000 的管身行, 8000 的管身盒与变换, 库里全部几何边, 8001 的管身行, 8001 的管身盒与变换)`。
    /// 清干净是 `(0, 0, 1, 1, 2)`——几何边只剩 8001 的那一条。
    async fn tubes_and_edges_left(db: &Surreal<Any>) -> (usize, usize, usize, usize, usize) {
        let own_boxes = format!(
            "SELECT count() AS count FROM aabb:⟨{TUBE_KEY_A}⟩, trans:⟨{TUBE_KEY_A}⟩, \
             aabb:⟨{TUBE_KEY_B}⟩, trans:⟨{TUBE_KEY_B}⟩ GROUP ALL;"
        );
        let other_boxes = format!(
            "SELECT count() AS count FROM aabb:⟨{TUBE_KEY_Z}⟩, trans:⟨{TUBE_KEY_Z}⟩ GROUP ALL;"
        );
        (
            count_of(
                db,
                "SELECT count() AS count FROM tubi_relate WHERE dbnum = 8000 GROUP ALL;",
            )
            .await,
            count_of(db, &own_boxes).await,
            count_of(db, "SELECT count() AS count FROM geo_relate GROUP ALL;").await,
            count_of(
                db,
                "SELECT count() AS count FROM tubi_relate WHERE dbnum = 8001 GROUP ALL;",
            )
            .await,
            count_of(db, &other_boxes).await,
        )
    }

    /// 写两根几何和房间边，清掉模型面：八张表该库为零，`pe` / noun / 别的库不动，
    /// 模型水位归零且 `state_revision` 加一，数据水位留着。
    ///
    /// GitHub #147：夹具里的管身行与几何边是生产的写法（复合键），不是与 `pe` 同形的字符串 id。此前这条测试造的是
    /// `CREATE tubi_relate:24381_20 …`，按字符串区间删得掉，所以「清干净」一直过；生产的管身行不在那条区间里，
    /// 清理回成功、一行没少。管身的盒与变换要跟着行一起删（`model_db_adapter::render_tube_branch_resets` 同一条
    /// 纪律）：它们按身份做键、插入一律 `INSERT IGNORE`，只删行的话重建出来的管身沿用旧盒、旧变换。
    #[tokio::test]
    async fn wiping_the_model_face_on_mem_zeroes_eight_tables_and_keeps_pe() {
        let db = initialized_model_face("wipe").await;
        assert_eq!(
            tubes_and_edges_left(&db).await,
            (4, 4, 4, 1, 2),
            "夹具：8000 四条管身行（两条生产写法、一条非边、一条老 id）、四条几何边里三条是它的"
        );

        let result = wipe_dbnum_model_face_on(&db, 8000).await.unwrap();
        assert_eq!(result.dbnum, 8000);
        assert_eq!(result.ref0s, vec!["24381".to_string()]);
        assert_eq!(
            tubes_and_edges_left(&db).await,
            (0, 0, 1, 1, 2),
            "8000 的管身行、它们的盒与变换、几何边都清掉；8001 的一样不少"
        );

        #[derive(Debug, serde::Deserialize)]
        struct Mark {
            applied_sesno: i64,
            model_sesno: i64,
            state_revision: i64,
        }
        let mut response = db
            .query(
                "SELECT applied_sesno, model_sesno, state_revision FROM ONLY dbnum_watermark:8000;\
                 SELECT count() AS count FROM pe WHERE dbnum = 8000 GROUP ALL;\
                 SELECT count() AS count FROM ref_rev:24381_0..24381_9999999999 GROUP ALL;\
                 SELECT count() AS count FROM BRAN:24381_0..24381_9999999999 GROUP ALL;\
                 SELECT count() AS count FROM inst_relate:31909_0..31909_9999999999 GROUP ALL;\
                 SELECT count() AS count FROM aabb:deadbeef GROUP ALL;",
            )
            .await
            .unwrap()
            .check()
            .unwrap();
        let mark: Option<Mark> = response.take(0).unwrap();
        let mark = mark.expect("水位行还在");
        assert_eq!(mark.model_sesno, 0, "模型水位归零");
        assert_eq!(mark.state_revision, 3, "state_revision 加一");
        assert_eq!(mark.applied_sesno, 4, "数据水位不动");
        for (index, label) in [
            (1, "pe"),
            (2, "ref_rev"),
            (3, "BRAN"),
            (4, "别的库"),
            (5, "共享盒"),
        ] {
            let count = response
                .take::<Vec<CountRow>>(index)
                .unwrap()
                .first()
                .map(|row| row.count)
                .unwrap_or_default();
            assert!(count >= 1, "{label} 不该被整库模型清理删掉，剩下 {count}");
        }
    }

    /// 回退 / 清库按**构件那一侧**删房间边（issue #361 第六节）。
    ///
    /// 房间边的 `in` 是面板、`out` 是构件，两者可以分属不同库：7997 的房间面板把 8000 的
    /// 设备算成成员时，那条边的 `in` 在 7997、`out` 在 8000。清 8000 只发 `in.dbnum = 8000`
    /// 一条谓词，这条边一条都删不到，`out` 端随即指向已经删掉的 `pe` 行；`fn::room_relate_of`
    /// 与房间快照照样把它当成员取出来（ADR-010 D4 的幽灵形态）。
    ///
    /// 夹具照生产写行形状：边行只有 `in / out / room_num`，没有 `dbnum` 列，所以两端各发一句
    /// 解引用谓词是眼下唯一能覆盖两个方向的写法。它们都是整表扫（审核 N8，证据见
    /// `docs/evidence/2026-11-25-room-edge-delete-explain.md`）；这条测试只钉删得对。
    #[tokio::test]
    async fn a_wipe_clears_the_room_edges_of_this_librarys_members_even_when_the_panel_lives_elsewhere() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("room_edge_side").use_db("wipe").await.unwrap();
        db.query(
            "CREATE pe:24381_1 SET dbnum = 8000, noun = 'BRAN';
             CREATE pe:24381_10 SET dbnum = 8000, noun = 'EQUI';
             CREATE pe:15715_1 SET dbnum = 7997, noun = 'PANE';
             CREATE pe:31909_1 SET dbnum = 8001, noun = 'BRAN';
             -- 本库构件、别库面板：`out` 在 8000，`in` 在 7997。
             INSERT RELATION INTO room_relate [
                {id: room_relate:⟨15715_1_24381_10⟩, in: pe:⟨15715_1⟩, out: pe:⟨24381_10⟩, room_num: 'R261'}];
             -- 本库面板、别库构件：`in` 在 8000，`out` 在 8001。
             INSERT RELATION INTO room_relate [
                {id: room_relate:⟨24381_1_31909_1⟩, in: pe:⟨24381_1⟩, out: pe:⟨31909_1⟩, room_num: 'R262'}];
             -- 两头都不在本库：一句都不该动。
             INSERT RELATION INTO room_relate [
                {id: room_relate:⟨15715_1_31909_1⟩, in: pe:⟨15715_1⟩, out: pe:⟨31909_1⟩, room_num: 'R263'}];
             -- 面板边同形：`out` 端也是构件。
             INSERT RELATION INTO room_panel_relate [
                {id: room_panel_relate:⟨15715_2_24381_10⟩, in: pe:⟨15715_2⟩, out: pe:⟨24381_10⟩, room_num: 'R261'}];",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        let rendered = render_model_face_wipe(8000, &["24381".into()]);
        let mut statements = rendered.composite_deletes;
        statements.extend(rendered.range_deletes);
        statements.extend(rendered.room_predicates);
        db.query(statements.join("\n"))
            .await
            .unwrap()
            .check()
            .unwrap();

        let member_edges = count_of(
            &db,
            "SELECT count() AS count FROM room_relate GROUP ALL;",
        )
        .await;
        let panel_edges = count_of(
            &db,
            "SELECT count() AS count FROM room_panel_relate GROUP ALL;",
        )
        .await;
        assert_eq!(
            member_edges, 2,
            "清掉「本库构件当 out、别库面板当 in」那条；保留「两头都不在 8000」以及「本库面板、别库构件」（97eb56902：别库构件的房间归属归别库管）"
        );
        assert_eq!(panel_edges, 0, "面板边按 out 端也清掉了");
        assert_eq!(
            count_of(
                &db,
                "SELECT count() AS count FROM room_relate WHERE out = pe:⟨24381_10⟩ GROUP ALL;"
            )
            .await,
            0,
            "本库构件算在别库面板名下的边必须清掉"
        );
        assert_eq!(
            count_of(
                &db,
                "SELECT count() AS count FROM room_relate WHERE out = pe:⟨31909_1⟩ AND in = pe:⟨15715_1⟩ GROUP ALL;"
            )
            .await,
            1,
            "别库之间的边不许被 8000 的清理带走"
        );
        assert_eq!(
            count_of(
                &db,
                "SELECT count() AS count FROM room_relate WHERE out = pe:⟨31909_1⟩ AND in = pe:⟨24381_1⟩ GROUP ALL;"
            )
            .await,
            1,
            "别库构件算在本库面板名下的边不得被 8000 的整库模型清理误删"
        );

        // 核对那一步按构件端数 `room_relate`，按两端数 `room_panel_relate`。
        let checks = render_model_face_verify(8000, &["24381".into()]);
        assert!(
            checks
                .iter()
                .any(|scope| scope == "room_relate WHERE out >= pe:24381_0 AND out <= pe:24381_9999999999"),
            "核对要按构件端数 room_relate: {checks:?}"
        );
        assert!(
            checks
                .iter()
                .any(|scope| scope == "room_panel_relate WHERE out.dbnum = 8000"),
            "核对要数面板边 out 端: {checks:?}"
        );
    }

    /// GitHub #147 的读那一半：清完到重建之间，这个库的管身不该再被任何读路径读到。
    ///
    /// 清完模型水位是 0、落后于数据水位：读路由是内存、理由「模型落后」，这一档允许按根回读库
    /// （`model_read_route::allows_durable_fallback`），而进程内投影刚被清理作废——分支根回读到的就是库上的行。
    /// 管身的盒与变换按身份做键、不在任何 Ref0 区间里，管身行只要还在，指针就解得开：按根回读、房间层级树的
    /// 管身冷读、管身空间索引（周边查询「附近有哪根管」）三条路都还读得到它。
    #[tokio::test]
    async fn after_the_model_face_wipe_no_read_path_still_finds_the_tubes() {
        use crate::fast_model::model_record_reader::durable_tube_rows_of_branches;
        use crate::fast_model::spatial_tube_index;
        let db = initialized_model_face("read_paths").await;
        let branch = aios_core::RefU64::from_two_nums(24381, 20);
        let other = aios_core::RefU64::from_two_nums(31909, 1);

        let before = durable_tube_rows_of_branches(&db, &[branch, other])
            .await
            .unwrap();
        assert_eq!(before.len(), 3, "清之前：8000 两段、8001 一段");
        let index = spatial_tube_index::read_from(&db).await.unwrap();
        assert!(index.contains_key(&branch) && index.contains_key(&other));

        wipe_dbnum_model_face_on(&db, 8000).await.unwrap();

        // 清完这个库落在允许按根回读库的那一档上。
        let route = crate::data_interface::model_read_route::route(
            8000,
            crate::options::DataFace::Ingest,
            4,
            0,
            false,
        );
        assert!(!route.is_database() && route.allows_durable_fallback());

        let after = durable_tube_rows_of_branches(&db, &[branch, other])
            .await
            .unwrap();
        assert_eq!(
            after
                .iter()
                .map(|row| row.container.as_str())
                .collect::<Vec<_>>(),
            ["31909_1"],
            "8000 的管身行读不到了，8001 的照旧"
        );
        let index = spatial_tube_index::read_from(&db).await.unwrap();
        assert!(
            !index.contains_key(&branch) && index.contains_key(&other),
            "管身空间索引里不再有 8000 的分支"
        );
    }

    /// 生产的写入渲染器写出来的一段管身（`model_db_adapter::render_records`，`WriteMode::Initial`——初始化直写与
    /// 带回执的按根发布用的都是它，一律 `INSERT IGNORE`）：8000 的分支 24381/20 上从 24381/21 到 24381/22 的第 0 段，
    /// 世界盒的 x 上界由调用方给。记录号是生产的算法（身份的 SHA-256），所以同一段管身两次发布的盒是同一个键。
    fn tube_publication(max_x: f32) -> String {
        use crate::fast_model::model_memory_store::{
            ProjectedGeometry, ProjectedShape, ProjectedTube,
        };
        use e3d_io::refno::RefNo;
        use e3d_model::elmodl::GeometryId;
        let branch = RefNo::new(24381, 20);
        let geometry_id = GeometryId::ImpliedTube {
            container_refno: "24381/20".into(),
            route_ordinal: 0,
            from_refno: "24381/21".into(),
            to_refno: "24381/22".into(),
        };
        let record = ProjectedGeometry {
            record_id: crate::fast_model::e3d_mesh_store::geometry_record_id(&geometry_id, branch),
            geometry_id,
            source_refno: branch,
            dbnum: 8000,
            source_sesno: 4,
            noun: "TUBI".into(),
            mesh_id: "e3d_baked_v2_deadbeef".into(),
            world_transform: glam::DMat4::IDENTITY,
            world_bounds: [[0.0, 0.0, 0.0], [max_x, 10.0, 10.0]],
            ancestors: vec![1],
            shape: ProjectedShape::Baked,
            tube: Some(ProjectedTube {
                route_ordinal: 0,
                from: RefNo::new(24381, 21),
                to: RefNo::new(24381, 22),
                invalid: false,
            }),
        };
        crate::fast_model::model_db_adapter::render_records(
            &[record],
            crate::fast_model::model_db_adapter::WriteMode::Initial,
        )
        .expect("render tube publication")
    }

    /// 分支 24381/20 名下管身行读回来的世界盒 x 上界（顺着行上的 `aabb` 指针读，与读路径同一种读法）。
    async fn tube_box_max_x(db: &Surreal<Any>) -> Vec<f64> {
        db.query("SELECT VALUE aabb.d.maxs[0] FROM tubi_relate WHERE in = pe:⟨24381_20⟩;")
            .await
            .unwrap()
            .check()
            .unwrap()
            .take::<Vec<serde_json::Value>>(0)
            .unwrap()
            .iter()
            .map(|value| value.as_f64().expect("世界盒读得出来"))
            .collect()
    }

    /// 只有 8000 的 `pe` 与水位行的一只 `mem://` 库（已初始化，模型面是空的）。
    async fn initialized_without_model(name: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("initialized_without_model")
            .use_db(name)
            .await
            .unwrap();
        db.query(
            "CREATE pe:24381_20 SET dbnum = 8000, sesno = 4, noun = 'BRAN';\
             CREATE pe:24381_21 SET dbnum = 8000, noun = 'ELBO';\
             CREATE pe:24381_22 SET dbnum = 8000, noun = 'ELBO';\
             CREATE BRAN:24381_20 SET dbnum = 8000;\
             CREATE dbnum_watermark:8000 SET applied_sesno = 4, sesno = 4, model_sesno = 4, \
                 state_revision = 2;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        db
    }

    /// GitHub #147 修法里「管身行连同盒与变换一起删」那一半，用生产的写入渲染器走一遍：发布一段管身 → 整库模型清理
    /// → 再发布同一段（身份没变、世界盒变了）。读回来的必须是新盒。管身的盒按身份做键、写入一律 `INSERT IGNORE`：
    /// 清理只删管身行、把盒留在库里的话，第二次发布的新盒输给旧盒，管身停在清理之前的样子。
    #[tokio::test]
    async fn a_tube_republished_after_the_model_face_wipe_gets_its_new_box() {
        let db = initialized_without_model("republish").await;
        db.query(tube_publication(100.0))
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(tube_box_max_x(&db).await, [100.0]);

        wipe_dbnum_model_face_on(&db, 8000).await.unwrap();
        assert!(tube_box_max_x(&db).await.is_empty(), "清完没有管身行");

        db.query(tube_publication(777.0))
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(
            tube_box_max_x(&db).await,
            [777.0],
            "重建出来的是新盒，不是清理之前留在库里的那一条"
        );
    }

    /// 整库清库（回退重建 / 人工重新解析 / 升级 / 整库删除）也要把管身的盒与变换带走（修 GitHub #147 时查出）。
    ///
    /// 清库删 `pe` 顶点，登记成图边的管身行跟着顶点没了；管身的盒与变换按身份做键、不在任何 Ref0 区间里，只有顺着
    /// 还在的管身行才找得到——所以要赶在顶点被删之前顺着指针删。此前这一趟清完，管身行剩下普通 `INSERT` 写的那条
    /// 非边行、盒与变换 4 条全在、非边的几何边也在。「重启初始化数据」那一档不清模型面，盒与变换原样留着。
    #[tokio::test]
    async fn the_whole_library_wipe_takes_the_tubes_boxes_before_the_vertices_go() {
        for (name, disposal) in [
            ("reinit", WatermarkDisposal::ResetForReinit),
            ("drop", WatermarkDisposal::DropRow),
        ] {
            let db = initialized_model_face(name).await;
            wipe_dbnum_rows_on(&db, 8000, disposal).await.unwrap();
            assert_eq!(
                tubes_and_edges_left(&db).await,
                (0, 0, 1, 1, 2),
                "{disposal:?}：8000 的管身行、盒与变换、几何边都不该留下；8001 的一样不少"
            );
        }

        let db = initialized_model_face("restart").await;
        wipe_dbnum_rows_on(&db, 8000, WatermarkDisposal::RestartInitializationData)
            .await
            .unwrap();
        assert_eq!(
            tubes_and_edges_left(&db).await.1,
            4,
            "重启初始化数据不清模型面：管身的盒与变换归还活着的初始化管"
        );
    }

    /// 上一条的后果，用生产的写入渲染器走一遍：发布一段管身 → 整库重建的清库 → 再发布同一段（身份没变、世界盒变了，
    /// 回退重建时两版之间改过走向的管线就是这样）。读回来的必须是新盒。此前读回来的是旧盒：盒留在库里，随后的
    /// 初始化是 `INSERT IGNORE`，新盒写不进去。
    #[tokio::test]
    async fn a_tube_republished_after_a_whole_library_wipe_gets_its_new_box() {
        let db = initialized_without_model("reinit_republish").await;
        db.query(tube_publication(100.0))
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(tube_box_max_x(&db).await, [100.0]);

        wipe_dbnum_rows_on(&db, 8000, WatermarkDisposal::ResetForReinit)
            .await
            .unwrap();
        assert!(tube_box_max_x(&db).await.is_empty(), "清完没有管身行");

        db.query(tube_publication(777.0))
            .await
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(
            tube_box_max_x(&db).await,
            [777.0],
            "重建出来的是新盒，不是清库之前留在库里的那一条"
        );
    }

    /// GitHub #147 验收第 2 条：清完的核对数得到管身行与几何边。故意各留一行，核对报「不干净」并点名是哪一处；
    /// 别的库的行不算。此前核对只数字符串区间与房间两句，复合键的行在不在它都说干净。
    #[tokio::test]
    async fn the_verify_step_names_a_tube_row_or_a_geometry_edge_left_behind() {
        let db = initialized_model_face("verify").await;
        let ref0s = vec!["24381".to_string()];
        wipe_dbnum_model_face_on(&db, 8000).await.unwrap();
        verify_model_face_gone_on(&db, 8000, &ref0s)
            .await
            .expect("清完是干净的；8001 的管身行与几何边不算在 8000 头上");

        let complaint = |sql: &'static str| {
            let db = db.clone();
            let ref0s = ref0s.clone();
            async move {
                db.query(sql).await.unwrap().check().unwrap();
                format!(
                    "{:#}",
                    verify_model_face_gone_on(&db, 8000, &ref0s)
                        .await
                        .expect_err("留了行就不该说干净")
                )
            }
        };

        // 一条生产写法的管身行：落在本库 Ref0 的复合键区间里。
        let tube = complaint(
            "INSERT RELATION INTO tubi_relate [{id: tubi_relate:[pe:⟨24381_20⟩, 0], \
             in: pe:⟨24381_20⟩, out: inst_geo:tube}];",
        )
        .await;
        assert!(
            tube.contains("dbnum 8000 model face wipe incomplete")
                && tube.contains("`tubi_relate:[pe:24381_0, NONE]..=[pe:24381_9999999999, ..]`")
                && tube.contains("still has 1 rows"),
            "{tube}"
        );
        db.query("DELETE tubi_relate:[pe:⟨24381_20⟩, 0];")
            .await
            .unwrap()
            .check()
            .unwrap();

        // `dbnum` 列写着本库、id 却不在本库 Ref0 下的管身行（`pe` 圈不到的残留）：按列数得到。
        let stray = complaint(
            "INSERT RELATION INTO tubi_relate [{id: tubi_relate:[pe:⟨16189_7⟩, 0], \
             in: pe:⟨16189_7⟩, out: inst_geo:tube, dbnum: 8000}];",
        )
        .await;
        assert!(
            stray.contains("`tubi_relate WHERE dbnum = 8000` still has 1 rows"),
            "{stray}"
        );
        db.query("DELETE tubi_relate WHERE dbnum = 8000;")
            .await
            .unwrap()
            .check()
            .unwrap();

        // 一条不是图边的几何边（普通 `INSERT`）。
        let edge = complaint(
            "INSERT INTO geo_relate [{id: geo_relate:[inst_info:⟨24381_10⟩, inst_geo:⟨mesh9⟩], \
             in: inst_info:⟨24381_10⟩, out: inst_geo:⟨mesh9⟩}];",
        )
        .await;
        assert!(
            edge.contains(
                "`geo_relate:[inst_info:24381_0, NONE]..=[inst_info:24381_9999999999, ..]` still has 1 rows"
            ),
            "{edge}"
        );
    }

    /// GitHub #147：清理渲出来的复合键那一栏——每种圈法先顺着管身行上的指针删盒、删变换，再删行；几何边按
    /// `[inst_info, inst_geo]` 的区间删；核对逐处都数。整库清库（回退重建 / 删库）的三段语句不取这一栏，
    /// 与抽出之前逐字相同。
    #[test]
    fn the_model_face_wipe_renders_the_composite_keyed_edges_and_the_tubes_boxes() {
        let ref0s = ["24381".to_string(), "16189".to_string()];
        let rendered = render_model_face_wipe(7997, &ref0s);
        let tube_range =
            |ref0: &str| format!("tubi_relate:[pe:{ref0}_0, NONE]..=[pe:{ref0}_9999999999, ..]");
        let geo_range = |ref0: &str| {
            format!("geo_relate:[inst_info:{ref0}_0, NONE]..=[inst_info:{ref0}_9999999999, ..]")
        };
        let mut expected = vec![
            "DELETE (SELECT VALUE aabb FROM tubi_relate WHERE dbnum = 7997 AND aabb != NONE);"
                .to_string(),
            "DELETE (SELECT VALUE world_trans FROM tubi_relate WHERE dbnum = 7997 AND world_trans != NONE);"
                .to_string(),
            "DELETE tubi_relate WHERE dbnum = 7997;".to_string(),
        ];
        for ref0 in &ref0s {
            let range = tube_range(ref0);
            expected.push(format!(
                "DELETE (SELECT VALUE aabb FROM {range} WHERE aabb != NONE);"
            ));
            expected.push(format!(
                "DELETE (SELECT VALUE world_trans FROM {range} WHERE world_trans != NONE);"
            ));
            expected.push(format!("DELETE {range};"));
        }
        for ref0 in &ref0s {
            expected.push(format!("DELETE {};", geo_range(ref0)));
        }
        assert_eq!(rendered.composite_deletes, expected);

        let checks = render_model_face_verify(7997, &ref0s);
        for scope in [
            tube_range("24381"),
            tube_range("16189"),
            geo_range("24381"),
            geo_range("16189"),
            "tubi_relate WHERE dbnum = 7997".to_string(),
            "room_relate WHERE out >= pe:24381_0 AND out <= pe:24381_9999999999".to_string(),
            "room_relate WHERE out >= pe:16189_0 AND out <= pe:16189_9999999999".to_string(),
            "room_panel_relate WHERE in.dbnum = 7997".to_string(),
            "room_panel_relate WHERE out.dbnum = 7997".to_string(),
            "room_panel_relate:24381_0..24381_9999999999".to_string(),
            "room_panel_anchor:24381_0..24381_9999999999".to_string(),
            "room_panel_anchor WHERE dbnum = 7997 OR type::thing('pe', record::id(id)).dbnum = 7997"
                .to_string(),
            "tubi_relate:24381_0..24381_9999999999".to_string(),
            "pe_ptset:16189_0..16189_9999999999".to_string(),
        ] {
            assert!(checks.contains(&scope), "核对要数 {scope}: {checks:?}");
        }
        assert!(
            !checks.iter().any(|scope| scope.starts_with("room_relate:")
                || scope.contains("room_relate WHERE in.dbnum")),
            "room_relate 只按构件端数：面板在本库、构件在别的库的边不是本库的残留: {checks:?}"
        );
        assert_eq!(
            checks.len(),
            10 * 2 + 2 * 2 + 4,
            "十张模型面表 × 两个 Ref0（room_relate 那一张按构件端）、两张复合键边表 × 两个 Ref0、管身按列、房间 → 面板两端与面板锚点各一句"
        );

        for disposal in [
            WatermarkDisposal::DropRow,
            WatermarkDisposal::ResetForReinit,
            WatermarkDisposal::RestartInitializationData,
        ] {
            let (relations, ranges, metadata) =
                render_delete_phases(7997, &ref0s, &["BRAN".into()], disposal);
            for statement in relations.iter().chain(&ranges).chain(&metadata) {
                assert!(
                    !statement.contains("tubi_relate WHERE dbnum")
                        && !statement.contains("tubi_relate:[")
                        && !statement.contains("geo_relate:["),
                    "整库清库的三段语句不取复合键那一栏: {statement}"
                );
            }
        }
    }

    /// 残留行的 Ref0 取自 id（`inst_relate`）或 `in`（`tubi_relate`）切出来的第一段；带着表名、带着
    /// `⟨` 的写法也认，不是纯数字的一律认不出——调用方据此拒绝开工，而不是拿一段拼歪的区间去删。
    /// `inst`（直接切 `<string>id` 时 `inst_relate` 这个表名被下划线切开的第一段）就是认不出的一种。
    #[test]
    fn a_residue_ref0_is_read_off_the_record_id_prefix() {
        assert_eq!(residue_ref0("24381").as_deref(), Some("24381"));
        assert_eq!(residue_ref0("pe:24381").as_deref(), Some("24381"));
        assert_eq!(residue_ref0("pe:⟨16189").as_deref(), Some("16189"));
        for unreadable in ["NONE", "", "inst", "pe:", "pe:⟨", "abc", "24381x"] {
            assert_eq!(residue_ref0(unreadable), None, "{unreadable}");
        }
    }

    /// 模型面残留按 `dbnum` 列圈、按 Ref0 归组：两张表、两个 extent、复合键管身边都数得到，
    /// 别的库的行不混进来。
    #[tokio::test]
    async fn the_residue_groups_by_ref0_across_both_relation_tables() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("model_face_residue")
            .use_db("test")
            .await
            .unwrap();
        db.query(
            "INSERT INTO inst_relate [\
                {id: inst_relate:⟨24381_1⟩, in: pe:⟨24381_1⟩, dbnum: 7997},\
                {id: inst_relate:⟨24381_2⟩, in: pe:⟨24381_2⟩, dbnum: 7997},\
                {id: inst_relate:⟨16189_1⟩, in: pe:⟨16189_1⟩, dbnum: 7997},\
                {id: inst_relate:⟨24384_1⟩, in: pe:⟨24384_1⟩, dbnum: 8000}];\
             INSERT RELATION INTO tubi_relate [\
                {id: tubi_relate:[pe:⟨24381_9⟩, 0], in: pe:⟨24381_9⟩, out: inst_geo:tube, dbnum: 7997},\
                {id: tubi_relate:[pe:⟨24381_9⟩, 1], in: pe:⟨24381_9⟩, out: inst_geo:tube, dbnum: 7997},\
                {id: tubi_relate:[pe:⟨24384_9⟩, 0], in: pe:⟨24384_9⟩, out: inst_geo:tube, dbnum: 8000}];",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        assert_eq!(
            model_face_residue_ref0s_on(&db, 7997).await.unwrap(),
            vec![("16189".to_string(), 1), ("24381".to_string(), 4)]
        );
        assert!(
            model_face_residue_ref0s_on(&db, 7998)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// 一只 `mem://` 库：7997 的 `pe` 一行都没有，模型面却有一整套行（按需生成对基线没落的库落的那种）——
    /// 两个 extent（24381 / 16189，`refno_route` 按位解码都是 7997）下各有构件行、一条复合键管身边、几何伴生行；
    /// 旁边是 8000（Ref0 24384）自己的行，谁也不该碰。两个库的管身边各带着按身份哈希做键的盒与变换
    /// （7997 的是 [`TUBE_KEY_A`]，8000 的是 [`TUBE_KEY_Z`]）。
    async fn unbaselined_model_face(name: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("unbaselined_model_face")
            .use_db(name)
            .await
            .unwrap();
        let seed =
            "INSERT INTO inst_relate [\
                {id: inst_relate:⟨24381_100⟩, in: pe:⟨24381_100⟩, dbnum: 7997, model_sesno: 447},\
                {id: inst_relate:⟨16189_5⟩, in: pe:⟨16189_5⟩, dbnum: 7997, model_sesno: 447},\
                {id: inst_relate:⟨24384_1⟩, in: pe:⟨24384_1⟩, dbnum: 8000, model_sesno: 1139}];\
             INSERT RELATION INTO tubi_relate [\
                {id: tubi_relate:[pe:⟨24381_200⟩, 0], in: pe:⟨24381_200⟩, out: inst_geo:tube, dbnum: 7997, \
                 aabb: aabb:⟨<A>⟩, world_trans: trans:⟨<A>⟩},\
                {id: tubi_relate:[pe:⟨24384_2⟩, 0], in: pe:⟨24384_2⟩, out: inst_geo:tube, dbnum: 8000, \
                 aabb: aabb:⟨<Z>⟩, world_trans: trans:⟨<Z>⟩}];\
             CREATE aabb:⟨<A>⟩ SET d = [0, 0, 0, 1, 1, 9];\
             CREATE trans:⟨<A>⟩ SET d = [1];\
             CREATE aabb:⟨<Z>⟩ SET d = [0, 0, 0, 1, 1, 9];\
             CREATE trans:⟨<Z>⟩ SET d = [1];\
             CREATE aabb:⟨24381_100⟩ SET d = [0, 0, 0, 1, 1, 1];\
             CREATE trans:⟨24381_100⟩ SET d = [1];\
             CREATE inst_info:⟨24381_100⟩ SET dbnum = 7997;\
             CREATE pe_ptset:⟨16189_5⟩ SET points = [];\
             CREATE aabb:⟨24384_1⟩ SET d = [0, 0, 0, 1, 1, 1];"
                .replace("<A>", TUBE_KEY_A)
                .replace("<Z>", TUBE_KEY_Z);
        db.query(seed).await.unwrap().check().unwrap();
        db
    }

    /// [`unbaselined_model_face`] 里两条管身边指着的盒与变换还在几条：`(7997 的, 8000 的)`，各自齐全是 2。
    async fn unbaselined_tube_boxes_left(db: &Surreal<Any>) -> (usize, usize) {
        let own = format!(
            "SELECT count() AS count FROM aabb:⟨{TUBE_KEY_A}⟩, trans:⟨{TUBE_KEY_A}⟩ GROUP ALL;"
        );
        let other = format!(
            "SELECT count() AS count FROM aabb:⟨{TUBE_KEY_Z}⟩, trans:⟨{TUBE_KEY_Z}⟩ GROUP ALL;"
        );
        (count_of(db, &own).await, count_of(db, &other).await)
    }

    async fn count_of(db: &Surreal<Any>, sql: &str) -> usize {
        db.query(sql)
            .await
            .unwrap()
            .check()
            .unwrap()
            .take::<Vec<CountRow>>(0)
            .unwrap()
            .first()
            .map(|row| row.count)
            .unwrap_or_default()
    }

    /// 清理范围连 `pe` 圈不到的行也算上：Ref0 从残留行自己的 id 取、按位解码确认属于本库；`pe` 圈到的照旧在里面；
    /// 解到别的库的拒绝、点名；什么都没有就是空范围。
    #[tokio::test]
    async fn the_model_face_scope_includes_residue_no_pe_row_vouches_for() {
        let db = unbaselined_model_face("scope").await;
        let scope = model_face_scope_on(&db, 7997).await.unwrap();
        assert_eq!(scope.ref0s, vec!["16189".to_string(), "24381".to_string()]);
        assert_eq!(scope.residue_rows, 3, "两行 inst_relate、一条管身边");
        assert_eq!(scope.vouched_by_decoding, scope.ref0s, "pe 一个都没圈到");
        assert!(!scope.is_empty());

        // `pe` 圈到了其中一个 Ref0：它不必再靠解码认。
        db.query("CREATE pe:⟨24381_100⟩ SET dbnum = 7997, noun = 'EQUI';")
            .await
            .unwrap()
            .check()
            .unwrap();
        let scope = model_face_scope_on(&db, 7997).await.unwrap();
        assert_eq!(scope.ref0s, vec!["16189".to_string(), "24381".to_string()]);
        assert_eq!(scope.vouched_by_decoding, vec!["16189".to_string()]);

        // 一个模型行都没有的库：空范围。
        let empty = model_face_scope_on(&db, 7998).await.unwrap();
        assert!(empty.is_empty() && empty.ref0s.is_empty());

        // `dbnum` 列写着 7997、id 却在 24383（按位解码是 7999）下：拒绝、点名，范围不给。
        db.query("CREATE inst_relate:⟨24383_7⟩ SET in = pe:⟨24383_7⟩, dbnum = 7997;")
            .await
            .unwrap()
            .check()
            .unwrap();
        let error = format!(
            "{:#}",
            model_face_scope_on(&db, 7997)
                .await
                .expect_err("别的库的 Ref0 不许进范围")
        );
        assert!(
            error.contains("Ref0 24383") && error.contains("dbnum 7999"),
            "{error}"
        );
    }

    /// GitHub #146 第 3 条的模型面那一半：基线没落的库上整库模型清理此前回成功、库上一行没删（`pe` 圈不到任何
    /// Ref0）。现在连 `pe` 圈不到的一并清：两个 extent 的行、复合键管身边、几何伴生行都没了，别的库一行不动，
    /// 模型水位那半句照常复位；清完再清一遍是空操作。
    #[tokio::test]
    async fn the_unbaselined_model_face_wipe_clears_rows_no_pe_row_vouches_for() {
        let db = unbaselined_model_face("wipe").await;
        db.query(
            "CREATE dbnum_watermark:7997 SET applied_sesno = 0, model_sesno = 0, state_revision = 4;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        // 只认 `pe` 的那一份（`Database` 路由用的）在这种库上圈不到任何 Ref0：构件行一行也删不掉——这就是此前
        // 「回成功、没删」的样子。管身行不靠 Ref0：#147 之后两个入口都按 `dbnum` 列删它（连同盒与变换），
        // 所以这一份现在删得到那一条，剩下的是两行 `inst_relate`。
        assert_eq!(unbaselined_tube_boxes_left(&db).await, (2, 2));
        let by_pe_only = wipe_dbnum_model_face_on(&db, 7997).await.unwrap();
        assert!(by_pe_only.ref0s.is_empty());
        assert_eq!(model_face_residue_rows_on(&db, 7997).await.unwrap(), 2);
        assert_eq!(
            unbaselined_tube_boxes_left(&db).await,
            (0, 2),
            "管身行带着它的盒与变换一起走；8000 的不动"
        );

        let result = wipe_unbaselined_model_face_on(&db, 7997).await.unwrap();
        assert_eq!(result.ref0s, vec!["16189".to_string(), "24381".to_string()]);
        assert!(result.range_statements > 0);
        assert_eq!(model_face_residue_rows_on(&db, 7997).await.unwrap(), 0);
        for (label, sql) in [
            (
                "aabb",
                "SELECT count() AS count FROM aabb:⟨24381_100⟩ GROUP ALL;",
            ),
            (
                "trans",
                "SELECT count() AS count FROM trans:⟨24381_100⟩ GROUP ALL;",
            ),
            (
                "inst_info",
                "SELECT count() AS count FROM inst_info:⟨24381_100⟩ GROUP ALL;",
            ),
            (
                "pe_ptset",
                "SELECT count() AS count FROM pe_ptset:⟨16189_5⟩ GROUP ALL;",
            ),
        ] {
            assert_eq!(count_of(&db, sql).await, 0, "{label} 的本库残留要清掉");
        }
        assert_eq!(
            model_face_residue_rows_on(&db, 8000).await.unwrap(),
            2,
            "别的库一行不动"
        );
        assert_eq!(
            count_of(
                &db,
                "SELECT count() AS count FROM aabb:⟨24384_1⟩ GROUP ALL;"
            )
            .await,
            1
        );
        assert_eq!(
            count_of(
                &db,
                "SELECT count() AS count FROM dbnum_watermark:7997 WHERE state_revision = 6 GROUP ALL;"
            )
            .await,
            1,
            "模型水位那半句照常发出去：上面两趟各让 state_revision 加一（4 → 6）"
        );

        let again = wipe_unbaselined_model_face_on(&db, 7997).await.unwrap();
        assert!(again.ref0s.is_empty(), "已经干净：没有可圈的 Ref0");
    }

    /// GitHub #146 第 3 条的数据面那一半：整库删除的范围取自 `pe`，`pe` 从来没圈到过的模型行它够不着，此前回成功、
    /// 那些行原样留着。现在 `pe` 删光之后补一刀：残留清掉、回报清了几行；水位行已经删了，不因为这一刀又长出来；
    /// 没有残留就不动库。
    #[tokio::test]
    async fn the_fast_delete_follow_up_clears_model_rows_the_pe_ranges_never_reached() {
        let db = unbaselined_model_face("delete").await;
        // 这个库还有一截半截基线：一个 extent 下有 `pe`、它名下也有模型行——这部分整库删除自己删得掉。
        db.query(
            "CREATE pe:⟨24381_100⟩ SET dbnum = 7997, noun = 'EQUI';\
             CREATE EQUI:⟨24381_100⟩ SET dbnum = 7997;\
             CREATE dbnum_watermark:7997 SET applied_sesno = 0, model_sesno = 0, state_revision = 4;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        let deleted = wipe_dbnum_rows_on(&db, 7997, WatermarkDisposal::DropRow)
            .await
            .unwrap();
        assert_eq!(deleted.pe_rows, 1);
        assert_eq!(deleted.ref0s, vec!["24381".to_string()]);
        assert_eq!(deleted.model_residue_rows, 0, "这一格由整库删除的入口填");
        assert_eq!(
            model_face_residue_rows_on(&db, 7997).await.unwrap(),
            1,
            "pe 圈到的那个 extent 清了，24381 下的复合键管身边也清了（整库清库先按 dbnum 列删管身行，连同盒与变换）；\
             16189 下的构件行还在"
        );
        assert_eq!(unbaselined_tube_boxes_left(&db).await, (0, 2));
        assert_eq!(
            count_of(
                &db,
                "SELECT count() AS count FROM dbnum_watermark:7997 GROUP ALL;"
            )
            .await,
            0,
            "整库删除连水位行一起删"
        );

        assert_eq!(
            wipe_model_residue_after_delete_on(&db, 7997).await.unwrap(),
            1
        );
        assert_eq!(model_face_residue_rows_on(&db, 7997).await.unwrap(), 0);
        assert_eq!(
            unbaselined_tube_boxes_left(&db).await,
            (0, 2),
            "8000 的管身边与它的盒、变换自始至终不动"
        );
        assert_eq!(
            count_of(
                &db,
                "SELECT count() AS count FROM pe_ptset:⟨16189_5⟩ GROUP ALL;"
            )
            .await,
            0
        );
        assert_eq!(
            count_of(
                &db,
                "SELECT count() AS count FROM dbnum_watermark:7997 GROUP ALL;"
            )
            .await,
            0,
            "模型水位那半句是 UPDATE：水位行已经删了，不因为它又长出来"
        );
        assert_eq!(
            model_face_residue_rows_on(&db, 8000).await.unwrap(),
            2,
            "别的库一行不动"
        );
        assert_eq!(
            wipe_model_residue_after_delete_on(&db, 7997).await.unwrap(),
            0,
            "没有残留：不动库"
        );

        // 入口真的接上了这一刀，而且排在删 `pe` 之后、作废进程内记忆之前。
        let entry = include_str!("fast_delete.rs")
            .split_once("pub async fn delete_dbnum_fast(")
            .expect("delete_dbnum_fast")
            .1
            .split_once("pub(crate) async fn wipe_dbnum_for_reinit(")
            .expect("之后是 wipe_dbnum_for_reinit")
            .0;
        let wipe = entry
            .find("wipe_dbnum_rows(dbnum, WatermarkDisposal::DropRow)")
            .expect("删 pe 圈到的");
        let follow_up = entry
            .find("result.model_residue_rows = wipe_model_residue_after_delete_on(&SUL_DB, dbnum).await?;")
            .expect("补一刀");
        let forget = entry
            .find("projection_removal::clear_dbnum(dbnum,")
            .expect("作废进程内记忆");
        assert!(wipe < follow_up && follow_up < forget, "{entry}");
    }

    /// 整库模型清理在库上动不动看路由：`Database` 清权威面；基线没落（摄入形态、外部持久层）清残留；内存路由的
    /// 其余几档与读透、以及内嵌 kv-mem 一律不动库。
    #[test]
    fn only_an_unbaselined_library_on_the_external_store_has_residue_to_wipe() {
        use crate::data_interface::model_read_route::route;
        use crate::options::DataFace;
        let unbaselined = route(7997, DataFace::Ingest, 0, 0, false);
        assert!(holds_unbaselined_model_rows(&unbaselined, true));
        assert!(
            !holds_unbaselined_model_rows(&unbaselined, false),
            "内嵌 kv-mem：按需生成不经写后台，没有这种行"
        );
        for other in [
            route(7997, DataFace::Ingest, 285, 285, false), // Database
            route(7997, DataFace::Ingest, 285, 284, false), // 模型落后：库里是已收尾任务落过的旧快照
            route(7997, DataFace::Ingest, 285, 285, true),  // 任务在飞
            route(7997, DataFace::Ingest, 285, 300, false), // 水位倒挂
            route(7997, DataFace::ReadThrough, 0, 0, false), // 读透
        ] {
            assert!(!holds_unbaselined_model_rows(&other, true), "{other:?}");
        }
        assert_eq!(ModelFaceDatabase::ModelFace.as_str(), "model_face");
        assert_eq!(ModelFaceDatabase::Residue.as_str(), "residue");
        assert_eq!(ModelFaceDatabase::Untouched.as_str(), "untouched");
    }

    #[test]
    fn catalogue_dbnums_are_the_union_of_state_and_mdb() {
        assert_eq!(
            union_catalogue_dbnums([7002, 5052, 0], [7002, 8001]),
            vec![5052, 7002, 8001]
        );
        assert!(union_catalogue_dbnums([0], std::iter::empty()).is_empty());
    }

    /// 目录库清理解析行，不碰模型面、水位和交付台账。
    #[test]
    fn the_catalogue_wipe_only_renders_parse_rows() {
        let (relations, ranges) =
            render_catalogue_parse_wipe(&["5052".into()], &["SCOM".into(), "ATT_UDA".into()]);
        let sql = relations
            .iter()
            .chain(&ranges)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(sql.contains("DELETE pe_owner:[pe:5052_0, NONE]..=[pe:5052_9999999999, ..];"));
        assert!(sql.contains("DELETE SCOM:5052_0..5052_9999999999;"));
        assert_eq!(sql.matches("DELETE ATT_UDA:").count(), 1, "{sql}");
        assert!(sql.contains("DELETE ref_rev:5052_0..5052_9999999999;"));
        assert!(
            sql.ends_with("DELETE pe:5052_0..5052_9999999999;")
                || sql.contains("DELETE pe:5052_0..5052_9999999999;")
        );
        for forbidden in [
            "inst_relate",
            "room_relate",
            "datacenter",
            "dbnum_watermark",
            "cata_dependency_state",
        ] {
            assert!(
                !sql.contains(forbidden),
                "{forbidden} 不该出现在目录解析清理里: {sql}"
            );
        }
    }

    #[test]
    fn aabb_mesh_deletes_skip_shared_unit_keys_and_illegal_keys() {
        let sql = render_aabb_mesh_delete(&[
            "aa".into(),
            "1".into(),
            "2".into(),
            "3".into(),
            "../x".into(),
        ]);
        assert_eq!(sql, "DELETE aabb:⟨aa⟩;");
    }

    /// 升级清库先收网格键，再删行，最后删几何。收键若排到删行之后，哈希几何就再也对不上。生成锁排在
    /// 最前由行为测试钉（`projection_removal_contract`）；这几步要全局 `SUL_DB` 和盘上的 `.mesh`，只能按源码
    /// 先后钉。
    #[test]
    fn the_upgrade_wipe_collects_mesh_keys_before_the_rows_and_purges_after() {
        let body = include_str!("fast_delete.rs")
            .split_once("pub async fn wipe_dbnum_for_upgrade(")
            .expect("upgrade wipe")
            .1
            .split_once("pub async fn wipe_shared_parse_rows_for_upgrade(")
            .expect("shared wipe follows")
            .0;
        let collect = body
            .find("mesh_purge::dbnum_mesh_ids_on(db, dbnum)")
            .expect("收键");
        let wipe = body.find("wipe_dbnum_rows_on(").expect("删行");
        let purge = body.find("mesh_purge::purge_geometry(").expect("删几何");
        let aabb = body.find("delete_aabb_mesh_rows(").expect("删哈希盒");
        assert!(
            collect < wipe && wipe < purge && purge < aabb,
            "顺序必须是 收键 → 删行 → 删 inst_geo/.mesh → 删哈希 aabb: {body}"
        );
        assert!(
            body.contains("purge_geometry(db, keys.clone(), true)"),
            "升级清库必须删库上的 inst_geo，不能按读路由跳过: {body}"
        );
        assert!(
            !body.contains("route.is_database()"),
            "升级当时读路由经常是内存，按它跳过就收不到即将删掉的网格键: {body}"
        );
        assert!(
            body.contains("is_shared_unit_key")
                || include_str!("fast_delete.rs").contains("is_shared_unit_key"),
            "单位几何必须跳过"
        );
    }

    /// 共享清理在写库锁内做完，再作废目录 memo。memo 若先作废，并发任务会按空记忆把旧行当成没写过。
    #[test]
    fn the_shared_wipe_forgets_the_catalogue_memo_after_the_rows() {
        let body = include_str!("fast_delete.rs")
            .split_once("pub async fn wipe_shared_parse_rows_for_upgrade(")
            .expect("shared wipe")
            .1
            .split_once("pub(crate) async fn wipe_shared_parse_rows_on(")
            .expect("library half follows")
            .0;
        let rows = body.find("wipe_shared_parse_rows_on(").expect("清行");
        let forget = body
            .find("forget_persisted_catalogue_rows(")
            .expect("作废 memo");
        assert!(rows < forget, "先清行再作废 memo: {body}");
        assert!(body.contains("ForgetScope::Everything"), "{body}");
        assert!(body.contains("require_no_event_on"), "{body}");
        assert!(body.contains("DATA_COMMIT_SERIAL"), "{body}");
        assert!(body.contains("DBNUM_STATE_WRITE_GATE"), "{body}");
    }

    /// 目录库解析行、依赖状态和 parse_error 清掉；设计库、水位、交付台账留下。
    #[tokio::test]
    async fn wiping_shared_parse_rows_on_mem_zeroes_catalogue_rows_and_keeps_delivery_ledgers() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("shared_parse").use_db("test").await.unwrap();
        db.query(
            "CREATE pe:5052_10 SET dbnum = 5052, noun = 'SCOM';\
             CREATE pe:5052_11 SET dbnum = 5052, noun = 'SCOM';\
             RELATE pe:5052_10->pe_owner:[pe:5052_10, 0]->pe:5052_11;\
             CREATE SCOM:5052_10 SET dbnum = 5052, sesno = 3;\
             CREATE ATT_UDA:5052_10 SET dbnum = 5052, sesno = 3;\
             CREATE ref_rev:5052_10 SET dbnum = 5052;\
             CREATE cata_dependency_state:5052 SET dbnum = 5052, sesno = 9, rows = 2;\
             CREATE cata_dependency_state:7002 SET dbnum = 7002, sesno = 1, rows = 0;\
             CREATE parse_error:sample SET kind = 'element', target = '5052/10';\
             CREATE dbnum_watermark:5052 SET applied_sesno = 9, sesno = 9;\
             CREATE datacenter_version:keep SET mark = 'stay';\
             CREATE datacenter_delete:keep SET mark = 'stay';\
             CREATE pe:24381_1 SET dbnum = 7997, noun = 'EQUI';\
             CREATE ATT_UDA:24381_1 SET dbnum = 7997;\
             CREATE EQUI:24381_1 SET dbnum = 7997;\
             CREATE cata_dependency_state:7003 SET dbnum = 7003, sesno = 2, rows = 1;\
             CREATE pe:7003_1 SET dbnum = 7003, noun = 'SCOM';",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        let report = wipe_shared_parse_rows_on(&db, &[7002, 5052, 5052])
            .await
            .unwrap();
        assert_eq!(report.catalogues, 2);
        assert_eq!(report.rows, 2, "只数被清目录库的 pe 行");

        let mut response = db
            .query(
                "SELECT count() AS count FROM pe WHERE dbnum = 5052 GROUP ALL;\
                 SELECT count() AS count FROM SCOM:5052_0..5052_9999999999 GROUP ALL;\
                 SELECT count() AS count FROM ATT_UDA:5052_0..5052_9999999999 GROUP ALL;\
                 SELECT count() AS count FROM ref_rev:5052_0..5052_9999999999 GROUP ALL;\
                 SELECT count() AS count FROM cata_dependency_state:5052 GROUP ALL;\
                 SELECT count() AS count FROM cata_dependency_state:7002 GROUP ALL;\
                 SELECT count() AS count FROM parse_error GROUP ALL;\
                 SELECT count() AS count FROM dbnum_watermark:5052 GROUP ALL;\
                 SELECT count() AS count FROM datacenter_version:keep GROUP ALL;\
                 SELECT count() AS count FROM datacenter_delete:keep GROUP ALL;\
                 SELECT count() AS count FROM pe WHERE dbnum = 7997 GROUP ALL;\
                 SELECT count() AS count FROM ATT_UDA:24381_0..24381_9999999999 GROUP ALL;\
                 SELECT count() AS count FROM cata_dependency_state:7003 GROUP ALL;\
                 SELECT count() AS count FROM pe WHERE dbnum = 7003 GROUP ALL;\
                 SELECT count() AS count FROM pe_owner:[pe:5052_0, NONE]..=[pe:5052_9999999999, ..] GROUP ALL;",
            )
            .await
            .unwrap()
            .check()
            .unwrap();
        for index in 0..7 {
            let count = response
                .take::<Vec<CountRow>>(index)
                .unwrap()
                .first()
                .map(|row| row.count)
                .unwrap_or_default();
            assert_eq!(count, 0, "查询 {index} 应该被清掉");
        }
        for (index, label) in [
            (7, "目录库水位"),
            (8, "datacenter_version"),
            (9, "datacenter_delete"),
            (10, "设计库 pe"),
            (11, "设计库 ATT_UDA"),
            (12, "未点名的目录状态"),
            (13, "未点名的目录 pe"),
        ] {
            let count = response
                .take::<Vec<CountRow>>(index)
                .unwrap()
                .first()
                .map(|row| row.count)
                .unwrap_or_default();
            assert!(count >= 1, "{label} 不该被共享清理删掉，剩下 {count}");
        }
        let owners = response
            .take::<Vec<CountRow>>(14)
            .unwrap()
            .first()
            .map(|row| row.count)
            .unwrap_or_default();
        assert_eq!(owners, 0, "目录库的 pe_owner 区间必须清空");
    }

    /// `wipe_dbnum_for_reinit_on` 只清给它的那个库：两个库同一 dbnum 各有行，清 `a`，`b` 一行不少。
    /// 清库会整份作废进程级目录记忆，拿着 memo 单测那把锁跑；锁留在同步栈上，不跨 `.await`。
    #[test]
    fn wiping_for_reinit_on_one_database_leaves_the_other_alone() {
        use crate::data_interface::dbnum_initialize::{
            baseline_counts_on, two_databases_sharing_a_dbnum,
        };
        let _memo = crate::data_interface::cata_dependency::memo_test_guard();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let (a, b) = two_databases_sharing_a_dbnum(7963, 24363).await;

                let report = wipe_dbnum_for_reinit_on(&a, 7963).await.unwrap();

                assert_eq!(report.pe_rows, 3);
                assert_eq!(baseline_counts_on(&a, 7963).await.unwrap(), (0, 0));
                assert_eq!(
                    baseline_counts_on(&b, 7963).await.unwrap(),
                    (5, 2),
                    "另一个库一行不动"
                );
            });
    }

    /// 跨库的房间边，**生产的写法**（`room_model::render_room_edge_row` / `render_room_panel_relate_write`：
    /// `INSERT RELATION`；`room_relate` 的 id 是 `{面板}_{构件}`、`in` 是面板、`out` 是构件，`room_panel_relate` 的 id 是
    /// `{房间}_{面板}`、`in` 是房间）。房间面板在 7997（Ref0 24381），8000（Ref0 24384）也有一块：
    /// - 8000 的两个构件算在 7997 的面板名下；
    /// - 7997 自己的一个构件，一条算在本库面板名下、一条算在 8000 的面板名下；
    /// - 面板与构件都在 8000 的一条；
    /// - `room_panel_relate`：7997 的房间 → 7997 的面板，8000 的房间 → 8000 的面板。
    async fn seed_cross_library_room_edges(db: &Surreal<Any>) {
        db.query(
            "INSERT RELATION INTO room_relate [\
                {id: room_relate:24381_10_24384_500, in: pe:⟨24381_10⟩, out: pe:⟨24384_500⟩, \
                 room_num: 'R101', inside_count: 8, center_dist: 1.5},\
                {id: room_relate:24381_11_24384_501, in: pe:⟨24381_11⟩, out: pe:⟨24384_501⟩, \
                 room_num: 'R102', inside_count: 8, center_dist: 2.5},\
                {id: room_relate:24381_10_24381_100, in: pe:⟨24381_10⟩, out: pe:⟨24381_100⟩, \
                 room_num: 'R101', inside_count: 8, center_dist: 3.5},\
                {id: room_relate:24384_7_24381_100, in: pe:⟨24384_7⟩, out: pe:⟨24381_100⟩, \
                 room_num: 'R201', inside_count: 2, center_dist: 4.5},\
                {id: room_relate:24384_7_24384_502, in: pe:⟨24384_7⟩, out: pe:⟨24384_502⟩, \
                 room_num: 'R201', inside_count: 8, center_dist: 5.5}];\
             INSERT RELATION INTO room_panel_relate [\
                {id: room_panel_relate:24381_1_24381_10, in: pe:⟨24381_1⟩, out: pe:⟨24381_10⟩, room_num: 'R101'},\
                {id: room_panel_relate:24384_1_24384_7, in: pe:⟨24384_1⟩, out: pe:⟨24384_7⟩, room_num: 'R201'}];",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
    }

    /// 带着 [`seed_cross_library_room_edges`] 那几条边的一只 `mem://` 库：8000 已初始化（`pe` 都在）。`initialized`
    /// 时 7997 也已初始化——有 `pe`、有水位、有一行构件行；否则 7997 的 `pe` 一行都没有，只有按需生成落下的那一行
    /// 构件行（2026-11-22 实测丢房间归属时 7997 就是这个样子）。
    async fn cross_library_rooms(name: &str, initialized: bool) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("cross_library_rooms").use_db(name).await.unwrap();
        let mut seed = String::from(
            "CREATE pe:24384_1 SET dbnum = 8000, noun = 'FRMW';\
             CREATE pe:24384_7 SET dbnum = 8000, noun = 'PANE';\
             CREATE pe:24384_500 SET dbnum = 8000, noun = 'EQUI';\
             CREATE pe:24384_501 SET dbnum = 8000, noun = 'EQUI';\
             CREATE pe:24384_502 SET dbnum = 8000, noun = 'EQUI';\
             INSERT INTO inst_relate [{id: inst_relate:⟨24381_100⟩, in: pe:⟨24381_100⟩, dbnum: 7997}];",
        );
        if initialized {
            seed.push_str(
                "CREATE pe:24381_1 SET dbnum = 7997, noun = 'FRMW';\
                 CREATE pe:24381_10 SET dbnum = 7997, noun = 'PANE';\
                 CREATE pe:24381_11 SET dbnum = 7997, noun = 'PANE';\
                 CREATE pe:24381_100 SET dbnum = 7997, noun = 'EQUI';\
                 CREATE dbnum_watermark:7997 SET applied_sesno = 4, sesno = 4, model_sesno = 4, \
                     state_revision = 2;",
            );
        }
        db.query(seed).await.unwrap().check().unwrap();
        seed_cross_library_room_edges(&db).await;
        db
    }

    /// 一张房间边表里还在的行的 id（不带表名），排好序。
    async fn room_edge_ids(db: &Surreal<Any>, table: &str) -> Vec<String> {
        let mut ids = db
            .query(format!("SELECT VALUE <string>record::id(id) FROM {table};"))
            .await
            .unwrap()
            .check()
            .unwrap()
            .take::<Vec<String>>(0)
            .unwrap();
        ids.sort();
        ids
    }

    /// 清完 7997 的模型面之后该剩下的 `room_relate`：8000 的构件的三条，其中两条算在 7997 的面板名下。
    const MEMBERS_OF_OTHER_LIBRARIES: [&str; 3] = [
        "24381_10_24384_500",
        "24381_11_24384_501",
        "24384_7_24384_502",
    ];

    /// 2026-11-22 实测的房间归属丢失：7330、1112 初始化完有 7,365 条房间归属边（它们的构件算在 7997 的面板名下），
    /// 在 7997 的一个节点上按需生成过、再初始化 7997，总数是 59,314 条——全是 7997 自己的构件的，那 7,365 条一条
    /// 不剩（完整的是 66,679 条）。当时初始化入口清按需生成的残留，`room_relate` 按 id 的 Ref0 区间与 `in.dbnum` 删，
    /// 两句圈到的都是**面板**在本库的边；而随后的初始化只重算本库自己的构件（ADR-073 D1：边由构件所在的库逐根按
    /// 构件先删后写），别的库的构件的边删了没人补。
    ///
    /// 改成按构件端清之后：别的库的构件算在本库面板名下的边一条不动；本库构件的边不管面板在哪个库都清掉（此前
    /// 面板在别的库的那一条反而清不到）。`room_panel_relate` 的房间与面板同库，照旧清本库的。
    #[tokio::test]
    async fn the_entry_clear_keeps_other_libraries_members_under_this_librarys_panels() {
        let db = cross_library_rooms("entry_clear", false).await;

        let cleared =
            crate::data_interface::dbnum_initialize::clear_model_face_before_initial_on(&db, 7997)
                .await
                .unwrap();

        assert_eq!(cleared, 1, "按需生成落下的那一行构件行");
        assert_eq!(
            room_edge_ids(&db, "room_relate").await,
            MEMBERS_OF_OTHER_LIBRARIES,
            "8000 的构件的房间归属一条不少；7997 自己那个构件的两条清掉"
        );
        assert_eq!(
            room_edge_ids(&db, "room_panel_relate").await,
            ["24384_1_24384_7"],
            "7997 的房间 → 面板清掉，8000 的不动"
        );
    }

    /// 同一件事在「清理模型（整库）」上：库已初始化、`pe` 都在（此前 `in.dbnum` 那一句因此也点得到面板）。清完 `pe`
    /// 不动，别的库的构件的房间归属不动。
    #[tokio::test]
    async fn the_model_face_wipe_keeps_other_libraries_members_under_this_librarys_panels() {
        let db = cross_library_rooms("model_wipe", true).await;

        let result = wipe_dbnum_model_face_on(&db, 7997).await.unwrap();

        assert_eq!(result.ref0s, vec!["24381".to_string()]);
        assert_eq!(
            room_edge_ids(&db, "room_relate").await,
            MEMBERS_OF_OTHER_LIBRARIES
        );
        assert_eq!(
            room_edge_ids(&db, "room_panel_relate").await,
            ["24384_1_24384_7"]
        );
        assert_eq!(
            count_of(
                &db,
                "SELECT count() AS count FROM pe WHERE dbnum = 7997 GROUP ALL;"
            )
            .await,
            4,
            "整库模型清理不碰 pe"
        );
        assert_eq!(model_face_residue_rows_on(&db, 7997).await.unwrap(), 0);
    }

    /// 清完的核对与删的那一句同一把尺子：别的库的构件算在本库面板名下的边不算本库的残留；本库构件的边留下
    /// 一条就点名，面板在别的库的也算。Ref0 按整段比——`2438`、`243810` 不是 `24381`。
    #[tokio::test]
    async fn the_verify_step_counts_room_edges_by_their_member_end() {
        let db = cross_library_rooms("verify_rooms", true).await;
        let ref0s = vec!["24381".to_string()];
        db.query(
            "DELETE inst_relate:⟨24381_100⟩;\
             DELETE room_panel_relate:24381_1_24381_10;\
             INSERT RELATION INTO room_relate [\
                {id: room_relate:24384_7_2438_9, in: pe:⟨24384_7⟩, out: pe:⟨2438_9⟩, room_num: 'R201'},\
                {id: room_relate:24384_7_243810_9, in: pe:⟨24384_7⟩, out: pe:⟨243810_9⟩, room_num: 'R201'}];",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        let complaint = format!(
            "{:#}",
            verify_model_face_gone_on(&db, 7997, &ref0s)
                .await
                .expect_err("7997 自己的构件还有两条房间归属")
        );
        assert!(
            complaint.contains(
                "`room_relate WHERE out >= pe:24381_0 AND out <= pe:24381_9999999999` still has 2 rows"
            ),
            "{complaint}"
        );

        db.query("DELETE room_relate:24381_10_24381_100; DELETE room_relate:24384_7_24381_100;")
            .await
            .unwrap()
            .check()
            .unwrap();
        verify_model_face_gone_on(&db, 7997, &ref0s)
            .await
            .expect("剩下的都是别的库的构件的边，其中两条算在 7997 的面板名下：不算 7997 的残留");
        assert_eq!(room_edge_ids(&db, "room_relate").await.len(), 5);
    }

    /// 跨库 `room_panel_anchor` 种子：
    /// - 库 A（7997，Ref0 24381）：一条带 `dbnum = 7997`（新格式）、一条无 `dbnum` 列（历史行，靠 `pe` 或 Ref0 区间识别）；
    /// - 库 B（8000，Ref0 24384）：一条带 `dbnum = 8000`（新格式）、一条无 `dbnum` 列（历史行，`pe` 在 8000）。
    async fn seed_two_library_room_panel_anchors(db: &Surreal<Any>, with_7997_pe: bool) {
        let mut sql = String::from(
            "CREATE pe:24384_7 SET dbnum = 8000, noun = 'PANE';\
             CREATE pe:24384_8 SET dbnum = 8000, noun = 'PANE';\
             UPSERT room_panel_anchor:⟨24381_10⟩ SET dbnum = 7997, panel_refno = '24381_10', \
                 room_refno = '24381_1', room_num = 'R101', room_code = '1RX-R101', generation = 'g1';\
             UPSERT room_panel_anchor:⟨24381_11⟩ SET panel_refno = '24381_11', \
                 room_refno = '24381_1', room_num = 'R101', room_code = '1RX-R101', generation = 'g1';\
             UPSERT room_panel_anchor:⟨24384_7⟩ SET dbnum = 8000, panel_refno = '24384_7', \
                 room_refno = '24384_1', room_num = 'R201', room_code = '2RX-R201', generation = 'g1';\
             UPSERT room_panel_anchor:⟨24384_8⟩ SET panel_refno = '24384_8', \
                 room_refno = '24384_1', room_num = 'R201', room_code = '2RX-R201', generation = 'g1';",
        );
        if with_7997_pe {
            sql.push_str(
                "CREATE pe:24381_10 SET dbnum = 7997, noun = 'PANE';\
                 CREATE pe:24381_11 SET dbnum = 7997, noun = 'PANE';\
                 CREATE dbnum_watermark:7997 SET applied_sesno = 4, sesno = 4, model_sesno = 4, state_revision = 1;",
            );
        }
        db.query(sql).await.unwrap().check().unwrap();
    }

    /// 整库模型面清理（已初始化、初始化入口清残留、未建基线清理）与核对：清库 A（7997）时
    /// 同步清掉库 A 的 `room_panel_anchor`（含带 `dbnum` 与历史无列行），且完整保留库 B（8000）的锚点。
    #[tokio::test]
    async fn model_face_wipes_clear_own_room_panel_anchors_and_keep_other_libraries() {
        // 1. 已初始化库的整库模型面清理
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("anchor_wipe").use_db("model_face").await.unwrap();
        seed_two_library_room_panel_anchors(&db, true).await;
        // 另加一条未落在 `pe` Ref0 里的本库新锚点（另一 extent Ref0 16189，dbnum 仍为 7997）
        db.query(
            "UPSERT room_panel_anchor:⟨16189_5⟩ SET dbnum = 7997, panel_refno = '16189_5', \
             room_refno = '16189_1', room_num = 'R109', room_code = '1RX-R109', generation = 'g1';",
        )
        .await
        .unwrap()
        .check()
        .unwrap();

        wipe_dbnum_model_face_on(&db, 7997).await.unwrap();
        assert_eq!(
            room_edge_ids(&db, "room_panel_anchor").await,
            vec!["24384_7".to_string(), "24384_8".to_string()],
            "清理 7997 模型面后应删光 7997 的全部锚点（含另一 extent），8000 的锚点一条不少"
        );

        // 核对步骤：只剩 8000 锚点时通过；若 7997 留下一条锚点（不论按 Ref0 还是按 dbnum）必须报错
        verify_model_face_gone_on(&db, 7997, &["24381".to_string()])
            .await
            .expect("8000 的锚点不算 7997 的残留");
        db.query(
            "UPSERT room_panel_anchor:⟨16189_9⟩ SET dbnum = 7997, panel_refno = '16189_9', generation = 'g1';",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        let err = format!(
            "{:#}",
            verify_model_face_gone_on(&db, 7997, &["24381".to_string()])
                .await
                .expect_err("7997 留有 room_panel_anchor 必须被 verify 拦截")
        );
        assert!(err.contains("room_panel_anchor"), "{err}");

        // 2. 初始化入口清残留（7997 无 pe，仅有按需生成的 inst_relate 与两库锚点）
        let db_entry = surrealdb::engine::any::connect("mem://").await.unwrap();
        db_entry
            .use_ns("anchor_wipe")
            .use_db("entry_clear")
            .await
            .unwrap();
        seed_two_library_room_panel_anchors(&db_entry, false).await;
        db_entry
            .query("INSERT INTO inst_relate [{id: inst_relate:⟨24381_100⟩, in: pe:⟨24381_100⟩, dbnum: 7997}];")
            .await
            .unwrap()
            .check()
            .unwrap();
        crate::data_interface::dbnum_initialize::clear_model_face_before_initial_on(&db_entry, 7997)
            .await
            .unwrap();
        assert_eq!(
            room_edge_ids(&db_entry, "room_panel_anchor").await,
            vec!["24384_7".to_string(), "24384_8".to_string()],
            "初始化入口清残留应删光 7997 锚点、完整保留 8000 锚点"
        );

        // 3. 未建基线库的显式整库模型面清理（7997 无 pe 也无 inst_relate，只有带 dbnum 的锚点）
        let db_unbaselined = surrealdb::engine::any::connect("mem://").await.unwrap();
        db_unbaselined
            .use_ns("anchor_wipe")
            .use_db("unbaselined")
            .await
            .unwrap();
        db_unbaselined
            .query(
                "UPSERT room_panel_anchor:⟨24381_10⟩ SET dbnum = 7997, panel_refno = '24381_10', generation = 'g1';\
                 UPSERT room_panel_anchor:⟨24384_7⟩ SET dbnum = 8000, panel_refno = '24384_7', generation = 'g1';",
            )
            .await
            .unwrap()
            .check()
            .unwrap();
        wipe_unbaselined_model_face_on(&db_unbaselined, 7997)
            .await
            .unwrap();
        assert_eq!(
            room_edge_ids(&db_unbaselined, "room_panel_anchor").await,
            vec!["24384_7".to_string()],
            "无 pe / 无 inst_relate 的未建基线清理仍按 dbnum 清掉 7997 锚点，保留 8000 锚点"
        );
    }

    /// 回退（`ApplyWindow` / `ModelOnly` / `RoomOnly` / `Reinitialize`）与整库清库（`DropRow` /
    /// `ResetForReinit` / `RestartInitializationData`）：清理库 A（7997）时同步清掉库 A 的
    /// `room_panel_anchor`（含带 `dbnum` 与历史无列行），完整保留库 B（8000）的锚点；
    /// `RestartInitializationData` 不动模型面，两库锚点都保留。
    #[tokio::test]
    async fn rollback_and_whole_library_wipes_clear_own_room_panel_anchors_and_keep_other_libraries()
    {
        for (name, intent) in [
            ("apply_window", WriteIntent::ApplyWindow),
            ("model_only", WriteIntent::ModelOnly),
            ("room_only", WriteIntent::RoomOnly),
            ("reinitialize", WriteIntent::Reinitialize),
        ] {
            let db = surrealdb::engine::any::connect("mem://").await.unwrap();
            db.use_ns("anchor_rollback").use_db(name).await.unwrap();
            seed_two_library_room_panel_anchors(&db, true).await;
            // 另加一条未建 pe 行的 7997 新锚点，证明仅凭 dbnum 列也能清掉
            db.query(
                "UPSERT room_panel_anchor:⟨16189_5⟩ SET dbnum = 7997, panel_refno = '16189_5', generation = 'g1';",
            )
            .await
            .unwrap()
            .check()
            .unwrap();

            rollback_to_watermark_on(&db, 7997, 2, intent)
                .await
                .unwrap();
            assert_eq!(
                room_edge_ids(&db, "room_panel_anchor").await,
                vec!["24384_7".to_string(), "24384_8".to_string()],
                "intent={intent:?} 回退 7997 必须清掉 7997 全部锚点并完整保留 8000 锚点"
            );
        }

        // 整库删除 DropRow：即使 7997 已无 pe 行，仍按 dbnum 清掉 7997 锚点，保留 8000 锚点
        let db_drop_empty_pe = surrealdb::engine::any::connect("mem://").await.unwrap();
        db_drop_empty_pe
            .use_ns("anchor_wipe_rows")
            .use_db("drop_empty_pe")
            .await
            .unwrap();
        db_drop_empty_pe
            .query(
                "UPSERT room_panel_anchor:⟨24381_10⟩ SET dbnum = 7997, panel_refno = '24381_10', generation = 'g1';\
                 UPSERT room_panel_anchor:⟨24384_7⟩ SET dbnum = 8000, panel_refno = '24384_7', generation = 'g1';",
            )
            .await
            .unwrap()
            .check()
            .unwrap();
        wipe_dbnum_rows_on(&db_drop_empty_pe, 7997, WatermarkDisposal::DropRow)
            .await
            .unwrap();
        assert_eq!(
            room_edge_ids(&db_drop_empty_pe, "room_panel_anchor").await,
            vec!["24384_7".to_string()],
            "pe 为空时整库删除仍应清掉 7997 锚点、保留 8000 锚点"
        );

        // RestartInitializationData 只清数据面不动模型面：两库锚点都保留
        let db_restart = surrealdb::engine::any::connect("mem://").await.unwrap();
        db_restart
            .use_ns("anchor_wipe_rows")
            .use_db("restart_init_data")
            .await
            .unwrap();
        seed_two_library_room_panel_anchors(&db_restart, true).await;
        wipe_dbnum_rows_on(
            &db_restart,
            7997,
            WatermarkDisposal::RestartInitializationData,
        )
        .await
        .unwrap();
        assert_eq!(
            room_edge_ids(&db_restart, "room_panel_anchor").await,
            vec![
                "24381_10".to_string(),
                "24381_11".to_string(),
                "24384_7".to_string(),
                "24384_8".to_string(),
            ],
            "RestartInitializationData 不动模型面，room_panel_anchor 保持原样"
        );
    }
}
