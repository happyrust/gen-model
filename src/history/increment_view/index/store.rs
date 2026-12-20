use super::*;

const BATCH: usize = 128;
const SCHEMA: &str = "
DEFINE TABLE IF NOT EXISTS element_change_index SCHEMALESS;
DEFINE FIELD IF NOT EXISTS modified_at ON element_change_index TYPE option<datetime>;
DEFINE TABLE IF NOT EXISTS element_change_window SCHEMALESS;
DEFINE TABLE IF NOT EXISTS element_change_lookup SCHEMALESS;
DEFINE TABLE IF NOT EXISTS element_change_term SCHEMALESS;
DEFINE INDEX IF NOT EXISTS change_refno_time ON element_change_index FIELDS refno, modified_at;
DEFINE INDEX IF NOT EXISTS change_noun_time ON element_change_index FIELDS noun, modified_at;
DEFINE INDEX IF NOT EXISTS change_saved_at ON element_change_index FIELDS modified_at;
";

// 以三个 Unicode 字符为一段。相交得到候选后再核对原文，避免跨旧名、新名拼成假命中。
fn grams(s: &str) -> BTreeSet<String> {
    let chars: Vec<_> = s.to_lowercase().chars().collect();
    chars.windows(3).map(|c| digest(&("gram", c))).collect()
}

fn conditions(q: &ViewQuery) -> BTreeSet<String> {
    let mut terms = BTreeSet::new();
    if let Some(s) = &q.name_contains {
        // 查询长度不影响要访问的词段数。仍对完整输入做最终子串匹配。
        terms.extend(
            grams(&s.chars().take(32).collect::<String>())
                .into_iter()
                .take(4),
        );
    }
    if let Some(noun) = &q.noun {
        terms.insert(digest(&("noun", noun)));
    }
    if let Some(kind) = q.change_type {
        terms.insert(digest(&("change", kind)));
    }
    terms
}

fn postings(rows: &[(Event, Link)]) -> BTreeMap<String, Vec<Key>> {
    let mut result = BTreeMap::<String, Vec<Key>>::new();
    for (row, meta) in rows {
        let mut terms = grams(&row.name);
        if let Some(old) = &meta.previous_name {
            terms.extend(grams(old));
        }
        terms.insert(digest(&("noun", row.noun.to_ascii_uppercase())));
        terms.insert(digest(&("change", row.change_type)));
        for term in terms {
            result.entry(term).or_default().push(meta.key);
        }
    }
    result
}

#[derive(Deserialize)]
struct Posting {
    refs: Vec<Key>,
}

impl ChangeIndex {
    pub(super) async fn install(&self) -> anyhow::Result<()> {
        self.db.query(SCHEMA).await?.check()?;
        Ok(())
    }

    pub(super) async fn manifest(&self, win: &str) -> anyhow::Result<Option<Manifest>> {
        let mut response = self
            .db
            .query("SELECT * FROM type::thing('element_change_window', $win)")
            .bind(("win", win.to_owned()))
            .await?
            .check()?;
        let mut rows: Vec<Manifest> = response.take(0).context("反序列化窗口")?;
        Ok(rows.pop())
    }

    // 主键和词段均由服务端生成。业务字符串仅经由参数绑定，不能进入 SurrealQL 文本。
    pub(super) async fn publish(
        &self,
        win: &str,
        manifest: Manifest,
        rows: &Rows,
        file: &Path,
        fingerprint: &str,
        cancel: &CancelToken,
    ) -> anyhow::Result<()> {
        use std::fmt::Write;
        ensure!(win.len() == 64 && win.bytes().all(|c| c.is_ascii_hexdigit()));
        ensure!(manifest.count == rows.len());
        let verify = || -> anyhow::Result<()> {
            ensure!(!cancel.is_cancelled(), "索引任务已取消");
            ensure!(source_fingerprint(file)? == fingerprint, "索引源已变化");
            Ok(())
        };
        verify()?;
        for (part, batch) in rows.chunks(BATCH).enumerate() {
            verify()?;
            let mut sql = String::from("BEGIN TRANSACTION;\n");
            for (i, (_, link)) in batch.iter().enumerate() {
                let (a, b) = link.key;
                writeln!(
                    sql,
                    "UPSERT element_change_index:['{win}',{a},{b}] CONTENT $events[{i}] RETURN NONE;"
                )?;
                writeln!(
                    sql,
                    "UPSERT element_change_lookup:['{win}',{a},{b}] CONTENT $links[{i}] RETURN NONE;"
                )?;
            }
            let events: Vec<_> = batch.iter().map(|(e, _)| e.clone()).collect();
            let links: Vec<_> = batch.iter().map(|(_, l)| l.clone()).collect();
            sql.push_str("COMMIT TRANSACTION;");
            self.db
                .query(sql)
                .bind(("events", events))
                .bind(("links", links))
                .await?
                .check()?;
            let posting = postings(batch);
            let terms: Vec<_> = posting.into_iter().collect();
            for group in terms.chunks(256) {
                verify()?;
                let mut sql = String::from("BEGIN TRANSACTION;\n");
                for (term, keys) in group {
                    writeln!(
                        sql,
                        "UPSERT element_change_term:['{win}','{term}',{part}] SET refs = {};",
                        serde_json::to_string(keys)?
                    )?;
                }
                sql.push_str("COMMIT TRANSACTION;");
                self.db.query(sql).await?.check()?;
            }
        }
        verify()?;
        self.db
            .query("UPSERT type::thing('element_change_window', $win) CONTENT $manifest")
            .bind(("win", win.to_owned()))
            .bind(("manifest", manifest))
            .await?
            .check()?;
        Ok(())
    }

