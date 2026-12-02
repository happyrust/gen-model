//! BRAN 拓扑原语（GitHub #176）：成员序列 / 流向 / 焊缝定位 / 前后直管段测量。
//!
//! 全部在 `mbd::branch_query_with_diameters` 给的成员表上纯派生，不新读库：
//!
//! - **序列 / 流向**：`members` 按 `order` 排序即「模型树顺序 = 流向」约定，`elems[0]` 是上游端；
//! - **沿轴位置**：每个成员记 `along_start_mm` / `along_end_mm`（链首累计），焊缝定位、
//!   焊缝间距、跨 BRAN 距离全用它；
//! - **直管段**：隐式管身（refno 含 `~`）与显式 TUBE 是唯一占轴直段；零长穿过件
//!   （WELD / ATTA，`start == end`）不打断直段、只跳过不计长；
//! - **焊缝**：`noun == "WELD"`，`dtxr` 含 `SHOP` = 车间焊、含 `ADJUST` = 调整焊（否则现场焊），
//!   `weld_number` 是 `:ZD_WLDN` 原文。
//!
//! 入口 `GET /api/v1/rule-check/bran/chain?refno=<bran>`（自检/下游工单共用的链视图）。

use aios_core::RefU64;
use glam::Vec3;
use plant_mbd::BranchQueryResult;
use serde::Serialize;

/// 显式管身成员的 noun；隐式管身用 `implicit` 判，不走 noun。
const STRAIGHT_NOUNS: &[&str] = &["TUBE", "TUBI"];
/// 长度小于它的成员视为零长穿过件（焊缝、ATTA、SITE 型穿过件）。
const ZERO_LEN_MM: f64 = 1.0e-3;

/// 直管段测量方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// 朝 order 小的方向（链首一侧）。
    Upstream,
    /// 朝 order 大的方向（链尾一侧）。
    Downstream,
}

/// 链上的一项成员（`BranchMember` 原样字段 + 沿轴派生量）。
#[derive(Debug, Clone)]
pub struct ChainElem {
    /// `a_b`；隐式管身为 `a_b~c_d`。
    pub refno: String,
    /// 成员 noun 大写（缺失给 `UNKNOWN`；隐式管身 `TUBI`）。
    pub noun: String,
    pub order: u32,
    /// 隐式管身（不是构件，没有真实 refno）。
    pub implicit: bool,
    pub start: Vec3,
    pub end: Vec3,
    /// 到达→离开直线长度；弯头件是弦长（直管段测量不会累计它，见 `is_straight`）。
    pub length_mm: f64,
    /// 沿管轴累计起点距（链首 = 0）；按成员序累加 `length_mm`。
    pub along_start_mm: f64,
    pub along_end_mm: f64,
    pub outside_diameter_mm: Option<f64>,
    /// `:ZD_WLDN` 焊口号原文（WELD / ATTA / KD 件可能有）。
    pub weld_number: Option<String>,
    /// `DTXR` 原文（WELD 上 `SHOP`/`ADJUST` 标记）。
    pub dtxr: Option<String>,
    /// `:PIPE-ADLONGTH` 调整焊附加长度原值。
    pub adjust_len: Option<f64>,
    /// 成员自身 `pos`（穿过件用它定位）。
    pub pos: Option<Vec3>,
    /// 库里存的 `NAME` 原文。
    pub name: Option<String>,
    /// `SPRE` 名原文（ATTA 管附件类型识别与参数分派用）。
    pub spref_name: Option<String>,
    /// 目录 `CATE` 名原文。
    pub cate_name: Option<String>,
    /// 目录参数 `PARA` 原序。
    pub para: Vec<f64>,
    /// 设计参数 `DESP` 原序。
    pub desp: Vec<f64>,
    /// ATTA 垫板/护板厚度 `rpro dthi`（mm）。
    pub rpro_dthi: Option<f64>,
    /// ATTA 护板沿管轴宽（mm）：优先 `SRTO.phei`，回退 `*Tuser*` 的 `desp[2]` / `para[8]` / `desp[0]`。
    pub pad_width_mm: Option<f64>,
    /// ATTA 护板高度/厚度（mm）：优先 `rpro_dthi`，回退 `SRTO.pdia` / `desp[1]`。
    pub pad_height_mm: Option<f64>,
    /// ATTA 目录原语中是否存在可见 `SRTO` 护板/挡块圆环段。
    pub has_srto_pad: bool,
}

