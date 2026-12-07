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
    mut absorb: impl FnMut(usize, Result<surrealdb::Response, surrealdb::Error>) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let lanes = match via {
        ReadVia::Durable if statements.len() >= LANE_READS_AT => {
            crate::fast_model::model_write_lanes::lanes().await
        }
        _ => None,
    };
    let lane_error =
        read_in_order_on(via.connection(), lanes.as_deref(), &statements, &mut absorb).await?;
    if let (Some(lanes), Some(error)) = (&lanes, lane_error) {
        crate::fast_model::model_write_lanes::retire(lanes, &error);
        log::warn!("[只读查询] 写道上没读完，剩下的改在共享连接上读了: {error:#}");
    }
    Ok(())
}

async fn read_in_order_on(
    db: &Surreal<Any>,
    lanes: Option<&crate::fast_model::model_write_lanes::WriteLanes>,
    statements: &[String],
    absorb: &mut impl FnMut(usize, Result<surrealdb::Response, surrealdb::Error>) -> anyhow::Result<()>,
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
}
