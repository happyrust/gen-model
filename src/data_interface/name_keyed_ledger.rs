//! 名称口径（ADR-098）在数据库一侧要读的东西，全部只读：
//!
//! - 别的库里的同名元素（`pe` 表）：名称口径只在同一个库里配对，别的库里同名只提示。
//!
//! 名称一律用绑定参数传，不拼进语句。

use aios_core::pdms_types::RefnoEnum;
use anyhow::Context;
use serde::Deserialize;
use surrealdb::{Surreal, engine::any::Any};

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
    dbnum: Option<i64>,
}

/// 别的库（`dbnum` 之外）里现在叫这些名称、没有软删的元素，按名称、库号、参考号排。
pub async fn same_name_elsewhere(
    db: &Surreal<Any>,
    dbnum: u32,
    names: &[String],
) -> anyhow::Result<Vec<SameNameElsewhere>> {
    let mut out = Vec::new();
    for chunk in names.chunks(NAME_LOOKUP_CHUNK) {
        let rows: Vec<PeNameRow> = db
            .query(
                "SELECT id, name, dbnum FROM pe WHERE name IN $names AND dbnum != $dbnum \
                 AND deleted != true;",
            )
            .bind(("names", chunk.to_vec()))
            .bind(("dbnum", i64::from(dbnum)))
            .await
            .context("查别的库里的同名元素传输失败")?
            .check()
            .context("查别的库里的同名元素语句失败")?
            .take(0)
            .context("解别的库里的同名元素")?;
        for row in rows {
            let (Some(name), Some(other)) = (row.name, row.dbnum) else {
                continue;
            };
            out.push(SameNameElsewhere {
                name,
                dbnum: u32::try_from(other).unwrap_or_default(),
                refno: row.id.refno().to_pdms_str(),
            });
        }
    }
    out.sort_by(|x, y| {
        (x.name.as_str(), x.dbnum, x.refno.as_str()).cmp(&(y.name.as_str(), y.dbnum, y.refno.as_str()))
    });
    Ok(out)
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
             CREATE pe:24382_9 SET noun = 'BOX', name = \"/X'Q\", dbnum = 7998;",
        )
        .await
        .expect("seed transport")
        .check()
        .expect("seed");
        let found = same_name_elsewhere(
            &db,
            8000,
            &[
                "/AIOS-SUITE-EQ-A".to_string(),
                "/AIOS-SUITE-EQ-B".to_string(),
                "/X'Q".to_string(),
            ],
        )
        .await
        .expect("lookup");
        assert_eq!(
            found,
            vec![
                SameNameElsewhere {
                    name: "/AIOS-SUITE-EQ-A".to_string(),
                    dbnum: 7998,
                    refno: "24382/7".to_string(),
                },
                SameNameElsewhere {
                    name: "/X'Q".to_string(),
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
}