impl ChainElem {
    /// 是不是「占轴直段」：隐式管身或显式 TUBE。
    /// 直管段测量只累计它；其余成员（含零长件）见 [`BranchChain::straight_run`] 语义。
    pub fn is_straight(&self) -> bool {
        self.implicit || STRAIGHT_NOUNS.contains(&self.noun.as_str())
    }

    /// 零长穿过件：轴上只占一个点，不打断直段、不贡献长度。
    pub fn is_pass_through(&self) -> bool {
        self.length_mm <= ZERO_LEN_MM
    }

    /// 焊缝件。
    pub fn is_weld(&self) -> bool {
        self.noun == "WELD"
    }

    /// 管附件件（`ATTA`）。
    pub fn is_atta(&self) -> bool {
        !self.implicit && self.noun == "ATTA"
    }

    /// 焊缝类别：`DTXR` 含 `ADJUST` → 调整焊；含 `SHOP` → 车间焊；否则现场焊。
    /// 非 WELD 成员返回 `None`。
    pub fn weld_kind(&self) -> Option<WeldKind> {
        if !self.is_weld() {
            return None;
        }
        let dtxr = self.dtxr.as_deref().unwrap_or("").to_uppercase();
        Some(if dtxr.contains("ADJUST") {
            WeldKind::Adjust
        } else if dtxr.contains("SHOP") {
            WeldKind::Shop
        } else {
            WeldKind::Field
        })
    }
}

/// 焊缝类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum WeldKind {
    /// 现场焊（WELD 且 DTXR 无 SHOP/ADJUST）。
    Field,
    /// 车间焊（DTXR 含 SHOP）。
    Shop,
    /// 调整焊（DTXR 含 ADJUST，`adjust_len` 是附加长度）。
    Adjust,
}

/// 一条 BRAN 的成员链：按 order 排好序、带沿轴累计距。
#[derive(Debug, Clone)]
pub struct BranchChain {
    pub branch_refno: RefU64,
    /// 成员序 = 流向：`elems[0]` 上游端，`elems.last()` 下游端。
    pub elems: Vec<ChainElem>,
    /// BRAN 的 `FLOWDIRECTION` 原文（`FORWARD`/`BACKWARD`/`BOTH`…）：`BACKWARD`/`BOTH` 时
    /// 「成员序即流向」不成立的信号，规则侧要按它裁定而不是假定正向。
    pub flow_direction: Option<String>,
    /// 尾端 `TREF` 是否有外部连接目标（通风#18：无连接关系时末端须有 CAP 或 MESH）。
    pub has_tail_connection: bool,
    /// 链总长（各成员 length 之和；弯头按弦长近似，与管轴长差留给精确版）。
    pub total_length_mm: f64,
    pub warnings: Vec<String>,
}

fn v3(source: [f64; 3]) -> Vec3 {
    Vec3::new(source[0] as f32, source[1] as f32, source[2] as f32)
}

/// 一处焊缝的快照（报告用）。
#[derive(Debug, Clone, Serialize)]
pub struct WeldInfo {
    /// 在 `elems` 里的下标。
    pub index: usize,
    pub refno: String,
    pub weld_number: Option<String>,
    pub kind: WeldKind,
    /// 沿轴位置（焊缝是零长件：`along_start`）。
    pub along_mm: f64,
    /// 成员 `pos`（有就给，世界 mm）。
    pub pos: Option<[f32; 3]>,
}

/// 相邻两条焊缝的沿轴间距。
#[derive(Debug, Clone, Serialize)]
pub struct WeldGap {
    pub index_a: usize,
    pub index_b: usize,
    /// `welds[b].along - welds[a].along`（两焊缝间成员长度之和）。
    pub gap_mm: f64,
}

fn positive_finite(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x > 0.0)
}

