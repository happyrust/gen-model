//! 可重建的逐次保存索引。只发布完整的相邻窗口，绝不从 pe 终态猜历史。
use super::*;
use aios_e3d_record::frozen_source::FrozenSource;
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use surrealdb::{Surreal, engine::any::Any};
use tokio::runtime::Handle;

mod directory;
mod store;
#[cfg(test)]
mod tests;
mod worker;
pub use worker::run;
pub(crate) use worker::wake;

#[derive(Clone)]
pub struct ChangeIndex {
    db: Surreal<Any>,
    scope: String,
    chains: Arc<std::sync::Mutex<std::collections::VecDeque<(String, Arc<Vec<SessionStamp>>)>>>,
    recent: Arc<std::sync::Mutex<std::collections::VecDeque<CachedWindow>>>,
    #[cfg(test)]
    verified_hits: Arc<std::sync::atomic::AtomicUsize>,
}

struct CachedWindow {
    source: String,
    dbnum: u32,
    manifest: Arc<Manifest>,
    rows: Option<Arc<Rows>>,
    window: String,
    bytes: usize,
}

const HOT_BYTES: usize = 16 * 1024 * 1024;
const HOT_WINDOWS: usize = 24;
const SMALL_WINDOW: usize = 512;

impl ChangeIndex {
    pub fn new(db: Surreal<Any>, project: &str, mdb: &str, namespace: &str) -> Self {
        let scope = digest(&("reference-changes-v2", project, mdb, namespace));
        Self {
            db,
            scope,
            recent: Arc::default(),
            chains: Arc::default(),
            #[cfg(test)]
            verified_hits: Arc::default(),
        }
    }

