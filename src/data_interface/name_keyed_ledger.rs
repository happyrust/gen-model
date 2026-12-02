//! 名称口径（ADR-098）在数据库一侧要读的东西，全部只读：
//!
//! - 别的库里的同名元素（`pe` 表）：名称口径只在同一个库里配对，别的库里同名只提示；
//! - 缺省入口（#137）的两张台账：提资版本记录（`datacenter_version`，rs-server 写）与交付删除记录（`datacenter_delete`）。
//!
//! 名称、库号一律用绑定参数传，不拼进语句。

use std::collections::HashMap;

use aios_core::pdms_types::RefnoEnum;
use anyhow::Context;
use serde::Deserialize;
use surrealdb::{Surreal, engine::any::Any};

use crate::fast_model::name_diff::Key;
use crate::fast_model::name_diff_published::{DeleteRef, PublishedLedger, VersionRecord};
use crate::fast_model::name_diff_source::SameNameElsewhere;

/// 一次问几个名称。
const NAME_LOOKUP_CHUNK: usize = 200;
/// 最多查几个名称；再多的不查，由调用方记一条告警。
pub const MAX_NAMES_ELSEWHERE: usize = 1000;

#[derive(Debug, Deserialize)]
struct PeNameRow {
    id: RefnoEnum,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    noun: Option<String>,
    #[serde(default)]
    dbnum: Option<i64>,
}