    async fn candidates(&self, win: &str, q: &ViewQuery) -> anyhow::Result<Option<BTreeSet<Key>>> {
        let terms = conditions(q);
        if terms.is_empty() {
            return Ok(None);
        }
        let mut sql = String::new();
        for term in &terms {
            sql.push_str(&format!(
                "SELECT refs FROM element_change_term:['{win}','{term}',NONE]..=['{win}','{term}'];"
            ));
        }
        let mut response = self.db.query(sql).await?.check()?;
        let mut matches: Option<BTreeSet<Key>> = None;
        for i in 0..terms.len() {
            let values: Vec<Posting> = response.take(i).context("反序列化词段")?;
            let found: BTreeSet<Key> = values.into_iter().flat_map(|p| p.refs).collect();
            if let Some(current) = &mut matches {
                current.retain(|key| found.contains(key));
            } else {
                matches = Some(found);
            }
        }
        Ok(matches)
    }

    #[cfg(test)]
    pub(super) async fn load(
        &self,
        win: &str,
        q: &ViewQuery,
    ) -> anyhow::Result<Option<(Manifest, Rows)>> {
        let Some(manifest) = self.manifest(win).await? else {
            return Ok(None);
        };
        let rows = self.read_rows(win, &manifest, q).await?;
        Ok(Some((manifest, rows)))
    }

    pub(super) async fn read_rows(
        &self,
        win: &str,
        manifest: &Manifest,
        q: &ViewQuery,
    ) -> anyhow::Result<Rows> {
        let matches = self.candidates(win, q).await?;
        let mut result = Vec::new();
        let targets = |table: &str, keys: &[Key]| -> String {
            if keys.is_empty() {
                format!("{table}:['{win}',NONE]..=['{win}']")
            } else {
                keys.iter()
                    .map(|(a, b)| format!("{table}:['{win}',{a},{b}]"))
                    .collect::<Vec<_>>()
                    .join(",")
            }
        };
        let read = async |keys: &[Key]| -> anyhow::Result<Rows> {
            let sql = format!(
                "SELECT * FROM {}; SELECT * FROM {};",
                targets("element_change_index", keys),
                targets("element_change_lookup", keys)
            );
            let mut response = self.db.query(sql).await?.check()?;
            let events: Vec<Event> = response.take(0).context("反序列化事件")?;
            let links: Vec<Link> = response.take(1).context("反序列化归属")?;
            let mut events: BTreeMap<_, _> =
                events.into_iter().map(|e| (e.refno.clone(), e)).collect();
            ensure!(links.len() == events.len());
            let mut pairs = Vec::with_capacity(links.len());
            for link in links {
                let event = events
                    .remove(&key_text(link.key))
                    .context("变更索引缺少对应记录")?;
                pairs.push((event, link));
            }
            Ok(pairs)
        };
        if let Some(keys) = matches {
            for batch in keys.into_iter().collect::<Vec<_>>().chunks(BATCH) {
                let items = read(batch).await?;
                ensure!(items.len() == batch.len());
                result.extend(items);
            }
        } else {
            result = read(&[]).await?;
            ensure!(manifest.count == result.len());
        }
        result.sort_unstable_by_key(|(_, l)| l.key);
        Ok(result)
    }
}
