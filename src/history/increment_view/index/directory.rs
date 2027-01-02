//! 大窗口按参考号顺序分块。统计只需块摘要或指定列，明细只读本页。
use super::*;
use surrealdb::sql::Bytes;

const BLOCK: usize = 2048;
const READ_BATCH: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Directory {
    blocks: Vec<Summary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Summary {
    counts: [usize; 3],
    nouns: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct Columns {
    part: usize,
    keys: Bytes,
    kinds: Bytes,
    names: Option<Bytes>,
    owners: Option<Bytes>,
}

type Names = Vec<(u16, String, Option<String>)>;

fn slot(kind: ChangeType) -> usize {
    match kind {
        ChangeType::Added => 0,
        ChangeType::Modified => 1,
        ChangeType::Deleted => 2,
    }
}

fn encode(part: usize, rows: &[(Event, Link)]) -> anyhow::Result<(Summary, Columns)> {
    let mut counts = [0; 3];
    let mut nouns = Vec::new();
    let mut keys = Vec::with_capacity(rows.len());
    let mut kinds = Vec::with_capacity(rows.len());
    let mut names = Names::new();
    let mut owners = Vec::with_capacity(rows.len());
    for (i, (event, link)) in rows.iter().enumerate() {
        let code = event.noun.to_ascii_uppercase();
        let noun = nouns.iter().position(|v| v == &code).unwrap_or_else(|| {
            nouns.push(code);
            nouns.len() - 1
        });
        let category = slot(event.change_type);
        counts[category] += 1;
        keys.push(link.key);
        kinds.push(u16::try_from(noun * 3 + category)?);
        if !event.name.is_empty() || link.previous_name.is_some() {
            names.push((
                u16::try_from(i)?,
                event.name.to_lowercase(),
                link.previous_name.as_deref().map(str::to_lowercase),
            ));
        }
        owners.push(&link.ancestors);
    }
    let cols = Columns {
        part,
        keys: bincode::serialize(&keys)?.into(),
        kinds: bincode::serialize(&kinds)?.into(),
        names: Some(bincode::serialize(&names)?.into()),
        owners: Some(bincode::serialize(&owners)?.into()),
    };
    Ok((Summary { counts, nouns }, cols))
}

impl ChangeIndex {
    pub(super) async fn build_directory(
        &self,
        win: &str,
        rows: &Rows,
        verify: &impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<Directory> {
        let mut blocks = Vec::new();
        for (part, chunk) in rows.chunks(BLOCK).enumerate() {
            verify()?;
            let (summary, cols) = encode(part, chunk)?;
            self.db
                .query("UPSERT type::thing('element_change_page', [$win, $part]) CONTENT $cols RETURN NONE")
                .bind(("win", win.to_owned()))
                .bind(("part", part))
                .bind(("cols", cols))
                .await?
                .check()?;
            blocks.push(summary);
        }
        Ok(Directory { blocks })
    }

    pub(super) async fn indexed_page(
        &self,
        win: &str,
        manifest: &Manifest,
        directory: &Directory,
        q: &ViewQuery,
        scope: &[Key],
        out: &mut ViewReport,
        cancel: &CancelToken,
    ) -> anyhow::Result<Rows> {
        ensure!(win.len() == 64 && win.bytes().all(|c| c.is_ascii_hexdigit()));
        ensure!(
            directory.blocks.len() == manifest.count.div_ceil(BLOCK),
            "窗口分块数量不符"
        );
        let limit = q.limit.unwrap_or(100).clamp(1, MAX_LIMIT);
        let needle = q
            .name_contains
            .as_deref()
            .unwrap_or_default()
            .to_lowercase();
        let plain = needle.is_empty() && q.noun.is_none() && scope.is_empty();
        let kind = q.change_type.map(slot);
        let mut totals = [0; 3];
        let mut skip = q.cursor;
        let mut parts = Vec::new();
        for (part, summary) in directory.blocks.iter().enumerate() {
            let len = (manifest.count - part * BLOCK).min(BLOCK);
            ensure!(
                summary.counts.iter().sum::<usize>() == len,
                "窗口分块行数不符"
            );
            if kind.is_some_and(|k| summary.counts[k] == 0)
                || q.noun
                    .as_ref()
                    .is_some_and(|noun| !summary.nouns.contains(noun))
            {
                continue;
            }
            if plain {
                let mut matched = 0;
                for k in 0..3 {
                    if kind.is_none_or(|v| v == k) {
                        totals[k] += summary.counts[k];
                        matched += summary.counts[k];
                    }
                }
                // 各块在筛选结果中占 [start, end)。只有与本页相交的首块决定偏移；
                // 后面的短块不能再次消耗游标。
                let end = totals.iter().sum::<usize>();
                let start = end - matched;
                if end <= q.cursor || start >= q.cursor.saturating_add(limit) {
                    continue;
                }
                if parts.is_empty() {
                    skip = q.cursor - start;
                }
            }
            parts.push(part);
        }
        let mut fields = "part,keys,kinds".to_string();
        if !needle.is_empty() {
            fields.push_str(",names");
        }
        if !scope.is_empty() {
            fields.push_str(",owners");
        }
        let mut selected = Vec::with_capacity(limit);
        for ids in parts.chunks(READ_BATCH) {
            ensure!(!cancel.is_cancelled(), "已取消查询");
            let targets = ids
                .iter()
                .map(|part| format!("element_change_page:['{win}',{part}]"))
                .collect::<Vec<_>>()
                .join(",");
            let mut result = self
                .db
                .query(format!("SELECT {fields} FROM {targets}"))
                .await?
                .check()?;
            let mut chunks: Vec<Columns> = result.take(0).context("读取窗口分页列")?;
            chunks.sort_unstable_by_key(|c| c.part);
            ensure!(
                chunks.iter().map(|c| c.part).eq(ids.iter().copied()),
                "窗口分块缺失"
            );
            for cols in chunks {
                ensure!(!cancel.is_cancelled(), "已取消查询");
                let info = &directory.blocks[cols.part];
                let len = info.counts.iter().sum::<usize>();
                let keys: Vec<Key> = bincode::deserialize(&cols.keys)?;
                let kinds: Vec<u16> = bincode::deserialize(&cols.kinds)?;
                ensure!(keys.len() == len && kinds.len() == len, "分页列长度不符");
                let wanted = q
                    .noun
                    .as_ref()
                    .and_then(|v| info.nouns.iter().position(|n| n == v));
                let mut matched = vec![needle.is_empty(); len];
                if !needle.is_empty() {
                    let names: Names = bincode::deserialize(&cols.names.context("缺少名称列")?)?;
                    for (pos, name, old) in names {
                        *matched.get_mut(usize::from(pos)).context("名称位置越界")? = name
                            .contains(&needle)
                            || old.as_ref().is_some_and(|s| s.contains(&needle));
                    }
                }
                let owners = if scope.is_empty() {
                    None
                } else {
                    let rows: Vec<Vec<Key>> =
                        bincode::deserialize(&cols.owners.context("缺少历史归属列")?)?;
                    ensure!(rows.len() == len);
                    Some(rows)
                };
                for (i, &code) in kinds.iter().enumerate() {
                    let k = usize::from(code) % 3;
                    let noun = usize::from(code) / 3;
                    ensure!(noun < info.nouns.len(), "构件类型位置越界");
                    if !matched[i]
                        || wanted.is_some_and(|v| v != noun)
                        || kind.is_some_and(|v| v != k)
                        || owners
                            .as_ref()
                            .is_some_and(|refs| !scope.iter().any(|v| refs[i].contains(v)))
                    {
                        continue;
                    }
                    if !plain {
                        totals[k] += 1;
                    }
                    if skip > 0 {
                        skip -= 1;
                    } else if selected.len() < limit {
                        selected.push(keys[i]);
                    }
                }
            }
        }
        [out.added, out.modified, out.deleted] = totals;
        out.total = totals.iter().sum();
        ensure!(
            selected.len() == out.total.saturating_sub(q.cursor).min(limit),
            "分页统计与结果不一致"
        );
        let end = q.cursor.saturating_add(selected.len());
        out.next_cursor = (end < out.total).then_some(end);
        ensure!(!cancel.is_cancelled(), "已取消查询");
        self.fetch_details(win, manifest, Some(&selected)).await
    }
}