/// 别的库（`dbnum` 之外）里现在叫这些（名称, 类型）、没有软删的元素，按名称、类型、库号、参考号排。
pub async fn same_name_elsewhere(
    db: &Surreal<Any>,
    dbnum: u32,
    targets: &[(String, String)],
) -> anyhow::Result<Vec<SameNameElsewhere>> {
    use std::collections::{BTreeSet, HashSet};

    let wanted: HashSet<(&str, &str)> = targets
        .iter()
        .map(|(name, noun)| (name.as_str(), noun.as_str()))
        .collect();
    let names: Vec<String> = targets
        .iter()
        .map(|(name, _)| name.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut out = Vec::new();
    for chunk in names.chunks(NAME_LOOKUP_CHUNK) {
        let rows: Vec<PeNameRow> = db
            .query(
                "SELECT id, name, noun, dbnum FROM pe WHERE name IN $names AND dbnum != $dbnum \
                 AND deleted != true;",
            )
            .bind(("names", chunk.to_vec()))
            .bind(("dbnum", i64::from(dbnum)))
            .await
            .context("查别的库里的同名同类型元素传输失败")?
            .check()
            .context("查别的库里的同名同类型元素语句失败")?
            .take(0)
            .context("解别的库里的同名同类型元素")?;
        for row in rows {
            let (Some(name), Some(noun), Some(other)) = (row.name, row.noun, row.dbnum) else {
                continue;
            };
            if !wanted.contains(&(name.as_str(), noun.as_str())) {
                continue;
            }
            out.push(SameNameElsewhere {
                name,
                noun,
                dbnum: u32::try_from(other).unwrap_or_default(),
                refno: row.id.refno().to_pdms_str(),
            });
        }
    }
    out.sort_by(|x, y| {
        (x.name.as_str(), x.noun.as_str(), x.dbnum, x.refno.as_str()).cmp(&(
            y.name.as_str(),
            y.noun.as_str(),
            y.dbnum,
            y.refno.as_str(),
        ))
    });
    Ok(out)
}

#[derive(Debug, Deserialize)]
struct VersionRow {
    id: RefnoEnum,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    published_sesno: Option<serde_json::Value>,
    #[serde(default)]
    published_fingerprint: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct DeleteRow {
    refno: RefnoEnum,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, rename = "type")]
    noun: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

/// 会话号的几种存法：整数、整数值的浮点（`math::max` 回的）、数字串。别的都当没有。
fn sesno_of(value: &serde_json::Value) -> Option<u32> {
    match value {
        serde_json::Value::Number(number) => number
            .as_u64()
            .or_else(|| number.as_f64().filter(|f| f.fract() == 0.0 && *f >= 0.0).map(|f| f as u64))
            .and_then(|sesno| u32::try_from(sesno).ok()),
        serde_json::Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn key_of(refno: aios_core::pdms_types::RefU64) -> Key {
    ((refno.0 >> 32) as u32, refno.0 as u32)
}

fn dbno_of(key: Key) -> u32 {
    e3d_io::refno::RefNo::new(key.0, key.1).dbno()
}

/// 缺省入口的两张台账：这个库的版本记录（按参考号）与交付删除记录。版本记录表没有库号一列，整表读出后按参考号算出的库号筛。
/// 表还不存在（从没提资过的新库）时两样都是空的。
pub async fn read_published_ledger(db: &Surreal<Any>, dbnum: u32) -> anyhow::Result<PublishedLedger> {
    let mut response = db
        .query("SELECT id, status, published_sesno, published_fingerprint FROM datacenter_version;")
        .query("SELECT refno, name, type, reason FROM datacenter_delete WHERE dbnum = $dbnum;")
        .bind(("dbnum", i64::from(dbnum)))
        .await
        .context("读提资版本记录与交付删除记录传输失败")?
        .check()
        .context("读提资版本记录与交付删除记录语句失败")?;
    let versions: Vec<VersionRow> = response.take(0).context("解 datacenter_version 行")?;
    let deletes: Vec<DeleteRow> = response.take(1).context("解 datacenter_delete 行")?;
    let mut ledger = PublishedLedger {
        versions: HashMap::new(),
        deletes: Vec::new(),
    };
    for row in versions {
        let refno = key_of(row.id.refno());
        if dbno_of(refno) != dbnum {
            continue;
        }
        ledger.versions.insert(
            refno,
            VersionRecord {
                refno,
                status: row.status,
                published_sesno: row.published_sesno.as_ref().and_then(sesno_of),
                fingerprint_sesno: row
                    .published_fingerprint
                    .as_ref()
                    .and_then(|fingerprint| fingerprint.get("max_sesno"))
                    .and_then(sesno_of),
            },
        );
    }
    for row in deletes {
        ledger.deletes.push(DeleteRef {
            refno: key_of(row.refno.refno()),
            name: row.name.unwrap_or_default(),
            noun: row.noun.unwrap_or_default(),
            reason: row.reason.unwrap_or_default(),
        });
    }
    ledger.deletes.sort_by_key(|record| record.refno);
    Ok(ledger)
}

#[cfg(test)]
mod tests {
    use super::*;
    use surrealdb::engine::any::connect;

    pub(crate) async fn mem(db_name: &str) -> Surreal<Any> {
        let db = connect("mem://").await.expect("mem boots");
        db.use_ns("name_keyed").use_db(db_name).await.expect("use db");
        db
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn same_name_elsewhere_skips_own_db_and_soft_deleted() {
        let db = mem("elsewhere").await;
        db.query(
            "CREATE pe:24384_1 SET noun = 'EQUI', name = '/AIOS-SUITE-EQ-A', dbnum = 8000;\n\
             CREATE pe:24382_7 SET noun = 'EQUI', name = '/AIOS-SUITE-EQ-A', dbnum = 7998;\n\
             CREATE pe:24382_8 SET noun = 'EQUI', name = '/AIOS-SUITE-EQ-B', dbnum = 7998, deleted = true;\n\
             CREATE pe:24382_9 SET noun = 'BOX', name = \"/X'Q\", dbnum = 7998;\n\
             CREATE pe:24382_10 SET noun = 'BRAN', name = '/SAME-NAME-DIFF-TYPE', dbnum = 7998;",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seed");
        let found = same_name_elsewhere(
            &db,
            8000,
            &[
                ("/AIOS-SUITE-EQ-A".to_string(), "EQUI".to_string()),
                ("/AIOS-SUITE-EQ-B".to_string(), "EQUI".to_string()),
                ("/X'Q".to_string(), "BOX".to_string()),
                ("/X'Q".to_string(), "EQUI".to_string()),
                ("/SAME-NAME-DIFF-TYPE".to_string(), "EQUI".to_string()),
            ],
        )
        .await
        .expect("lookup");
        assert_eq!(
            found,
            vec![
                SameNameElsewhere {
                    name: "/AIOS-SUITE-EQ-A".to_string(),
                    noun: "EQUI".to_string(),
                    dbnum: 7998,
                    refno: "24382/7".to_string(),
                },
                SameNameElsewhere {
                    name: "/X'Q".to_string(),
                    noun: "BOX".to_string(),
                    dbnum: 7998,
                    refno: "24382/9".to_string(),
                },
            ]
        );
        assert!(
            same_name_elsewhere(&db, 8000, &[]).await.expect("empty").is_empty(),
            "空名单不发查询"
        );
    }

    /// 缺省入口的台账（#137）：只取这个库的版本记录；「提资时的会话号」与指纹里的会话号各自解出；
    /// 交付删除记录按库筛。表不存在时为空；读完两张表的行数不变（只读）。
    #[tokio::test(flavor = "multi_thread")]
    async fn published_ledger_reads_this_db_only_and_never_writes() {
        let db = mem("ledger").await;
        let empty = read_published_ledger(&db, 8000).await.expect("fresh db");
        assert!(empty.versions.is_empty() && empty.deletes.is_empty());

        db.query(
            "UPSERT datacenter_version:24384_1 CONTENT { status: 'Insert', published_sesno: 120, \
               published_fingerprint: { max_sesno: 100, live_count: 3 } };\n\
             UPSERT datacenter_version:24384_2 CONTENT { status: 'Modify', \
               published_fingerprint: { max_sesno: 101.0, live_count: 1 } };\n\
             UPSERT datacenter_version:24384_3 CONTENT { status: 'Insert' };\n\
             UPSERT datacenter_version:24382_9 CONTENT { status: 'Insert', published_sesno: 5 };\n\
             CREATE datacenter_delete:24384_7 CONTENT { refno: pe:24384_7, name: '/OLD', type: 'BRAN', \
               dbnum: 8000, sesno: 99, reason: 'deleted' };\n\
             CREATE datacenter_delete:24382_8 CONTENT { refno: pe:24382_8, name: '/ELSEWHERE', type: 'BRAN', \
               dbnum: 7998, sesno: 3, reason: 'renamed' };",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seed");
        let ledger = read_published_ledger(&db, 8000).await.expect("ledger");
        let mut versions: Vec<_> = ledger.versions.values().cloned().collect();
        versions.sort_by_key(|record| record.refno);
        assert_eq!(
            versions
                .iter()
                .map(|record| (record.refno, record.published_sesno, record.fingerprint_sesno))
                .collect::<Vec<_>>(),
            vec![
                ((24384, 1), Some(120), Some(100)),
                ((24384, 2), None, Some(101)),
                ((24384, 3), None, None),
            ],
            "24382_9 属于 7998 库，不要"
        );
        assert_eq!(
            ledger.deletes,
            vec![DeleteRef {
                refno: (24384, 7),
                name: "/OLD".to_string(),
                noun: "BRAN".to_string(),
                reason: "deleted".to_string(),
            }]
        );
        let counts: Vec<serde_json::Value> = db
            .query("SELECT count() AS n FROM datacenter_version GROUP ALL; SELECT count() AS n FROM datacenter_delete GROUP ALL;")
            .await
            .expect("count transport")
            .take(0)
            .expect("count");
        assert_eq!(counts[0]["n"], 4, "只读");
    }
}