    // 文件指纹由读取方在请求前后分别核对。只共享未按水位截断的链，回退后仍按请求裁剪。
    pub(super) fn saved_chain(
        &self,
        file: &Path,
        source: &str,
    ) -> anyhow::Result<Arc<Vec<SessionStamp>>> {
        let lock = || {
            self.chains
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if let Some((_, chain)) = lock().iter().find(|(fp, _)| fp == source) {
            return Ok(chain.clone());
        }
        let chain = Arc::new(session_chain(file)?);
        if chain.len() <= 16_384
            && chain
                .iter()
                .map(|s| s.user.len() + s.comment.len())
                .sum::<usize>()
                <= 2 * 1024 * 1024
            && source_fingerprint(file)? == source
        {
            let mut recent = lock();
            recent.retain(|(fp, _)| fp != source);
            while recent.len() >= 4 {
                recent.pop_front();
            }
            recent.push_back((source.to_owned(), chain.clone()));
        }
        Ok(chain)
    }

    // 两端的稳定文件标识与会话页、索引根页共同确定窗口。同一库追加保存不使全部历史失效。
    fn window(&self, file: &Path, dbnum: u32, a: u32, b: u32) -> anyhow::Result<String> {
        let left = FrozenSource::capture_at(file, a)?;
        let right = FrozenSource::capture_at(file, b)?;
        ensure!(u32::try_from(left.dbnum())? == dbnum && right.dbnum() == left.dbnum());
        Ok(digest(&(
            &self.scope,
            dbnum,
            left.identity_digest(),
            right.identity_digest(),
        )))
    }

    // 小窗口复用完整结果。大窗口只缓存目录，按当前页的参考号读取明细。
    // 不缓存查询词、空缺窗口或当前可定位状态。跨请求复用前仍核对本次读取的源指纹。
    fn lookup(
        &self,
        file: &Path,
        dbnum: u32,
        a: u32,
        b: u32,
        q: Option<&ViewQuery>,
    ) -> anyhow::Result<Option<(String, Arc<Manifest>, Arc<Rows>)>> {
        let source = source_fingerprint(file)?;
        let get = || {
            self.recent
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let cached = get()
            .iter()
            .find(|x| {
                x.source == source && x.dbnum == dbnum && x.manifest.a == a && x.manifest.b == b
            })
            .map(|x| (x.window.clone(), x.manifest.clone(), x.rows.clone()));
        let (win, manifest, cached_rows) = match cached {
            Some(entry) => entry,
            None => {
                let win = self.window(file, dbnum, a, b)?;
                let Some(manifest) = Handle::try_current()?.block_on(async {
                    tokio::time::timeout(std::time::Duration::from_millis(750), self.manifest(&win))
                        .await?
                })?
                else {
                    return Ok(None);
                };
                ensure!(manifest.a == a && manifest.b == b);
                (win, Arc::new(manifest), None)
            }
        };
        if let Some(rows) = cached_rows {
            return Ok(Some((win, manifest, rows)));
        }
        let small = manifest.count <= SMALL_WINDOW;
        let rows = if let Some(query) = q.filter(|_| small || manifest.directory.is_none()) {
            let plain = ViewQuery::default();
            let filter = if small { &plain } else { query };
            Arc::new(Handle::try_current()?.block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    self.read_rows(&win, &manifest, filter),
                )
                .await?
            })?)
        } else {
            Arc::default()
        };
        if source_fingerprint(file)? != source {
            anyhow::bail!("查询期间设计源发生变化");
        }
        // 未升级的大窗口仍可走旧检索。不要在进程中固定旧清单，下一次读取应能发现新目录。
        if !small && manifest.directory.is_none() {
            return Ok(Some((win, manifest, rows)));
        }
        let keep = q.is_some() && small;
        let bytes = serde_json::to_vec(&*manifest)?.len()
            + if keep {
                rows.iter()
                    .map(|(e, l)| {
                        std::mem::size_of::<(Event, Link)>()
                            + e.refno.len()
                            + e.name.len()
                            + e.noun.len()
                            + l.reason.len()
                            + l.ancestors.capacity() * std::mem::size_of::<Key>()
                            + l.previous_name.as_ref().map_or(0, String::len)
                    })
                    .sum::<usize>()
            } else {
                0
            };
        if bytes <= HOT_BYTES {
            let mut guard = get();
            if let Some(pos) = guard
                .iter()
                .position(|x| x.source == source && x.window == win)
            {
                if guard[pos].rows.is_some() || !keep {
                    return Ok(Some((win, manifest, rows)));
                }
                guard.remove(pos);
            }
            let mut size = guard.iter().map(|x| x.bytes).sum::<usize>();
            while guard.len() >= HOT_WINDOWS || size + bytes > HOT_BYTES {
                if let Some(old) = guard.pop_front() {
                    size -= old.bytes;
                } else {
                    break;
                }
            }
            guard.push_back(CachedWindow {
                source,
                dbnum,
                manifest: manifest.clone(),
                rows: keep.then(|| rows.clone()),
                window: win.clone(),
                bytes,
            });
        }
        Ok(Some((win, manifest, rows)))
    }

    pub(super) fn range_sites(
        &self,
        file: &Path,
        dbnum: u32,
        chain: &[SessionStamp],
    ) -> anyhow::Result<Option<Vec<Site>>> {
        let end = chain.len() - 1;
        let Some((_, first, _)) = self.lookup(file, dbnum, chain[0].sesno, chain[1].sesno, None)?
        else {
            return Ok(None);
        };
        let Some((_, last, _)) =
            self.lookup(file, dbnum, chain[end - 1].sesno, chain[end].sesno, None)?
        else {
            return Ok(None);
        };
        let old = site_index(first.a, first.old_sites.clone());
        let new = site_index(last.b, last.new_sites.clone());
        Ok(Some(resolve_sites(&ViewQuery::default(), &old, &new)?.1))
    }

    pub(super) fn page(
        &self,
        file: &Path,
        q: &ViewQuery,
        report: &ViewReport,
        cancel: &CancelToken,
    ) -> anyhow::Result<Option<ViewReport>> {
        let (a, b) = report.a.zip(report.b).context("缺少保存窗口")?;
        let Some((win, manifest, rows)) = self.lookup(file, q.dbnum, a, b, Some(q))? else {
            return Ok(None);
        };
        ensure!(!cancel.is_cancelled(), "查询已取消");
        ensure!((manifest.a, manifest.b) == (a, b) && manifest.saved_at == report.last_save);
        let mut full = report.clone();
        let scope = if let Some(root) = &q.root_refno {
            vec![checked_key(root, q.dbnum).map_err(|e| anyhow::anyhow!("{e:?}"))?]
        } else if q.site.is_some() {
            let old = site_index(a, manifest.old_sites.clone());
            let new = site_index(b, manifest.new_sites.clone());
            match resolve_sites(q, &old, &new) {
                Ok((scope, _)) => scope,
                Err(e) if e.code == "REFNO_NOT_FOUND" => return Ok(Some(full)),
                Err(e) => anyhow::bail!("{e:?}"),
            }
        } else {
            Vec::new()
        };
        let selected;
        let rows = if let Some(directory) = &manifest.directory {
            selected = Handle::try_current()?.block_on(async {
                tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    self.indexed_page(&win, &manifest, directory, q, &scope, &mut full, cancel),
                )
                .await
                .context("读取保存页超时")?
            })?;
            &selected
        } else {
            &*rows
        };
        let needle = q
            .name_contains
            .as_deref()
            .unwrap_or_default()
            .to_lowercase();
        for (event, link) in rows {
            ensure!(!cancel.is_cancelled(), "查询已取消");
            if !q
                .noun
                .as_deref()
                .is_none_or(|v| v.eq_ignore_ascii_case(&event.noun))
                || q.change_type.is_some_and(|t| t != event.change_type)
                || (!needle.is_empty()
                    && !event.name.to_lowercase().contains(&needle)
                    && !link
                        .previous_name
                        .as_ref()
                        .is_some_and(|n| n.to_lowercase().contains(&needle)))
                || (!scope.is_empty() && !scope.iter().any(|key| link.ancestors.contains(key)))
            {
                ensure!(manifest.directory.is_none(), "分页目录与明细不符");
                continue;
            }
            full.items.push(Item {
                can_locate: None,
                renamed_from: link.previous_name.clone(),
                renamed_to: None,
                old_refno: (event.change_type != ChangeType::Added).then(|| event.refno.clone()),
                new_refno: (event.change_type != ChangeType::Deleted).then(|| event.refno.clone()),
                name: event.name.clone(),
                noun: event.noun.clone(),
                category: match event.change_type {
                    ChangeType::Added => Category::Added,
                    ChangeType::Modified => Category::Modified,
                    ChangeType::Deleted => Category::Deleted,
                },
                reasons: vec![link.reason.clone()],
            });
        }
        #[cfg(test)]
        self.verified_hits
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if manifest.directory.is_some() {
            return Ok(Some(full));
        }
        full.count();
        Ok(Some(full.page(q, Vec::new())))
    }
}