/// 从 `BranchMember` 提取 ATTA 护板宽（沿管轴向）与护板高/厚（径向/焊脚高），以及是否携带可见 `SRTO` 原语。
fn extract_atta_pad_dims(member: &plant_mbd::BranchMember) -> (Option<f64>, Option<f64>, bool) {
    let mut srto_width: Option<f64> = None;
    let mut srto_height: Option<f64> = None;
    let mut has_srto = false;
    for prim in &member.catalogue_primitives {
        let visible = if prim.level.is_none() && prim.tuflag.is_none() && prim.obstruction.is_none()
        {
            true
        } else {
            prim.is_design_visible()
        };
        if !visible {
            continue;
        }
        if prim.kind.eq_ignore_ascii_case("SRTO") {
            has_srto = true;
            if let Some(w) = positive_finite(prim.phei.map(f64::abs)) {
                srto_width = Some(srto_width.map_or(w, |cur| cur.max(w)));
            }
            if let Some(h) = positive_finite(prim.pdia.map(f64::abs)) {
                srto_height = Some(srto_height.map_or(h, |cur| cur.max(h)));
            }
        }
    }

    let is_tuser = member
        .spref_name
        .as_deref()
        .is_some_and(|s| s.to_ascii_uppercase().contains("TUSER"));
    let width = srto_width
        .or_else(|| {
            is_tuser
                .then(|| positive_finite(member.desp.get(2).copied()))
                .flatten()
        })
        .or_else(|| positive_finite(member.para.get(8).copied()))
        .or_else(|| positive_finite(member.desp.first().copied()));
    let height = positive_finite(member.rpro_dthi)
        .or(srto_height)
        .or_else(|| positive_finite(member.desp.get(1).copied()));

    (width, height, has_srto)
}

/// 将未打断直管段的非焊缝零长穿过件（如 `!SPKBRK` `ATTA`）按自身 `pos` 投影回所在子段直管，
/// 修正其 `along_start_mm` / `along_end_mm`（真实库成员序常为 `站点 -> ATTA -> 未切分 TUBI`）。
fn project_passthrough_along_straight_runs(elems: &mut [ChainElem]) {
    let is_subrun_elem = |e: &ChainElem| {
        e.is_straight() || (!e.implicit && e.is_pass_through() && !e.is_weld())
    };
    let mut start = 0usize;
    while start < elems.len() {
        if !is_subrun_elem(&elems[start]) {
            start += 1;
            continue;
        }
        let mut end = start + 1;
        while end < elems.len() && is_subrun_elem(&elems[end]) {
            end += 1;
        }
        let straight_indices: Vec<usize> = (start..end)
            .filter(|&i| elems[i].is_straight() && elems[i].length_mm > ZERO_LEN_MM)
            .collect();
        if !straight_indices.is_empty() {
            for idx in start..end {
                if elems[idx].implicit || !elems[idx].is_pass_through() || elems[idx].is_weld() {
                    continue;
                }
                let Some(pos) = elems[idx].pos.filter(|p| p.is_finite()) else {
                    continue;
                };
                let mut best: Option<(f64, f64)> = None;
                for &s_idx in &straight_indices {
                    let s = &elems[s_idx];
                    let seg = s.end - s.start;
                    let seg_len = seg.length() as f64;
                    if !seg.is_finite() || seg_len <= ZERO_LEN_MM {
                        continue;
                    }
                    let dir = seg / (seg_len as f32);
                    let delta = pos - s.start;
                    let t = delta.dot(dir) as f64;
                    if t < -1.0 || t > seg_len + 1.0 {
                        continue;
                    }
                    let t_clamped = t.clamp(0.0, seg_len);
                    let perp = (delta - dir * (t_clamped as f32)).length() as f64;
                    let max_rad = s.outside_diameter_mm.unwrap_or(200.0).max(200.0);
                    if perp > max_rad {
                        continue;
                    }
                    if best.is_none_or(|(best_perp, _)| perp < best_perp) {
                        best = Some((perp, s.along_start_mm + t_clamped));
                    }
                }
                if let Some((_, projected)) = best {
                    elems[idx].along_start_mm = projected;
                    elems[idx].along_end_mm = projected;
                }
            }
        }
        start = end;
    }
}

