//! 生成覆盖对齐 · 阶段 2 的 catch-all 观测（`docs/plans/generation-coverage-align.md`）。
//! dabacon 字典认定为几何的 noun = `primitive ∪ geomset ∪ extrusion`（当前快照 395 个），

use aios_core::{RefnoEnum, SUL_DB};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};

/// 开关环境变量；与 `AIOS_CATA_CLOSURE_MODE` 同款「默认 Off + opt-in」。
const ENV_KEY: &str = "AIOS_GEOM_COVERAGE_AUDIT";

/// 单条 noun 统计语句里最多带多少个 pe 记录 id，避免语句过长。
const NOUN_LOOKUP_CHUNK: usize = 2000;

/// 每个分段最多回查多少个命中元素；超出只统计前 N 个并标记截断，防止观测拖慢生成。
const MAX_LOOKUP_PER_SEGMENT: usize = 50_000;

#[derive(Debug, Deserialize)]
struct NounCountRow {
    noun: String,
    cnt: usize,
}

/// 本进程累计的「名单外几何 noun → 命中元素数」。
fn counters() -> &'static Mutex<BTreeMap<String, usize>> {
    static COUNTS: OnceLock<Mutex<BTreeMap<String, usize>>> = OnceLock::new();
    COUNTS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// 观测是否开启。
pub fn audit_enabled() -> bool {
    match std::env::var(ENV_KEY) {
        Ok(v) => {
            let v = v.trim().to_ascii_lowercase();
            matches!(v.as_str(), "on" | "1" | "true" | "yes")
        }
        Err(_) => false,
    }
}

/// dict 认几何、却不在任何生成路由/覆盖名单里的 noun（与缺口清单同一口径）。
fn uncovered_nouns() -> &'static [String] {
    static UNCOVERED: OnceLock<Vec<String>> = OnceLock::new();
    UNCOVERED
        .get_or_init(|| {
            let clf = crate::noun_dict::default_noun_classifier();
            crate::noun_dict::uncovered_geometry_nouns(clf)
                .into_iter()
                .collect()
        })
        .as_slice()
}

fn fmt_counts(counts: &BTreeMap<String, usize>) -> String {
    let mut pairs: Vec<(&String, &usize)> = counts.iter().collect();
    pairs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    pairs
        .iter()
        .map(|(noun, cnt)| format!("{noun}={cnt}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 按 noun 聚合一批元素；分块下发避免单条语句过长。
async fn count_by_noun(refnos: &[RefnoEnum]) -> anyhow::Result<BTreeMap<String, usize>> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for chunk in refnos.chunks(NOUN_LOOKUP_CHUNK) {
        let ids = chunk
            .iter()
            .map(|r| r.to_pe_key())
            .collect::<Vec<_>>().join(",");
        let sql = format!("select noun, count() as cnt from [{ids}] group by noun");
        let rows = SUL_DB
            .query(sql)
            .await
            .map_err(|e| anyhow::anyhow!("query noun histogram failed: {e}"))?
            .take::<Vec<NounCountRow>>(0)
            .map_err(|e| anyhow::anyhow!("decode noun histogram failed: {e}"))?;
        for row in rows {
            let noun = row.noun.trim().to_ascii_uppercase();
            if noun.is_empty() {
                continue;
            }
            *counts.entry(noun).or_default() += row.cnt;
        }
    }
    Ok(counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_domain::generation_root::{
        GenerationNode, configured_delivery_unit_types, resolve_element_generation_root,
    };
    use crate::e3d_direct::primitives::pe_thing_to_refno;
    use std::collections::{BTreeSet, HashMap, HashSet};
    use surrealdb::sql::Thing;

    #[derive(Deserialize)]
    struct PeAuditRow {
        id: Thing,
        #[serde(default)]
        owner: Option<Thing>,
        noun: String,
        #[serde(default)]
        name: String,
    }

    #[test]
    fn uncovered_nouns_exclude_routed_geometry() {
        let nouns = uncovered_nouns();
        if nouns.is_empty() {
            return; // 无内嵌字典的环境软跳过
        }
        assert!(
            !nouns.iter().any(|n| n == "BOX"),
            "BOX 已在 prim 路由名单内"
        );
        assert!(
            nouns.iter().any(|n| n == "POINSP"),
            "POINSP 属名单外几何，应被观测覆盖"
        );
    }

    #[test]
    fn counts_are_rendered_by_descending_hit_count() {
        let counts = BTreeMap::from([("AIDLIN".to_string(), 3), ("POINSP".to_string(), 42), ("HPLATE".to_string(), 42),]);
        assert_eq!(fmt_counts(&counts), "HPLATE=42, POINSP=42, AIDLIN=3");
    }

}
