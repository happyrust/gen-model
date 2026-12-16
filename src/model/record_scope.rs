//! 模型记录接口与空间查询共用的只读作用域。按库路由和当前回执确定读取来源。

use std::time::Duration;

use aios_core::{RefU64, RefnoEnum};
use e3d_io::refno::RefNo;

use crate::model::memory_store::{ModelMemoryStore, ProjectionScope};
use crate::model::read_pool::{self, ReadReport, ReadVia};
use crate::model::record_reader::{self, RecordWindow, ShadowedRoots};
use crate::model_domain::model_read_route::ModelReadRoute;

/// `/model/records` 把一个请求节点展开成的一次读（[`expand_requested_roots`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordRead {
    /// 整根：投影里有回执就读投影，否则冷读库。
    Root(RefNo),
    /// 投影里 `root` 这一根名下、`node` 以下的记录。
    UnderNode { root: RefNo, node: RefNo },
    /// 库上 `node` 名下、不在 `shadowed` 这些根名下的行（GitHub #407）。
    DurableOutside {
        node: RefNo,
        shadowed: Vec<RefNo>,
    },
}

impl RecordRead {
    pub fn projection_root(&self) -> Option<RefNo> {
        match self {
            Self::Root(root) | Self::UnderNode { root, .. } => Some(*root),
            Self::DurableOutside { .. } => None,
        }
    }
}

/// 每个请求节点展成要做的几次读，连同回读过持久层的请求节点名字。
pub fn expand_requested_roots(
    route: &ModelReadRoute,
    roots: &[String],
    parsed_roots: &[RefNo],
    has_receipt: impl Fn(RefNo) -> bool,
    receipt_roots_under: impl Fn(RefNo) -> Vec<RefNo>,
    receipt_root_above: impl Fn(RefNo) -> Option<RefNo>,
) -> (Vec<(String, Vec<RecordRead>)>, Vec<String>) {
    let durable_fallback = route.allows_durable_fallback();
    let mut durable_fallback_roots: Vec<String> = Vec::new();
    let mut expanded_roots = Vec::with_capacity(roots.len());
    for (name, root) in roots.iter().zip(parsed_roots) {
        let pieces = if route.is_database() || has_receipt(*root) {
            vec![RecordRead::Root(*root)]
        } else if let Some(generation_root) = receipt_root_above(*root) {
            vec![RecordRead::UnderNode {
                root: generation_root,
                node: *root,
            }]
        } else {
            let under = receipt_roots_under(*root);
            let mut pieces = Vec::with_capacity(under.len() + 1);
            if durable_fallback {
                durable_fallback_roots.push(name.clone());
                pieces.push(if under.is_empty() {
                    RecordRead::Root(*root)
                } else {
                    RecordRead::DurableOutside {
                        node: *root,
                        shadowed: under.clone(),
                    }
                });
            }
            pieces.extend(under.into_iter().map(RecordRead::Root));
            pieces
        };
        expanded_roots.push((name.clone(), pieces));
    }
    (expanded_roots, durable_fallback_roots)
}

/// 同一批次中的所有读取共用投影回执判据。持久读取必须让开已经被回执覆盖的根。
pub(crate) fn current_record_reads(
    route: &ModelReadRoute,
    roots: &[String],
    parsed_roots: &[RefNo],
) -> (Vec<(String, Vec<RecordRead>)>, Vec<String>) {
    let store = ModelMemoryStore::global();
    let scope = ProjectionScope::Current;
    expand_requested_roots(
        route,
        roots,
        parsed_roots,
        |root| store.receipt(scope, root).is_some(),
        |root| store.receipt_roots_under(scope, root),
        |root| store.receipt_root_above(scope, root),
    )
}

pub async fn load_model_record_window(
    piece: &RecordRead,
    skip: usize,
    limit: usize,
) -> anyhow::Result<(RecordWindow, ReadReport)> {
    let refno_of = |node: &RefNo| RefnoEnum::from(RefU64::from_two_nums(node.word0, node.word1));
    match piece {
        RecordRead::UnderNode { root, node } => {
            let store = ModelMemoryStore::global();
            let records = record_reader::overlay_records_under_node(store, *root, *node)?;
            Ok((
                record_reader::slice_model_records(records, skip, limit),
                ReadReport {
                    via: ReadVia::Memory,
                    waited: Duration::ZERO,
                },
            ))
        }
        RecordRead::Root(root) => {
            let refno = refno_of(root);
            read_pool::model_records_window(refno, skip, limit).await
        }
        RecordRead::DurableOutside { node, shadowed } => {
            let refno = refno_of(node);
            let shadowed = ShadowedRoots::new(shadowed.iter().copied());
            read_pool::model_records_outside_window(refno, &shadowed, skip, limit).await
        }
    }
}