impl BranchChain {
    /// 从 `branch_query` 结果建链：成员按 `order` 排序，累计沿轴距。
    /// 成员表为空 → `Err`（整条 BRAN 没有成员）。
    pub fn from_query(branch_refno: RefU64, result: &BranchQueryResult) -> Result<Self, String> {
        if result.members.is_empty() {
            return Err(format!("BRAN {} 的成员表为空", branch_refno.to_pdms_str()));
        }
        let mut members: Vec<&plant_mbd::BranchMember> = result.members.iter().collect();
        members.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.refno.cmp(&b.refno)));
        let mut elems = Vec::with_capacity(members.len());
        let mut along = 0.0f64;
        let mut warnings = Vec::new();
        for member in members {
            let start = v3(member.start);
            let end = v3(member.end);
            if !(start.is_finite() && end.is_finite()) {
                warnings.push(format!("成员 {} 坐标非法，按零长计", member.refno));
            }
            let length = if start.is_finite() && end.is_finite() {
                start.distance(end) as f64
            } else {
                0.0
            };
            let implicit = member.refno.contains('~');
            let noun = if implicit {
                "TUBI".to_string()
            } else {
                member
                    .noun
                    .as_deref()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(|n| n.to_uppercase())
                    .unwrap_or_else(|| "UNKNOWN".to_string())
            };
            let (pad_width_mm, pad_height_mm, has_srto_pad) = if !implicit && noun == "ATTA" {
                extract_atta_pad_dims(member)
            } else {
                (None, None, false)
            };
            let elem = ChainElem {
                refno: member.refno.clone(),
                noun,
                order: member.order,
                implicit,
                start,
                end,
                length_mm: length,
                along_start_mm: along,
                along_end_mm: along + length,
                outside_diameter_mm: member
                    .outside_diameter
                    .filter(|od| od.is_finite() && *od > 0.0),
                weld_number: member.weld_number.clone(),
                dtxr: member.dtxr.clone(),
                adjust_len: member.adjust_len,
                pos: member.pos.map(v3),
                name: member.name.clone(),
                spref_name: member.spref_name.clone(),
                cate_name: member.cate_name.clone(),
                para: member.para.clone(),
                desp: member.desp.clone(),
                rpro_dthi: positive_finite(member.rpro_dthi),
                pad_width_mm,
                pad_height_mm,
                has_srto_pad,
            };
            elems.push(elem);
            along += length;
        }
        project_passthrough_along_straight_runs(&mut elems);
        Ok(Self {
            branch_refno,
            elems,
            flow_direction: result.flow_direction.clone(),
            has_tail_connection: result.tail_connection.is_some()
                || result.tail_connection_target.is_some(),
            total_length_mm: along,
            warnings,
        })
    }

    /// refno（含隐式 `a~b`）在链中的下标。
    pub fn index_of(&self, refno: &str) -> Option<usize> {
        self.elems.iter().position(|e| e.refno == refno)
    }

    /// `a` 是否在 `b` 上游（成员序 = 流向）；任一不在链中返回 `None`。
    pub fn is_upstream(&self, a: &str, b: &str) -> Option<bool> {
        Some(self.index_of(a)? < self.index_of(b)?)
    }

    /// 元件 `index` 朝 `dir` 方向的连续直管段长度 mm：
    /// 从紧邻成员起逐件走，零长穿过件跳过不计长但继续，
    /// 遇到第一个有长度的非直段成员（弯头/阀/法兰/三通…）或链端停止。
    /// `index` 自身长度不计入。
    pub fn straight_run(&self, index: usize, dir: Dir) -> f64 {
        self.run_walk(index, dir).0
    }

    /// 同 [`straight_run`]，顺带给出直段终点处的打断件下标（链端为 `None`）。
    /// 报告「谁在挡路」用——比如「距前弯头 850mm」里的前弯头。
    pub fn run_boundary(&self, index: usize, dir: Dir) -> (f64, Option<usize>) {
        self.run_walk(index, dir)
    }

    fn run_walk(&self, index: usize, dir: Dir) -> (f64, Option<usize>) {
        let step: i64 = match dir {
            Dir::Upstream => -1,
            Dir::Downstream => 1,
        };
        let mut total = 0.0f64;
        let mut i = index as i64 + step;
        while i >= 0 && (i as usize) < self.elems.len() {
            let elem = &self.elems[i as usize];
            if elem.is_pass_through() {
                i += step;
                continue;
            }
            if !elem.is_straight() {
                return (total, Some(i as usize));
            }
            total += elem.length_mm;
            i += step;
        }
        (total, None)
    }

    /// 全部焊缝成员（`noun == WELD`），按链序。
    pub fn welds(&self) -> Vec<WeldInfo> {
        self.elems
            .iter()
            .enumerate()
            .filter(|(_, e)| e.is_weld())
            .map(|(index, e)| WeldInfo {
                index,
                refno: e.refno.clone(),
                weld_number: e.weld_number.clone(),
                kind: e.weld_kind().unwrap_or(WeldKind::Field),
                along_mm: e.along_start_mm,
                pos: e.pos.map(|p| p.to_array()),
            })
            .collect()
    }

    /// 相邻焊缝的沿轴间距表（两环焊缝 ≥100mm 这类规则直接用）。
    pub fn weld_gaps(&self) -> Vec<WeldGap> {
        let welds = self.welds();
        welds
            .windows(2)
            .map(|pair| WeldGap {
                index_a: pair[0].index,
                index_b: pair[1].index,
                gap_mm: pair[1].along_mm - pair[0].along_mm,
            })
            .collect()
    }
}

