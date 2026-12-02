//! RVM 基准快照的结构定义与读写。
//!
//! 快照是 import 与 compare 之间的唯一契约：import 把 E3D 导出的 RVM/ATT
//! 解析成它，compare 只读它，不再碰 RVM 文件。这样「RVM 解析得对不对」与
//! 「对拍判得对不对」可以分开排查，快照本身也能进版本控制、人工 diff。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

/// 快照文件格式版本。结构不兼容时递增，compare 侧据此拒绝旧快照。
pub const SNAPSHOT_VERSION: u32 = 1;

/// 基准 RVM 是按哪种口径导出的。
///
/// L3 的成员 AABB 判定只在窄口径下成立：宽口径把保温与障碍/预留体一并写进 RVM，
/// 而生成侧有意不产出它们，两边比的不是同一个东西。这件事过去只写在
/// [`super::compare`] 的模块注释里，判定逻辑照着它走却从不校验，而
/// `scripts/e3d/rvm_export_c_iy_1r330_b.mac` 恰好是宽口径导的——一个电缆槽的
/// 预留净空（catalogue 里 `OBST=1` 的那个 SBOX）于是被算成了 100mm 的几何缺陷。
/// RVM 流里的预留体就是个普通 box，`GeometryType` 分不出来，所以口径只能由导出
/// 方声明、以数据形式随快照走。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportScope {
    /// `repre insu off` + `repre obst off`：只有实体几何。
    Narrow,
    /// `repre insu on` + `repre obst on`：含保温与障碍/预留体。
    Wide,
    /// 未声明，含本字段引入之前的旧快照。按判不了处理，不得放行。
    #[default]
    Unknown,
}

