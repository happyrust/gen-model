use aios_surreal_compat::TakeSerde;
use aios_core::SUL_DB;
use futures::StreamExt as _;
use surrealdb::Surreal;
use surrealdb::engine::any::Any;

pub(crate) const SUBTREE_QUERY_BATCH: usize = 256;
const READ_QUERY_CONCURRENCY: usize = 8;
const LANE_READS_AT: usize = 32;

#[derive(Clone, Copy)]
pub(crate) enum ReadVia<'a> {
    Connection(&'a Surreal<Any>),
    Durable,
}

impl<'a> ReadVia<'a> {
    pub(crate) fn connection(self) -> &'a Surreal<Any> {
        match self {
            Self::Connection(db) => db,
            Self::Durable => &SUL_DB,
        }
    }
}

pub(crate) async fn read_in_order(
    via: ReadVia<'_>,
    statements: Vec<String>,
    mut absorb: impl FnMut(usize, Result<surrealdb::IndexedResults, surrealdb::Error>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let lanes = match via {
        ReadVia::Durable if statements.len() >= LANE_READS_AT => {
            crate::store_ops::model_write_lanes::lanes().await
        }
        _ => None,
    };
    let lane_error =
        read_in_order_on(via.connection(), lanes.as_deref(), &statements, &mut absorb).await?;
    if let (Some(lanes), Some(error)) = (&lanes, lane_error) {
        crate::store_ops::model_write_lanes::retire(lanes, &error);
        log::warn!("[只读查询] 写道上没读完，剩下的改在共享连接上读了: {error:#}");
    }
    Ok(())
}

async fn read_in_order_on(
    db: &Surreal<Any>,
    lanes: Option<&crate::store_ops::model_write_lanes::WriteLanes>,
    statements: &[String],
    absorb: &mut impl FnMut(usize, Result<surrealdb::IndexedResults, surrealdb::Error>) -> anyhow::Result<()>,
) -> anyhow::Result<Option<anyhow::Error>> {
    let mut done = 0;
    let mut lane_error = None;
    if let Some(lanes) = lanes {
        for batch in statements.chunks(lanes.read_batch_len()) {
            match lanes.read_batch(batch).await {
                Ok(responses) => {
                    for response in responses {
                        absorb(done, Ok(response))?;
                        done += 1;
                    }
                }
                Err(error) => {
                    lane_error = Some(error);
                    break;
                }
            }
        }
    }
    let mut pending = Vec::with_capacity(statements.len() - done);
    for sql in &statements[done..] {
        pending.push(async move { db.query(sql.as_str()).await });
    }
    let mut answered = futures::stream::iter(pending).buffered(READ_QUERY_CONCURRENCY);
    while let Some(response) = answered.next().await {
        absorb(done, response)?;
        done += 1;
    }
    Ok(lane_error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_reads_borrow_the_lanes_only_for_durable_reads_with_enough_statements() {
        let source = include_str!("read_via.rs")
            .replace("\r\n", "\n")
            .split_once("\n#[cfg(test)]")
            .expect("测试在生产代码之后").0.to_owned();
        let entry = source
            .split_once("pub(crate) async fn read_in_order(")
            .expect("read_in_order")
            .1
            .split_once("\n}\n")
            .expect("read_in_order ends").0;
        let asked = entry
            .find("ReadVia::Durable if statements.len() >= LANE_READS_AT =>")
            .expect("持久层、语句够多才问有没有写道");
        let lanes_at = entry
            .find("model_write_lanes::lanes().await")
            .expect("问写道");
        let retire_at = entry
            .find("model_write_lanes::retire(lanes, &error)")
            .expect("写道上出过错就收掉");
        assert!(asked < lanes_at && lanes_at < retire_at, "{entry}");
        assert_eq!(LANE_READS_AT, 32);
        assert_eq!(
            source.matches(".buffered(").count(),
            1,
            "同时在飞几句只在 read_in_order_on 一处定"
        );
    }
    async fn mem_db() -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem:// 需要 kv-mem feature");
        db.use_ns("helper").use_db("read_via").await.unwrap();
        db
    }

    #[tokio::test]
    async fn bulk_reads_come_back_in_order_and_fall_back_to_the_shared_connection_mid_way() {
        use crate::store_ops::model_write_lanes::WriteLanes;

        // 两只互不相通的库：同名函数在「写道」那只回 lane、在「共享」那只回 shared；`only_shared` 只有共享那只认得。
        let shared = mem_db().await;
        shared
            .query(
                "DEFINE FUNCTION fn::origin() { RETURN 'shared'; };
                 DEFINE FUNCTION fn::only_shared() { RETURN 'shared-only'; };",
            )
            .await
            .unwrap()
            .check()
            .unwrap();
        let lane_db = mem_db().await;
        lane_db
            .query("DEFINE FUNCTION fn::origin() { RETURN 'lane'; };")
            .await
            .unwrap()
            .check()
            .unwrap();
        let lanes = WriteLanes::from_connections(vec![lane_db.clone(), lane_db]);
        assert_eq!(lanes.read_batch_len(), 8, "两条写道、一批四轮");

        async fn origins(
            db: &Surreal<Any>,
            lanes: Option<&WriteLanes>,
            statements: &[String],
        ) -> (Vec<String>, Option<anyhow::Error>) {
            let mut seen = Vec::new();
            let mut absorb = |index: usize,
                              response: Result<surrealdb::IndexedResults, surrealdb::Error>|
             -> anyhow::Result<()> {
                assert_eq!(index, seen.len(), "按发出的顺序、每句一次");
                let origin: Option<String> = response?.check()?.take_serde(0)?;
                seen.push(origin.unwrap_or_default());
                Ok(())
            };
            let lane_error = read_in_order_on(db, lanes, statements, &mut absorb)
                .await
                .unwrap();
            (seen, lane_error)
        }

        let plain = vec!["RETURN fn::origin();".to_owned(); 20];
        let (seen, lane_error) = origins(&shared, None, &plain).await;
        assert_eq!(seen, vec!["shared"; 20]);
        assert!(lane_error.is_none());
        let (seen, lane_error) = origins(&shared, Some(&lanes), &plain).await;
        assert_eq!(seen, vec!["lane"; 20]);
        assert!(lane_error.is_none());

        let mut mixed = plain.clone();
        mixed[10] = "RETURN fn::only_shared();".to_owned();
        let (seen, lane_error) = origins(&shared, Some(&lanes), &mixed).await;
        let mut expected = vec!["lane"; 8];
        expected.extend(["shared"; 12]);
        expected[10] = "shared-only";
        assert_eq!(seen, expected);
        let lane_error = lane_error.expect("写道上的错带回给调用方");
        assert!(
            format!("{lane_error:#}").contains("only_shared"),
            "{lane_error:#}"
        );
        let broken = vec!["RETURN 1;".to_owned(), "THROW 'no such row';".to_owned()];
        let mut failures = 0;
        let mut tolerant = |_: usize,
                            response: Result<surrealdb::IndexedResults, surrealdb::Error>|
         -> anyhow::Result<()> {
            if response.and_then(surrealdb::IndexedResults::check).is_err() {
                failures += 1;
            }
            Ok(())
        };
        read_in_order_on(&shared, None, &broken, &mut tolerant)
            .await
            .unwrap();
        assert_eq!(failures, 1);
    }
}
