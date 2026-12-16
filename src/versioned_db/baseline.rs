//! 基线写者的渲染半边：把 [`BaselineChunk`]（e3d-io 退化窗口流出的一块 `Add`）渲成
//! 有界队列里的写者消息——**每条消息就是一笔完整事务**。
//! 出处：`docs/plans/2026-09-04-legacy-parser-retirement-endgame-plan.md` §2 / B8.3；
//! * **行形状与语句形状都与增量路同一份**（`element_batch`：`pe` / `<NOUN>` / `ATT_UDA` / `pe_owner`，
//!   每表一条 `INSERT IGNORE INTO … [..]`），宪法 II 从「行形状一份」扩到「语句形状一份」。
//!   同一个 dbnum（`replace_dbs = false`），靠的就是「已有行赢」：叶子 extract 里正在改的
//! * 事务切块按 `tx_limits`（默认 2 MiB / 5000 行 / 1000 元素）；`DbOption::pe_chunk / att_chunk` 不再参与切块。
//! * 编排半边（收集 → 队列 → 单写者 → 闭包 → 清库）在 [`super::baseline_ingest`]。

use aios_surreal_compat::TakeSerde;
use aios_core::RefU64;

use crate::e3d_direct::e3d_collector::BaselineChunk;
use crate::e3d_direct::ele_ops::{ElementRows, UdaKeyMap};
use crate::store_ops::element_batch::{
    BatchItem, ElementBatchReport, WriteMode, render_item_transactions_with_limits,
};
use aios_increment::tx_limits::DataTxLimits;
use crate::options::data_tx_limits;

/// Resolve a baseline input before crossing a spawned parser boundary.
pub(crate) fn source_for_file(
    path: &std::path::Path,
    target: Option<u32>,
    active: Option<&aios_e3d_record::frozen_source::FrozenSource>,
) -> anyhow::Result<aios_e3d_record::frozen_source::FrozenSource> {
    use aios_e3d_record::frozen_source::FrozenSource;
    if let Some(active) = active {
        if active.matches_path(path) {
            anyhow::ensure!(
                target.is_none_or(|session| session == active.target_sesno()),
                "baseline target differs from active frozen file round"
            );
            return active.reopen_verified();
        }
    }
    match target {
        Some(session) => FrozenSource::capture_at(path, session),
        None => FrozenSource::capture(path),
    }
}

/// 一块基线元素 → 若干笔事务 SQL（`Fresh`：只 `INSERT IGNORE`，已有行赢）。
pub fn render_baseline_batches(
    chunk: &BaselineChunk,
    dbnum: i32,
    uda_keys: &UdaKeyMap,
) -> anyhow::Result<(Vec<String>, ElementBatchReport)> {
    render_baseline_batches_with_limits(chunk, dbnum, uda_keys, data_tx_limits())
}

/// [`render_baseline_batches`] 的显式上限形态（测试把元素上限压小看切块）。
pub fn render_baseline_batches_with_limits(
    chunk: &BaselineChunk,
    dbnum: i32,
    uda_keys: &UdaKeyMap,
    limits: DataTxLimits,
) -> anyhow::Result<(Vec<String>, ElementBatchReport)> {
    render_baseline_batches_into(chunk, dbnum, uda_keys, limits, None)
}

/// 同 [`render_baseline_batches`]，顺手把每个元素在层级里的位置追加进 `hierarchy`（入库时直接写 `tree_idx` 用）。
pub(crate) fn render_baseline_batches_collecting(
    chunk: &BaselineChunk,
    dbnum: i32,
    uda_keys: &UdaKeyMap,
    hierarchy: &mut Vec<crate::store_ops::tree_idx::Element>,
) -> anyhow::Result<(Vec<String>, ElementBatchReport)> {
    render_baseline_batches_into(chunk, dbnum, uda_keys, data_tx_limits(), Some(hierarchy))
}

fn render_baseline_batches_into(
    chunk: &BaselineChunk,
    dbnum: i32,
    uda_keys: &UdaKeyMap,
    limits: DataTxLimits,
    mut hierarchy: Option<&mut Vec<crate::store_ops::tree_idx::Element>>,
) -> anyhow::Result<(Vec<String>, ElementBatchReport)> {
    let items = chunk
        .elements
        .iter()
        .map(|(sesno, element)| {
            let rows =
                ElementRows::render(element, &element_id(element), dbnum, *sesno, uda_keys);
            if let Some(hierarchy) = hierarchy.as_deref_mut() {
                hierarchy.extend(crate::store_ops::tree_idx::Element::from_pe(rows.pe()));
            }
            BatchItem::Rows { rows, is_add: false, old_noun: None, dependency: false, }
        })
        .collect::<Vec<_>>();
    render_item_transactions_with_limits(&items, dbnum, WriteMode::Fresh, limits)
}