impl ExportScope {
    /// 成员 AABB 能不能直接与生成侧比。
    pub fn allows_aabb_verdict(self) -> bool {
        matches!(self, ExportScope::Narrow)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ExportScope::Narrow => "narrow",
            ExportScope::Wide => "wide",
            ExportScope::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RvmSnapshot {
    pub meta: SnapshotMeta,
    pub members: Vec<RvmMember>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SnapshotMeta {
    pub version: u32,
    pub dbnum: u32,
    /// RVM 里推断出的根元素名（取最外层 group 名）。
    pub root_name: Option<String>,
    pub rvm_file: String,
    pub att_files: Vec<String>,
    pub imported_at: String,
    pub member_count: usize,
    pub geometry_count: usize,
    pub resolved: usize,
    pub unresolved: usize,
    /// 导出这份 RVM 时用的口径，L3 的 AABB 判定资格由它决定（见 [`ExportScope`]）。
    /// 旧快照没有这个字段，反序列化后落到 `Unknown`，对拍侧据此拒绝给出 PASS。
    #[serde(default)]
    pub export_scope: ExportScope,
    /// 按 RVM GeometryType 分桶计数：Primitive / Obstruction / Insulation。
    /// 对拍侧的豁免规则依赖这个分桶。
    ///
    /// 注意它只在**成员**粒度上有效：预留净空这类图元是寄生在真实构件内部的，
    /// 与实体几何同为 `Primitive`，靠这个分桶筛不掉，只能靠 `export_scope`。
    pub geo_type_counts: BTreeMap<String, usize>,
    /// bbox_world 退化为一个点的几何数。rvm-rs 对部分带 transform 的原语
    /// 会解出全零矩阵，这类包围盒不能用于空间对拍，只能记账。
    pub degenerate_bbox_count: usize,
    /// `aabb_world_mm` 由面片顶点实算的几何数（其余取 rvm-rs 的 `bbox_world`）。
    /// PRIM 记录自带的 bbox 有两个帧，FacetGroup 那一档不能直接乘 transform，
    /// 详见 [`super::import`] 的 `facet_group_shell_components`。
    ///
    /// 旧快照没有这个字段，反序列化后落 0——0 就意味着「这份快照的 FacetGroup
    /// AABB 还是老口径，可能多转了一次旋转」，对拍侧据此决定要不要信。
    #[serde(default)]
    pub facet_aabb_from_vertices: usize,
    /// FacetGroup 里被判为**亚容差壳**、不参与成员 AABB 的连通分量数（见
    /// [`super::import`] 的 `facet_group_shell_components`）。E3D 在共壁接缝上会留下
    /// 塌成零厚度的面片（1RS-WF03 的 GWALL 13：从墙顶角挂出去、远端两点只差 0.009 mm 的
    /// 一片鳍），生成侧同一处按 `2·V/A < RES_TOL_MM` 丢掉了对应的针——尺子两边同一把，
    /// 这里也按同一条规则不让它定包围盒。每条记录的主分量不参与这一判，所以成员永远有
    /// AABB。
    ///
    /// 旧快照没有这个字段，反序列化后同样落 0，所以 0 分不出「这份基准没有这种退化」
    /// 与「这份基准是老口径导的」——要判后者看 `facet_aabb_from_vertices`。
    #[serde(default)]
    pub subresolution_shell_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RvmMember {
    /// 组在 RVM 层级里的完整路径，形如 `/SITE/ZONE/PIPE/BRAN`。
    pub path: String,
    /// 组名末段。命名元素是 E3D NAME；未命名元素是 `<NOUN> <n> of <OWNER>`。
    pub name: String,
    /// 推导出的 PDMS 四字名词，未知时为 None。
    pub noun: Option<String>,
    /// 默认命名解析出的 owner 描述（命名元素为 None）。
    pub owner_desc: Option<String>,
    /// 默认命名里的序号，即「owner 下第 n 个同类型子元素」。
    pub ordinal: Option<usize>,
    /// 真实 PDMS refno，形如 `24384/22404`。身份解析未接入时为 None。
    pub refno: Option<String>,
    /// `pe_name` / `default_name` / `att_direct` / `stable_hash`
    pub identity_source: String,
    pub resolved: bool,
    /// 由路径派生的稳定 id，身份未解析时充当 join key。
    pub stable_id: u64,
    pub parent_stable_id: Option<u64>,
    /// CNTB 给出的世界平移（mm）。注意 E3D 导出的是绝对世界坐标，
    /// 不是相对父级的增量，逐级累加会把坐标乘上嵌套深度。
    pub translation_mm: [f32; 3],
    /// 本组全部几何 bbox_world 的并集（mm），全退化时为 None。
    pub aabb_world_mm: Option<[f64; 6]>,
    /// ATT 属性（若提供了 .att 文件）。
    pub attrs: Option<serde_json::Value>,
    pub geometries: Vec<RvmGeometry>,
    /// 网页验收逐件键。有参考号时就是参考号（`24384/22404`，与页面 `refnoKey` 对得上）；
    /// 没有参考号的隐式管段是 `tube:<属主参考号>#<序号>`，属主也没有参考号时退回 `path:<路径>#<序号>`。
    ///
    /// **不要写进 `refno`。** `rvm_verify compare` 看到 `refno` 就把它当成站点库里的真实元素，
    /// 隐式管段会去查 `inst_relate` 而不是 `tubi_relate`。
    ///
    /// 旧快照没有这一格，反序列化后是 `None`。页面一侧现在的 judge 不读它（见
    /// `assign_web_compare_keys` 的注释），活路径仍用 `count-union`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compare_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RvmGeometry {
    pub index: usize,
    /// rvm-rs 的原语种类：Cylinder / Snout / CircularTorus / Box / ...
    pub kind: String,
    /// Primitive / Obstruction / Insulation
    pub geo_type: String,
    /// 原语参数，L2 参数级对拍的数据来源。
    pub detail: serde_json::Value,
    /// 列主序 3x3 + 平移（mm）。
    pub transform: serde_json::Value,
    pub bbox_world_mm: Option<[f64; 6]>,
    /// bbox 退化成一个点（零矩阵导致）时为 true，空间对拍需跳过。
    pub bbox_degenerate: bool,
    /// 颜色/透明度等非几何属性，保留供报告展示。
    pub extra: serde_json::Value,
}

impl RvmSnapshot {
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                fs::create_dir_all(dir)
                    .with_context(|| format!("创建快照目录失败: {}", dir.display()))?;
            }
        }
        let text = serde_json::to_string_pretty(self).context("序列化 RVM 快照失败")?;
        fs::write(path, text).with_context(|| format!("写入快照失败: {}", path.display()))?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read_to_string(path)
            .with_context(|| format!("读取快照失败: {}", path.display()))?;
        let snapshot: RvmSnapshot = serde_json::from_str(&text)
            .with_context(|| format!("解析快照失败: {}", path.display()))?;
        if snapshot.meta.version != SNAPSHOT_VERSION {
            anyhow::bail!(
                "快照版本不匹配: 文件为 v{}，当前实现为 v{}",
                snapshot.meta.version,
                SNAPSHOT_VERSION
            );
        }
        Ok(snapshot)
    }

    pub fn print_summary(&self) {
        let m = &self.meta;
        println!("RVM 基准快照");
        println!("  dbnum          : {}", m.dbnum);
        println!(
            "  root           : {}",
            m.root_name.as_deref().unwrap_or("<未知>")
        );
        println!("  rvm            : {}", m.rvm_file);
        if m.att_files.is_empty() {
            println!("  att            : <未提供>");
        } else {
            println!("  att            : {}", m.att_files.join(", "));
        }
        println!(
            "  成员 / 几何    : {} / {}",
            m.member_count, m.geometry_count
        );
        println!("  身份 已解析/未解析: {} / {}", m.resolved, m.unresolved);
        let buckets = m
            .geo_type_counts
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ");
        println!(
            "  geo_type 分桶  : {}",
            if buckets.is_empty() {
                "<空>".into()
            } else {
                buckets
            }
        );
        println!("  退化包围盒     : {}", m.degenerate_bbox_count);
        println!(
            "  AABB 面片实算  : {} / {}",
            m.facet_aabb_from_vertices, m.geometry_count
        );
        println!("  亚容差壳(不定 AABB): {}", m.subresolution_shell_count);
    }
}

/// 给每个成员写上 [`RvmMember::compare_key`]。
///
/// 有参考号的成员键就是参考号本身（斜杠形式）。没有参考号、名字又是隐式管段
/// （`FTUB` / `TUBE` / `TUBI`，或默认名以 `FTUBE` / `TUBE ` 开头）时，键是
/// `tube:<属主参考号>#<序号>`。属主用 `parent_stable_id` 找，不按路径最后一个 `/` 切：
/// 默认名 `FTUBE n of BRANCH /X` 自己就带斜杠。属主也没有参考号时退回 `path:<完整路径>#<序号>`。
/// 同一份快照里键必须唯一，撞了就在后面加上 `~<下标>`。
///
/// 页面 judge（`plant3d-web/e2e/increment-pml`）今天不读这个字段：
/// - `lib/judge.mjs` 的 `judgeW4` 只认 `per-item` 与 `count-union`，别的比法直接 `TypeError`；
/// - `lib/rvm.mjs` 的 `truthBoxes` 只按 `refno` 建键，没有参考号的进 `anonymous`；
/// - `lib/case-runner.mjs` 的 `truthGroups` 在 `per-item` 下把 `anonymous` 列进 `unplaced`，W4 判不过。
/// 所以管道用例的活路径仍写 `count-union`。等页面把 `compare_key` 接进 `truthBoxes`，
/// 并且场景侧对匿名管段用同一把键（不要再并进属主 BRAN 的参考号）之后，才能改用例表。
pub fn assign_web_compare_keys(members: &mut [RvmMember]) {
    use std::collections::{HashMap, HashSet};

    let refno_by_stable: HashMap<u64, String> = members
        .iter()
        .filter_map(|member| {
            member
                .refno
                .as_deref()
                .map(|refno| (member.stable_id, canonical_refno(refno)))
        })
        .collect();
    let mut seen = HashSet::new();
    for (index, member) in members.iter_mut().enumerate() {
        let base = if let Some(refno) = member.refno.as_deref() {
            canonical_refno(refno)
        } else if is_implicit_tube(member) {
            match member
                .parent_stable_id
                .and_then(|id| refno_by_stable.get(&id))
            {
                Some(owner) => format!("tube:{owner}#{}", member.ordinal.unwrap_or(0)),
                None => format!("path:{}#{}", member.path, member.ordinal.unwrap_or(0)),
            }
        } else {
            format!("path:{}#{}", member.path, member.ordinal.unwrap_or(0))
        };
        let key = if seen.insert(base.clone()) {
            base
        } else {
            format!("{base}~{index}")
        };
        member.compare_key = Some(key);
    }
}

fn canonical_refno(value: &str) -> String {
    let trimmed = value.trim().trim_start_matches('=');
    if trimmed.contains('/') {
        trimmed.to_string()
    } else {
        trimmed.replace('_', "/")
    }
}

fn is_implicit_tube(member: &RvmMember) -> bool {
    let noun = member
        .noun
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    if matches!(noun.as_str(), "FTUB" | "TUBI" | "TUBE" | "FTUBE") {
        return true;
    }
    let name = member.name.trim().to_ascii_uppercase();
    name.starts_with("FTUBE ") || name.starts_with("TUBE ") || name.starts_with("TUBI ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(
        path: &str,
        name: &str,
        noun: Option<&str>,
        refno: Option<&str>,
        ordinal: Option<usize>,
        stable: u64,
        parent: Option<u64>,
    ) -> RvmMember {
        RvmMember {
            path: path.to_string(),
            name: name.to_string(),
            noun: noun.map(str::to_string),
            owner_desc: None,
            ordinal,
            refno: refno.map(str::to_string),
            identity_source: "test".to_string(),
            resolved: refno.is_some(),
            stable_id: stable,
            parent_stable_id: parent,
            translation_mm: [0.0; 3],
            aabb_world_mm: Some([0.0, 0.0, 0.0, 1.0, 1.0, 1.0]),
            attrs: None,
            geometries: Vec::new(),
            compare_key: None,
        }
    }

    #[test]
    fn compare_keys_use_refno_and_keep_anonymous_tubes_off_the_refno_field() {
        let mut members = vec![
            member("/P/BRAN", "/AIOS-SUITE-BRAN-S", Some("BRAN"), Some("24384_9"), None, 1, None),
            member(
                "/P/BRAN/FTUBE 2 of BRANCH /AIOS-SUITE-BRAN-S",
                "FTUBE 2 of BRANCH /AIOS-SUITE-BRAN-S",
                Some("FTUB"),
                None,
                Some(2),
                2,
                Some(1),
            ),
            member("/P/BRAN/ELBO", "/AIOS-SUITE-ELBO", Some("ELBO"), Some("24384/10"), None, 3, Some(1)),
        ];
        let tube_refno_before = members[1].refno.clone();
        assign_web_compare_keys(&mut members);
        assert_eq!(members[0].compare_key.as_deref(), Some("24384/9"));
        assert_eq!(members[1].compare_key.as_deref(), Some("tube:24384/9#2"));
        assert_eq!(members[1].refno, tube_refno_before, "隐式管段不能写进 refno");
        assert_eq!(members[2].compare_key.as_deref(), Some("24384/10"));
    }

    #[test]
    fn an_anonymous_tube_without_an_owner_refno_falls_back_to_its_path() {
        let mut members = vec![member(
            "/P/FTUBE 1 of BRANCH /X",
            "FTUBE 1 of BRANCH /X",
            Some("TUBE"),
            None,
            Some(1),
            7,
            None,
        )];
        assign_web_compare_keys(&mut members);
        assert_eq!(
            members[0].compare_key.as_deref(),
            Some("path:/P/FTUBE 1 of BRANCH /X#1")
        );
    }

    #[test]
    fn a_snapshot_saved_before_compare_key_still_loads() {
        let mut member = member("/A", "/A", Some("BOX"), Some("1/2"), None, 1, None);
        assign_web_compare_keys(std::slice::from_mut(&mut member));
        let mut value = serde_json::to_value(&member).unwrap();
        value.as_object_mut().unwrap().remove("compare_key");
        let loaded: RvmMember = serde_json::from_value(value).unwrap();
        assert!(loaded.compare_key.is_none());
        assert_eq!(loaded.refno.as_deref(), Some("1/2"));
    }
}
