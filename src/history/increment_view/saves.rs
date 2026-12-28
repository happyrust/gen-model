//! 按真实保存链逆序读取。一页既限制返回行数，也限制未命中时扫描的窗口数。
use super::*;
use sha2::{Digest, Sha256};
use std::time::Duration;

const WINDOWS_PER_READ: usize = 8;
const SOFT_BUDGET: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct SaveProgress {
    pub(super) checked: usize,
    pub(super) total: usize,
    pub(super) groups: Vec<SaveGroup>,
    pub(super) continuation: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct SaveGroup {
    a: u32,
    pub(super) b: u32,
    saved_at: Option<String>,
    offset: usize,
    pub(super) len: usize,
    pub(super) total: usize,
    added: usize,
    modified: usize,
    deleted: usize,
}

// 标记只记录下一次保存和组内偏移。将它绑定到源文件、固定窗口及查询条件，拒绝混页。
fn token(
    q: &ViewQuery,
    chain: &[SessionStamp],
    source: &str,
    target: u32,
    offset: usize,
) -> String {
    let identity = (
        q.dbnum,
        &q.root_refno,
        &q.site,
        (&q.name_contains, &q.noun, q.change_type),
        q.by_name,
        q.by_unit,
        q.ignore_coordinate_roundoff,
        chain[0].sesno,
        chain[chain.len() - 1].sesno,
        source,
        target,
        offset,
    );
    let digest = Sha256::digest(serde_json::to_vec(&identity).expect("保存查询参数可序列化"));
    format!("{target}.{offset}.{}", hex::encode(digest))
}

fn resume(q: &ViewQuery, chain: &[SessionStamp], source: &str) -> Result<(usize, usize), Error> {
    let Some(raw) = &q.continuation else {
        return Ok((chain.len() - 1, 0));
    };
    let bad = || invalid("续查标记无效，请重新查询");
    let mut parts = raw.split('.');
    let target: u32 = parts.next().and_then(|v| v.parse().ok()).ok_or_else(bad)?;
    let offset: usize = parts.next().and_then(|v| v.parse().ok()).ok_or_else(bad)?;
    let pos = chain
        .iter()
        .position(|s| s.sesno == target)
        .filter(|i| *i > 0)
        .ok_or_else(bad)?;
    if *raw != token(q, chain, source, target, offset) {
        return Err(Error::new(
            "SOURCE_CHANGED",
            "数据源或筛选条件已改变，请重新查询",
        ));
    }
    Ok((pos, offset))
}

impl Reader<'_> {
    pub(super) fn read_saves(
        &mut self,
        q: &ViewQuery,
        chain: &[SessionStamp],
        mut out: ViewReport,
    ) -> Result<ViewReport, Error> {
        let (mut pos, mut offset) = resume(q, chain, self.fingerprint)?;
        let limit = q.limit.unwrap_or(100).clamp(1, MAX_LIMIT);
        let mut progress = SaveProgress {
            total: chain.len() - 1,
            ..Default::default()
        };
        // SITE 选择器和同名重建确认一律使用整个时间窗的两端。
        if q.root_refno.is_none() && q.continuation.is_none() {
            let indexed_sites = self
                .index
                .filter(|_| !q.by_name && !q.by_unit)
                .and_then(|index| index.range_sites(self.file, q.dbnum, chain).ok().flatten());
            if let Some(sites) = indexed_sites {
                out.sites = sites;
            } else {
                let old = side_index(self.file, q.dbnum, chain[0].sesno, &mut out.warnings)?;
                let new = side_index(
                    self.file,
                    q.dbnum,
                    chain[progress.total].sesno,
                    &mut out.warnings,
                )?;
                out.sites = resolve_sites(&ViewQuery::default(), &old, &new)?.1;
            }
        }
        let mut part = q.clone();
        for _ in 0..WINDOWS_PER_READ {
            let (a, b) = (&chain[pos - 1], &chain[pos]);
            part.cursor = offset;
            part.limit = Some(limit - out.items.len());
            let report = ViewReport {
                a: Some(a.sesno),
                b: Some(b.sesno),
                first_save: b.rfc3339(),
                last_save: b.rfc3339(),
                ..q.empty_report()
            };
            let page = self.pair(&part, report, Vec::new())?;
            if offset > 0 && offset >= page.total {
                return Err(invalid("保存明细已改变，请重新查询"));
            }
            if offset == 0 {
                out.hidden_renumbered += page.hidden_renumbered;
                out.unassigned += page.unassigned;
                if let (Some(sum), Some(count)) = (
                    &mut out.hidden_coordinate_roundoff,
                    page.hidden_coordinate_roundoff,
                ) {
                    *sum += count;
                }
                out.warnings.extend(page.warnings);
            }
            if !page.items.is_empty() {
                progress.groups.push(SaveGroup {
                    a: a.sesno,
                    b: b.sesno,
                    saved_at: b.rfc3339(),
                    offset,
                    len: page.items.len(),
                    total: page.total,
                    added: page.added,
                    modified: page.modified,
                    deleted: page.deleted,
                });
                out.items.extend(page.items);
            }
            if let Some(next) = page.next_cursor {
                offset = next;
                break;
            }
            pos -= 1;
            offset = 0;
            if pos == 0 || out.items.len() == limit || self.started.elapsed() >= SOFT_BUDGET {
                break;
            }
        }
        progress.checked = progress.total - pos + usize::from(offset != 0);
        if pos > 0 {
            progress.continuation =
                Some(token(q, chain, self.fingerprint, chain[pos].sesno, offset));
        }
        out.saves = Some(progress);
        out.count();
        cap_warnings(&mut out.warnings);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn continuation_binds_window_subset_and_source_even_with_missing_numbers() {
        let chain: Vec<_> = [3, 7, 13]
            .into_iter()
            .map(|sesno| SessionStamp {
                sesno,
                ..Default::default()
            })
            .collect();
        let mut q = ViewQuery {
            dbnum: 8000,
            a: Some(3),
            b: Some(13),
            view: View::Saves,
            ..Default::default()
        };
        let mark = token(&q, &chain, "file", 7, 100);
        q.continuation = Some(mark);
        assert_eq!(resume(&q, &chain, "file").unwrap(), (1, 100));
        assert_eq!(
            resume(&q, &chain, "changed").unwrap_err().code,
            "SOURCE_CHANGED"
        );
        assert!(resume(&q, &chain[1..], "file").is_err());
        q.noun = Some("EQUI".into());
        assert!(resume(&q, &chain, "file").is_err());
        q.noun = None;
        q.change_type = Some(ChangeType::Deleted);
        assert!(resume(&q, &chain, "file").is_err());
        q.change_type = None;
        q.name_contains = Some("EQ".into());
        assert!(resume(&q, &chain, "file").is_err());
        q.continuation = Some("..".into());
        assert!(resume(&q, &chain, "file").is_err());
    }
}