/// 行 id 与增量路同一口径：`PersistElementChange::id` 用 `refno.to_string()`，
fn element_id(element: &aios_e3d_record::ele_data::EleData) -> String {
    let refno: RefU64 = element.refno;
    refno.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use aios_e3d_record::ele_data::EleData;
    use aios_core::NamedAttrValue;
    use aios_core::RefU64Vec;
    use aios_core::types::whole_attmap::ExplicitAttr;

    const DBNUM: i32 = 8000;

    /// 基线事务不带统计观测（Ref0 统计已退役，ADR-071 D6）——三轮（基线 + 两次父层补缺重放）
    #[tokio::test]
    async fn baseline_and_parent_gap_replay_keep_actual_pe_counts() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("stats").use_db("baseline").await.unwrap();
        for (sesno, numbers) in [(5, vec![1, 2]), (2, vec![2, 3]), (2, vec![2, 3])] {
            let chunk = BaselineChunk {
                elements: numbers
                    .into_iter()
                    .map(|n| (sesno, element(refu(n), refu(0), "BOX", &[])))
                    .collect(),
                ignored: Vec::new(),
            };
            for sql in batches_of(&chunk) {
                assert!(
                    !sql.contains("dbnum_info_table") && !sql.contains("$before_"),
                    "基线写块不带观测:\n{sql}"
                );
                crate::e3d_direct::pe_batch::execute_on(&db, &sql).await.unwrap();
            }
        }
        let mut result = db
            .query("SELECT count() AS n FROM pe WHERE dbnum = 8000 GROUP ALL; RETURN pe:8000_2.sesno;").await.unwrap();
        #[derive(serde::Deserialize)]
        struct Count {
            n: i64,
        }
        let pe: Vec<Count> = result.take_serde(0).unwrap();
        assert_eq!(pe[0].n, 3);
        assert_eq!(result.take_serde::<Option<i64>>(1).unwrap(), Some(5), "父层补缺重放：已有行赢（Fresh 只 INSERT IGNORE）");
    }

    fn refu(n: u64) -> RefU64 { RefU64((DBNUM as u64) << 32 | n) }

    fn element(refno: RefU64, owner: RefU64, noun: &str, children: &[RefU64]) -> EleData {
        let mut ele = EleData::default();
        ele.refno = refno;
        ele.owner = owner;
        let map = &mut ele.whole_attmap.attmap.map;
        map.insert("REFNO".into(), NamedAttrValue::RefU64Type(refno));
        map.insert("OWNER".into(), NamedAttrValue::RefU64Type(owner));
        map.insert("TYPE".into(), NamedAttrValue::StringType(noun.into()));
        map.insert("DBNUM".into(), NamedAttrValue::IntegerType(DBNUM));
        ele.children = RefU64Vec(children.to_vec());
        ele
    }

    fn batches_of(chunk: &BaselineChunk) -> Vec<String> {
        render_baseline_batches(chunk, DBNUM, &UdaKeyMap::empty())
            .unwrap()
            .0
    }

    /// 一条 `INSERT … INTO <table> [` 语句的方括号内容（一块里每表恰一条）。
    fn insert_rows<'a>(sql: &'a str, table: &str) -> Option<&'a str> {
        let needle = format!("INTO {table} [");
        let start = sql.find(&needle)? + needle.len();
        let end = sql[start..].find("] RETURN NONE;")? + start;
        Some(&sql[start..end])
    }

    /// 基线是 `Fresh`：没有任何 DELETE，也没有原地替换。
    #[test]
    fn every_element_lands_a_pe_row_and_its_noun_row() {
        let site = refu(1);
        let chunk = BaselineChunk {
            elements: vec![
                (3, element(site, refu(0), "SITE", &[refu(2), refu(3)])),
                (5, element(refu(2), site, "EQUI", &[])),
                (5, element(refu(3), site, "EQUI", &[])),
            ],
            ignored: Vec::new(),
        };
        let batches = batches_of(&chunk);
        assert_eq!(batches.len(), 1, "3 个元素装在一笔事务里");
        let sql = &batches[0];
        assert!(sql.starts_with("BEGIN TRANSACTION;"));
        assert!(!sql.contains("DELETE"), "基线只插:\n{sql}");
        assert!(
            !sql.contains("ON DUPLICATE KEY"),
            "基线不原地替换（已有行赢）:\n{sql}"
        );
        let pe = insert_rows(sql, "pe").expect("pe 行");
        assert_eq!(sql.matches("INSERT IGNORE INTO pe [").count(), 1);
        assert!(pe.contains(&format!("\"id\": pe:{site}")), "{pe}");
        assert!(
            pe.contains("\"sesno\": 3"),
            "pe.sesno 是 last-touch 会话: {pe}"
        );
        assert!(pe.contains("\"sesno\": 5"), "{pe}");
        assert_eq!(sql.matches("INSERT IGNORE INTO SITE [").count(), 1);
        let equi = insert_rows(sql, "EQUI").expect("EQUI 行");
        assert_eq!(sql.matches("INSERT IGNORE INTO EQUI [").count(), 1, "两个 EQUI 攒在同一条语句里");
        assert!(equi.contains(&format!("\"id\": \"{}\"", refu(2))), "{equi}");
        assert!(equi.contains(&format!("\"id\": \"{}\"", refu(3))), "{equi}");
        assert!(!sql.contains("ATT_UDA"), "没有 UDA 值就没有 ATT_UDA 语句");
    }

    /// `pe_owner` 边：`in = child, out = owner`，id `[owner, 槽位]`——与增量路同一份 `pe_owner_edge`，
    /// 且带 `RELATION IGNORE`（父层补缺重放叶子已写过的边时必须幂等）。
    #[test]
    fn owner_edges_point_child_to_owner_in_member_order() {
        let site = refu(1);
        let chunk = BaselineChunk {
            elements: vec![(3, element(site, refu(0), "SITE", &[refu(2), refu(3)]))],
            ignored: Vec::new(),
        };
        let batches = batches_of(&chunk);
        let sql = &batches[0];
        assert!(sql.contains("INSERT RELATION IGNORE INTO pe_owner ["), "{sql}");
        let edges = insert_rows(sql, "pe_owner").expect("有 children 就有边");
        assert_eq!(
            edges,
            format!(
                "{{ id: pe_owner:[pe:{site}, 0], in: pe:{}, out: pe:{site} }},\
                 {{ id: pe_owner:[pe:{site}, 1], in: pe:{}, out: pe:{site} }}",
                refu(2),
                refu(3)
            )
        );
    }

    #[test]
    fn batches_split_by_the_element_limit() {
        let chunk = BaselineChunk {
            elements: (10..15u64)
                .map(|n| (1, element(refu(n), refu(1), "BOX", &[])))
                .collect(),
            ignored: Vec::new(),
        };
        let limits = |elements: usize| DataTxLimits {
            elements,
            ..Default::default()
        };
        let (batches, report) =
            render_baseline_batches_with_limits(&chunk, DBNUM, &UdaKeyMap::empty(), limits(2)).unwrap();
        let per_batch = batches
            .iter()
            .map(|sql| insert_rows(sql, "BOX").unwrap().matches("\"id\": ").count())
            .collect::<Vec<_>>();
        assert_eq!(per_batch, vec![2, 2, 1]);
        assert_eq!(report.transactions, 3);
        assert_eq!(report.elements, 5);
        let (single, _) = render_baseline_batches_with_limits(&chunk, DBNUM, &UdaKeyMap::empty(), limits(0)).unwrap();
        assert_eq!(single.len(), 5, "0 视作 1，不许除零也不许整块一笔");
    }

    #[test]
    fn uda_values_produce_an_att_uda_batch() {
        use crate::e3d_direct::uda_keys::UdaDefinitionRow;
        let hash = 0x171F_AD39 + 77;
        let keys = UdaKeyMap::from_rows([UdaDefinitionRow {
            id: RefU64((24381u64 << 32) | 9),
            ukey: Some(hash as i64),
            udna: Some(":ROOM".into()),
        }]);
        let mut ele = element(refu(20), refu(1), "EQUI", &[]);
        ele.whole_attmap.uda_atts.push(ExplicitAttr {
            name: ":ROOM".into(),
            value: NamedAttrValue::StringType("A1".into()),
            is_uda: true,
            hash_val: hash,
        });
        let chunk = BaselineChunk { elements: vec![(2, ele)], ignored: Vec::new(), };
        let (batches, _) = render_baseline_batches(&chunk, DBNUM, &keys).unwrap();
        let uda = insert_rows(&batches[0], "ATT_UDA").expect("有 UDA 值就有 ATT_UDA 语句");
        assert!(uda.contains("'u': UDA:24381_9"), "{uda}");
        assert!(uda.contains(&format!("\"id\": \"{}\"", refu(20))), "{uda}");
    }

}