fn digest<T: Serialize>(value: &T) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(value).expect("索引键只含标量"),
    ))
}

// SurrealDB 会移除数组中的 NONE；可选名称只能放在对象字段，不能用二元组。
#[derive(Clone, Debug, Serialize, Deserialize)]
struct SiteHeader {
    key: Key,
    #[serde(default)]
    name: Option<String>,
}
type Sites = Vec<SiteHeader>;

fn site_index(sesno: u32, sites: Sites) -> SideIndex {
    SideIndex::new(
        sesno,
        sites.into_iter().map(|SiteHeader { key, name }| {
            (
                key,
                crate::history::name_diff::Header {
                    name,
                    owner: None,
                    noun: "SITE".into(),
                },
            )
        }),
    )
}

fn sites(side: &SideIndex) -> Sites {
    side.iter()
        .filter(|(_, h)| h.noun == "SITE")
        .map(|(k, h)| SiteHeader {
            key: *k,
            name: h.name.clone(),
        })
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Manifest {
    a: u32,
    b: u32,
    saved_at: Option<String>,
    count: usize,
    #[serde(default)]
    directory: Option<directory::Directory>,
    old_sites: Sites,
    new_sites: Sites,
}

// 事实行仅含五项。辅助表负责历史范围、旧名命中和原始变化原因。
#[derive(Debug, Serialize, Deserialize, Clone)]
struct Event {
    refno: String,
    name: String,
    noun: String,
    modified_at: Option<surrealdb::sql::Datetime>,
    change_type: ChangeType,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Link {
    key: Key,
    previous_name: Option<String>,
    ancestors: Vec<Key>,
    reason: String,
}

type Rows = Vec<(Event, Link)>;

fn materialize(
    service: &E3dModelService,
    file: &Path,
    dbnum: u32,
    a: u32,
    stamp: &SessionStamp,
    cancel: &CancelToken,
) -> anyhow::Result<(Manifest, Rows)> {
    let b = stamp.sesno;
    let mut report = ViewReport::default();
    let mut complete = true;
    let result = (|| -> Result<_, Error> {
        let old = side_index(file, dbnum, a, &mut report.warnings)?;
        let new = side_index(file, dbnum, b, &mut report.warnings)?;
        let mut sets = SessionSets::open(service, dbnum)?;
        compare_references(
            file,
            a,
            b,
            &mut sets,
            &old,
            &new,
            &[],
            &mut report,
            cancel,
            Instant::now(),
            &mut complete,
        )?;
        Ok((old, new))
    })();
    let (old, new) = result.map_err(|e| anyhow::anyhow!("{e:?}"))?;
    ensure!(complete && report.warnings.is_empty(), "会话元素读取不完整");
    let mut rows = Vec::with_capacity(report.items.len());
    for item in report.items {
        ensure!(!cancel.is_cancelled(), "索引任务已取消");
        let refno = item.new_refno.or(item.old_refno).context("缺少参考号")?;
        let key = checked_key(&refno, dbnum).map_err(|e| anyhow::anyhow!("{e:?}"))?;
        let ancestors: BTreeSet<_> = old.chain(key).into_iter().chain(new.chain(key)).collect();
        let change_type = match item.category {
            Category::Added => ChangeType::Added,
            Category::Deleted => ChangeType::Deleted,
            Category::Modified => ChangeType::Modified,
            Category::Unchanged => continue,
        };
        rows.push((
            Event {
                refno,
                name: item.name,
                noun: item.noun,
                modified_at: stamp.local_time().map(Into::into),
                change_type,
            },
            Link {
                key,
                previous_name: item.renamed_from,
                ancestors: ancestors.into_iter().collect(),
                reason: item.reasons.into_iter().next().context("缺少变化原因")?,
            },
        ));
    }
    Ok((
        Manifest {
            a,
            b,
            saved_at: stamp.rfc3339(),
            count: rows.len(),
            directory: None,
            old_sites: sites(&old),
            new_sites: sites(&new),
        },
        rows,
    ))
}