// ---------------------------------------------------------------------------
// 链视图 JSON（`/api/v1/rule-check/bran/chain`；也是后续 BRAN 规则违规详情里的元件描述）
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct ChainElemJson {
    pub refno: String,
    pub noun: String,
    pub order: u32,
    pub implicit: bool,
    pub length_mm: f64,
    pub along_start_mm: f64,
    pub along_end_mm: f64,
    pub outside_diameter_mm: Option<f64>,
    /// 上游 / 下游连续直段长（本元件不计）。
    pub straight_upstream_mm: f64,
    pub straight_downstream_mm: f64,
    pub weld_number: Option<String>,
    pub weld_kind: Option<WeldKind>,
    pub adjust_len: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct BranChainJson {
    /// `a_b`
    pub branch_refno: String,
    /// BRAN `FLOWDIRECTION` 原文。
    pub flow_direction: Option<String>,
    pub elem_count: usize,
    pub total_length_mm: f64,
    /// 成员序 = 流向：首个是上游端。
    pub elems: Vec<ChainElemJson>,
    pub welds: Vec<WeldInfo>,
    pub weld_gaps: Vec<WeldGap>,
    pub warnings: Vec<String>,
}

impl BranchChain {
    /// 给自检端点用的全量链视图：逐元件附前后直管段长。
    pub fn to_json(&self) -> BranChainJson {
        BranChainJson {
            branch_refno: self.branch_refno.to_pdms_str(),
            flow_direction: self.flow_direction.clone(),
            elem_count: self.elems.len(),
            total_length_mm: self.total_length_mm,
            elems: self
                .elems
                .iter()
                .enumerate()
                .map(|(index, e)| ChainElemJson {
                    refno: e.refno.clone(),
                    noun: e.noun.clone(),
                    order: e.order,
                    implicit: e.implicit,
                    length_mm: e.length_mm,
                    along_start_mm: e.along_start_mm,
                    along_end_mm: e.along_end_mm,
                    outside_diameter_mm: e.outside_diameter_mm,
                    straight_upstream_mm: self.straight_run(index, Dir::Upstream),
                    straight_downstream_mm: self.straight_run(index, Dir::Downstream),
                    weld_number: e.weld_number.clone(),
                    weld_kind: e.weld_kind(),
                    adjust_len: e.adjust_len,
                })
                .collect(),
            welds: self.welds(),
            weld_gaps: self.weld_gaps(),
            warnings: self.warnings.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use plant_mbd::BranchMember;

    /// `BranchMember` 跨仓契约字段多，按 JSON 构造（同 spatial_centerline 测试的理由）。
    fn member(refno: &str, order: u32, noun: &str, start: [f64; 3], end: [f64; 3]) -> BranchMember {
        serde_json::from_value(serde_json::json!({
            "refno": refno,
            "owner_refno": "1_100",
            "start": start,
            "end": end,
            "order": order,
            "noun": noun,
        }))
        .expect("BranchMember 夹具字段名须与 vendor 契约一致")
    }

    fn weld(
        order: u32,
        refno: &str,
        dtxr: Option<&str>,
        weld_number: Option<&str>,
    ) -> BranchMember {
        serde_json::from_value(serde_json::json!({
            "refno": refno,
            "owner_refno": "1_100",
            "start": [0.0, 0.0, 0.0],
            "end": [0.0, 0.0, 0.0],
            "order": order,
            "noun": "WELD",
            "dtxr": dtxr,
            "weld_number": weld_number,
        }))
        .unwrap()
    }

    fn chain(members: Vec<BranchMember>) -> BranchChain {
        BranchChain::from_query(
            RefU64(1_100),
            &BranchQueryResult {
                branch_refno: "1_100".to_string(),
                members,
                ..Default::default()
            },
        )
        .unwrap()
    }

    /// 管-弯头-管的链：直段上游到弯头止。
    #[test]
    fn straight_run_stops_at_elbow() {
        // 0: TUBI 500 → 1: ELBO(弦 100) → 2: TUBI 800 → 3: VALV 50
        let chain = chain(vec![
            member("1_1~1_2", 0, "TUBI", [0.0, 0.0, 0.0], [500.0, 0.0, 0.0]),
            member("1_2", 1, "ELBO", [500.0, 0.0, 0.0], [600.0, 100.0, 0.0]),
            member(
                "1_2~1_3",
                2,
                "TUBI",
                [600.0, 100.0, 0.0],
                [600.0, 900.0, 0.0],
            ),
            member("1_3", 3, "VALV", [600.0, 900.0, 0.0], [600.0, 950.0, 0.0]),
        ]);
        // 阀门(3)上游直段 = TUBI(2) 800mm，到 ELBO 止
        assert_eq!(chain.straight_run(3, Dir::Upstream), 800.0);
        let (run, boundary) = chain.run_boundary(3, Dir::Upstream);
        assert_eq!(run, 800.0);
        assert_eq!(boundary, Some(1));
        // 阀门下游直段 = 0（链端）
        assert_eq!(chain.straight_run(3, Dir::Downstream), 0.0);
        // 弯头(1)下游直段 = 800
        assert_eq!(chain.straight_run(1, Dir::Downstream), 800.0);
        // 沿轴累计：ELBO 起点 500、终点 ≈641.42（弦长 √2·100，弯头按弦计长）
        assert_eq!(chain.elems[1].along_start_mm, 500.0);
        assert!((chain.elems[1].along_end_mm - 641.421).abs() < 0.01);
    }

    /// 零长焊缝不打断直段：跨过它继续累计。
    #[test]
    fn welds_do_not_break_straight_run() {
        // 0: TUBI 300 → 1: WELD → 2: TUBI 400 → 3: ELBO
        let chain = chain(vec![
            member("1_1~w", 0, "TUBI", [0.0, 0.0, 0.0], [300.0, 0.0, 0.0]),
            weld(1, "1_w", Some("SHOP"), Some("W-07")),
            member("w~1_2", 2, "TUBI", [300.0, 0.0, 0.0], [700.0, 0.0, 0.0]),
            member("1_2", 3, "ELBO", [700.0, 0.0, 0.0], [800.0, 100.0, 0.0]),
        ]);
        // 弯头(3)上游直段 = 400+300 = 700（焊缝被跨过）
        assert_eq!(chain.straight_run(3, Dir::Upstream), 700.0);
        // 焊缝定位：noun/编号/类别/沿轴位置
        let welds = chain.welds();
        assert_eq!(welds.len(), 1);
        assert_eq!(welds[0].refno, "1_w");
        assert_eq!(welds[0].weld_number.as_deref(), Some("W-07"));
        assert_eq!(welds[0].kind, WeldKind::Shop);
        assert_eq!(welds[0].along_mm, 300.0);
    }

    /// 两焊缝间距 = 它们之间成员长度之和（TUBI+穿过件混合）。
    #[test]
    fn weld_gaps_sum_members_between() {
        let chain = chain(vec![
            weld(0, "w_a", None, None),
            member("a~b", 1, "TUBI", [0.0, 0.0, 0.0], [80.0, 0.0, 0.0]),
            weld(2, "w_b", Some("ADJUST"), Some("A-1")),
            member("b~c", 3, "TUBI", [80.0, 0.0, 0.0], [280.0, 0.0, 0.0]),
            weld(4, "w_c", None, None),
        ]);
        let gaps = chain.weld_gaps();
        assert_eq!(gaps.len(), 2);
        assert_eq!(gaps[0].gap_mm, 80.0);
        assert_eq!(gaps[1].gap_mm, 200.0);
        assert_eq!(chain.welds()[1].kind, WeldKind::Adjust);
        // 默认现场焊
        assert_eq!(chain.welds()[0].kind, WeldKind::Field);
    }

    /// 流向 = 成员序；乱序输入按 order 归位。
    #[test]
    fn order_is_flow_direction() {
        let chain = chain(vec![
            member("1_b", 2, "VALV", [0.0, 0.0, 0.0], [10.0, 0.0, 0.0]),
            member("1_a", 0, "TUBI", [-100.0, 0.0, 0.0], [0.0, 0.0, 0.0]),
        ]);
        assert_eq!(chain.elems[0].refno, "1_a");
        assert_eq!(chain.is_upstream("1_a", "1_b"), Some(true));
        assert_eq!(chain.index_of("1_b"), Some(1));
        assert_eq!(chain.index_of("nope"), None);
    }
}
