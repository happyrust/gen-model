use super::*;

pub(super) use crate::data_interface::generation_root::GenerationRootKind;

pub(super) use aios_core::RefU64;

fn r(id: u32) -> RefnoEnum { RefnoEnum::from(RefU64::from_two_nums(24384, id)) }

fn root(id: u32, noun: &str, kind: GenerationRootKind) -> GenerationRoot {
    GenerationRoot { root: r(id), noun: noun.into(), name: format!("/N{id}"), kind, }
}

fn persisted(id: u32, noun: &str) -> PersistedRoot {
    PersistedRoot { refno: r(id), noun: noun.into(), }
}

fn impact(touched: &[u32]) -> WindowImpact {
    WindowImpact {
        touched: touched.iter().map(|id| r(*id)).collect(),
        closure_complete: true,
        cascade_degraded: None,
        unresolved: 0,
        candidates: 3,
        cache_stamp: 0,
        index_keys: 1000,
    }
}

fn ids(roots: &[GenerationRoot]) -> Vec<RefnoEnum> { roots.iter().map(|root| root.root).collect() }

fn removed(id: u32, noun: &str, ancestors: &[u32]) -> RemovedUnit {
    RemovedUnit {
        refno: r(id),
        noun: noun.into(),
        ancestors_s: ancestors.iter().map(|id| r(*id)).collect(),
    }
}

fn lineage(pairs: &[(u32, &str)]) -> Vec<(RefnoEnum, String)> {
    pairs
        .iter()
        .map(|(id, noun)| (r(*id), (*noun).to_string()))
        .collect()
}

/// 的记录上看出来，锚点子树里由 Δ 前移的记录数（`moved`）恒为 0。两态相等时不该读成「无判别力」（那句像是样本没挑好），
/// 而是「属主不变量未变」：体积 / 三角数 / 亏格 / 包围盒 / 世界矩阵 / noun 六个量看不见这一挪——db8000 609→610 NBOX 在 BOX
/// 体内平移 200 mm 报相等，可两端 BOX 体积都是 1e9 − 300²×1000、亏格 1，生成器早就扣了；再挪到孔越出 +E 面（614→615）
/// 才在属主链 BOX 上判出 triangles / genus / volume 不等。它分不清「属主没消费它」与「不变量看不见这一挪」，所以照旧
fn category_consumed_by_owner(category: &str) -> bool {
    matches!(
        category,
        "负体（属主 CSG 消费）"
            | "非单元挂在消费成员的属主下"
            | "剖面 / 路径数据"
            | "几何集成员"
    )
}

#[derive(Debug)]
enum ParityOutcome {
    Equal { elements: usize, moved: usize, tubes: usize, },
    Differs {
        elements: usize,
        moved: usize,
        tubes: usize,
        inside: Vec<String>,
        owner_chain: Vec<String>,
        induced: Vec<String>,
        dirty: usize,
    },
    NoRoot,
    GenerationError(String),
}

impl ParityOutcome {
    /// 相等但锚点子树里一件生成物都没有——没有判别力。被属主消费的类（[`category_consumed_by_owner`]）`moved` 恒 0 是形状
    /// 所致，读作「属主不变量未变」，但同样分不清「没消费」与「看不见」，照旧不算有判别力。
    fn is_powerless(&self) -> bool {
        matches!(self, ParityOutcome::Equal { moved: 0, .. })
    }

    /// 一句话。`consumed_by_owner` = 样本的类别是被属主消费的几何（[`category_consumed_by_owner`]）：相等且 `moved == 0`
    /// 时报「属主不变量未变」而非「无判别力」——它自己本来就没有记录，相等只说明属主的不变量看不见这一挪。
    fn summary(&self, consumed_by_owner: bool) -> String {
        let head = |notes: &Vec<String>| notes.iter().take(4).cloned().collect::<Vec<_>>().join("，");
        match self {
            ParityOutcome::Equal {
                elements,
                moved: 0,
                tubes,
            } if consumed_by_owner => {
                format!(
                    "两态相等，属主不变量未变（{elements} 件，管身 {tubes}；锚点由属主消费、自己无记录）——分不清「属主没消费它」与「体积 / 三角数 / 亏格 / 包围盒看不见这一挪」，要坐实排除得挑会改属主体积 / 亏格 / 包围盒的挪法"
                )
            }
            ParityOutcome::Equal {
                elements,
                moved: 0,
                tubes,
            } => {
                format!("两态相等但锚点子树无生成物（{elements} 件，管身 {tubes}），无判别力")
            }
            ParityOutcome::Equal {
                elements,
                moved,
                tubes,
            } => {
                format!("两态相等（{elements} 件，管身 {tubes}，其中 {moved} 件由 Δ 前移）")
            }
            ParityOutcome::Differs {
                elements,
                moved,
                tubes,
                inside,
                owner_chain,
                induced,
                dirty,
            } => format!(
                "两态不等（{elements} 件，管身 {tubes}，Δ 前移 {moved} 件）：子树内 {}，属主链 {}，邻件（窗内未改） {}，窗内另改过的 {dirty}{}{}{}",
                inside.len(),
                owner_chain.len(),
                induced.len(),
                if inside.is_empty() {
                    String::new()
                } else {
                    format!("；子树内：{}", head(inside))
                },
                if owner_chain.is_empty() {
                    String::new()
                } else {
                    format!("；属主链：{}", head(owner_chain))
                },
                if induced.is_empty() {
                    String::new()
                } else {
                    format!("；邻件：{}", head(induced))
                },
            ),
            ParityOutcome::NoRoot => "锚点上下都没有生成根".to_string(),
            ParityOutcome::GenerationError(error) => format!("生成失败：{error}"),
        }
    }
}

struct UnitRebuildCount {
    units: usize,
    unchanged: usize,
    added: usize,
    removed: usize,
    fresh_root: bool,
}

impl UnitRebuildCount {
}

fn stamp_only(diff: &ElementDiff) -> bool { stamp_only_with(diff, &[]) }

fn stamp_only_with(diff: &ElementDiff, extra: &[String]) -> bool {
    !diff.is_unchanged()
        && diff.type_changed.is_none()
        && diff.owner_changed.is_none()
        && diff.members.is_none()
        && !diff.opaque
        && !diff.attributes.is_empty()
        && diff.attributes.iter().all(|name| {
            e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES.contains(&name.as_str())
                || extra.iter().any(|allowed| allowed == name.as_str())
        })
}

fn placement_stamp_shape(diff: &ElementDiff) -> String {
    let mut label = String::from("摆放");
    for stamp in e3d_model::element_diff::PLACEMENT_STAMP_ATTRIBUTES {
        if diff.attributes.iter().any(|name| name == stamp) {
            label.push_str(" + ");
            label.push_str(stamp);
        }
    }
    label
}

fn anonymize_refnos(reason: &str) -> String {
    reason
        .split(' ')
        .map(|token| {
            let core = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            let looks_like_refno = core.chars().any(|c| c == '/' || c == '_')
                && core.chars().any(|c| c.is_ascii_digit())
                && core
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '/' || c == '_');
            if looks_like_refno {
                token.replacen(core, "#", 1)
            } else {
                token.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

mod part1;
mod part2;
mod part3;
