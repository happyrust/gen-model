//! Place a single session's typed rows in bounded records for DuckLake bulk
//! ingestion. JSON escapes embedded tabs and line endings in user strings.
use super::engine::{Engine, file_sql, literal};
use super::store::unique;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

struct Rows {
    path: PathBuf,
    out: BufWriter<File>,
    count: u64,
    longest: usize,
}
impl Rows {
    fn new(root: &Path) -> Result<Self> {
        let path = root.join(format!("stage-{}.tsv", unique()));
        let file = File::create_new(&path)?;
        Ok(Self {
            path,
            out: BufWriter::new(file),
            count: 0,
            longest: 0,
        })
    }
    fn add(&mut self, key: &str, ord: i64, v: &Value) -> Result<()> {
        ensure!(
            !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'),
            "无效的历史对象键"
        );
        write!(&mut self.out, "{key}\t{ord}\t")?;
        let bytes = serde_json::to_vec(v)?;
        self.longest = self.longest.max(bytes.len() + key.len() + 32);
        self.out.write_all(&bytes)?;
        self.out.write_all(b"\n")?;
        self.count += 1;
        Ok(())
    }
    fn insert(&mut self, db: &mut Engine, sql: &str) -> Result<()> {
        if self.count == 0 {
            return Ok(());
        }
        self.out.flush()?;
        let src = file_sql(&self.path)?;
        let line = self.longest.max(65536);
        ensure!(line <= 64 * 1024 * 1024, "单个归档实体超过 64 MiB");
        let buffer = (line * 2).max(512 * 1024);
        db.exec(&format!("{sql} FROM read_csv({src}, header=false, delim='\\t', quote='', escape='', auto_detect=false, parallel=false, buffer_size={buffer}, max_line_size={line}, columns={{'k':'VARCHAR','n':'BIGINT','v':'VARCHAR'}})"))?;
        Ok(())
    }
}
impl Drop for Rows {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

const LISTS: [(&str, &str, &str); 2] = [
    ("nodes", "refno", "hierarchy_changes"),
    ("units", "unit_refno", "model_instances"),
];
fn list_delta(rows: &mut Rows, old: &Value, now: &Value, k: &str) -> Result<()> {
    let mut map = HashMap::new();
    for (idx, v) in old.as_array().into_iter().flatten().enumerate() {
        let id = v[k].as_str().context("历史基准缺少参考号")?;
        ensure!(map.insert(id, (idx, v)).is_none(), "重复参考号 {id}");
    }
    let mut seen = std::collections::HashSet::new();
    for (idx, v) in now.as_array().context("归档实体缺失")?.iter().enumerate() {
        let id = v[k].as_str().context("归档实体缺少标识")?;
        ensure!(seen.insert(id), "归档实体重复 {id}");
        if map.remove(id) != Some((idx, v)) {
            rows.add(id, idx as i64, v)?;
        }
    }
    for key in map.keys() {
        rows.add(key, -1, &Value::Null)?
    }
    Ok(())
}

pub(super) struct Staging {
    tree: Rows,
    units: Rows,
    attrs: Rows,
    changes: Rows,
    meshes: Rows,
    meta: Rows,
}
impl Staging {
    pub fn prepare(
        root: &Path,
        old: Option<&Value>,
        now: &Value,
        mesh: &BTreeMap<String, String>,
    ) -> Result<Self> {
        let old = old.unwrap_or(&Value::Null);
        let mut s = Self {
            tree: Rows::new(root)?,
            units: Rows::new(root)?,
            attrs: Rows::new(root)?,
            changes: Rows::new(root)?,
            meshes: Rows::new(root)?,
            meta: Rows::new(root)?,
        };
        list_delta(&mut s.tree, &old["nodes"], &now["nodes"], "refno")?;
        list_delta(&mut s.units, &old["units"], &now["units"], "unit_refno")?;
        let attrs = now["attributes"].as_object().context("归档缺少属性")?;
        for (k, v) in attrs {
            if old["attributes"].get(k) != Some(v) {
                s.attrs.add(k, 0, v)?;
            }
        }
        if let Some(a) = old["attributes"].as_object() {
            for k in a.keys().filter(|k| !attrs.contains_key(*k)) {
                s.attrs.add(k, -1, &Value::Null)?;
            }
        }
        for (i, e) in now["changes"]
            .as_array()
            .context("缺失变更列表")?
            .iter()
            .enumerate()
        {
            s.changes
                .add(e["refno"].as_str().context("缺少变化参考号")?, i as i64, e)?;
        }
        for (k, h) in mesh {
            s.meshes.add(k, 0, &json!(h))?;
        }
        let mut metadata = serde_json::Map::new();
        for (k, v) in now.as_object().context("缺少归档帧")? {
            if !matches!(k.as_str(), "nodes" | "units" | "attributes" | "changes") {
                metadata.insert(k.clone(), v.clone());
            }
        }
        s.meta.add("meta", 0, &Value::Object(metadata))?;
        Ok(s)
    }
    pub fn bytes(&self) -> u64 {
        [
            &self.tree,
            &self.units,
            &self.attrs,
            &self.changes,
            &self.meshes,
            &self.meta,
        ]
        .iter()
        .map(|r| r.out.get_ref().metadata().map_or(0, |m| m.len()) + r.out.buffer().len() as u64)
        .sum()
    }
    pub fn publish(
        &mut self,
        db: &mut Engine,
        id: &str,
        n: usize,
        sesno: u32,
        full: bool,
    ) -> Result<()> {
        for (table, rows) in [
            ("hierarchy_changes", &mut self.tree),
            ("model_instances", &mut self.units),
            ("attribute_changes", &mut self.attrs),
        ] {
            rows.insert(
                db,
                &format!("INSERT INTO hist.{table} SELECT {id},{n},{sesno},k,n,v"),
            )?;
        }
        self.meta.insert(
            db,
            &format!("INSERT INTO hist.model_checkpoints SELECT {id},{n},{sesno},{full},v"),
        )?;
        self.changes.insert(db,&format!("INSERT INTO hist.element_changes SELECT {id},{sesno},n,k,json_extract_string(v,'$.noun'),json_extract_string(v,'$.kind'),json_extract_string(v,'$.name'),v,json_merge_patch(v,'{{\"delta\":null}}')::VARCHAR"))?;
        self.meshes.insert(
            db,
            &format!(
                "INSERT INTO hist.mesh_assets SELECT {id},{sesno},k,json_extract_string(v,'$')"
            ),
        )?;
        Ok(())
    }
}

// Do not carry `details` through a partition window or a sort. A compacted
// DuckLake file may place several hundred MiB of attributes in a single row
// group. Select the winning (refno, chain_pos) keys first. On allocation
// pressure retry a disjoint set of hash partitions, never a truncated result.
fn bounded_rows(
    db: &mut Engine,
    key: &str,
    sql: impl Fn(&str) -> String,
    mut accept: impl FnMut(String) -> Result<()>,
) -> Result<()> {
    let mut parts = vec![(1_u32, 0_u32)];
    while let Some((count, index)) = parts.pop() {
        let predicate = if count == 1 {
            String::new()
        } else {
            format!("AND hash({key}) % {count} = {index}")
        };
        match db.rows(&sql(&predicate)) {
            Ok(rows) => {
                for row in rows {
                    accept(row)?;
                }
            }
            Err(e) if count < 64 && super::routes::resource_error(&e) => {
                parts.push((2 * count, index + count));
                parts.push((2 * count, index));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(super) fn load_parts(
    db: &mut Engine,
    g: &str,
    sesno: u32,
    full: bool,
    attr: Option<&str>,
) -> Result<Value> {
    let id = literal(g);
    let r = db.rows(&format!(
        "SELECT payload FROM hist.model_checkpoints WHERE generation={id} AND sesno={sesno}"
    ))?;
    ensure!(r.len() == 1, "缺少归档帧或帧重复 {sesno}");
    let mut frame: Value = serde_json::from_str(&r[0])?;
    let bounds = db.rows(&format!(
        "SELECT min_pos::VARCHAR || ':' || hi::VARCHAR FROM (
           SELECT max(c.chain_pos) AS min_pos, s.chain_pos AS hi
           FROM hist.sessions s JOIN hist.model_checkpoints c ON c.generation=s.generation
             AND c.chain_pos<=s.chain_pos AND c.is_full
           WHERE s.generation={id} AND s.sesno={sesno} GROUP BY s.chain_pos)"
    ))?;
    ensure!(bounds.len() == 1, "保存 {sesno} 的检查点范围无效");
    let (lo, hi) = bounds[0].split_once(':').context("检查点范围损坏")?;
    let (lo, hi) = (lo.parse::<u64>()?, hi.parse::<u64>()?);
    ensure!(lo <= hi, "检查点顺序异常");
    let mut load_table = |table: &str, field: &str, filter: &str| -> Result<()> {
        let mut list = std::collections::BTreeMap::<u64, Value>::new();
        let mut attrs = serde_json::Map::new();
        let mut seen = std::collections::HashSet::new();
        let base = format!("generation={id} AND chain_pos BETWEEN {lo} AND {hi} {filter}");
        bounded_rows(
            db,
            "refno",
            |part| {
                format!(
                    "WITH winners AS (
                SELECT refno, max(chain_pos) AS chain_pos
                FROM hist.{table} WHERE {base} {part} GROUP BY refno
             )
             SELECT ordinal::VARCHAR || chr(9) || refno || chr(9) || details
             FROM hist.{table} SEMI JOIN winners USING (refno,chain_pos)
             WHERE {base} {part} AND ordinal >= 0"
                )
            },
            |raw| {
                let mut cols = raw.splitn(3, '\t');
                let n = cols.next().context("缺少序号")?.parse::<u64>()?;
                let k = cols.next().context("缺少构件号")?;
                let row: Value = serde_json::from_str(cols.next().context("缺少实体内容")?)?;
                if field == "attributes" {
                    ensure!(attrs.insert(k.to_owned(), row).is_none(), "重复属性 {k}");
                } else {
                    let key = if field == "units" {
                        "unit_refno"
                    } else {
                        "refno"
                    };
                    ensure!(
                        row[key] == k && seen.insert(k.to_owned()),
                        "历史对象键不一致或重复 {k}"
                    );
                    ensure!(list.insert(n, row).is_none(), "重复实体序号 {n}");
                }
                Ok(())
            },
        )
        .with_context(|| format!("保存 {sesno} 读取 {table}，检查点 {lo}..{hi}"))?;
        frame[field] = if field == "attributes" {
            Value::Object(attrs)
        } else {
            ensure!(
                list.keys().copied().eq(0..list.len() as u64),
                "保存 {sesno} 的 {table} 序号不连续"
            );
            Value::Array(list.into_values().collect())
        };
        Ok(())
    };
    for (field, _, table) in LISTS {
        load_table(table, field, "")?;
    }
    if full || attr.is_some() {
        let filter = attr
            .map(|s| format!("AND refno={}", literal(s)))
            .unwrap_or_default();
        load_table("attribute_changes", "attributes", &filter)?;
    }
    let mut changes = std::collections::BTreeMap::<u64, Value>::new();
    bounded_rows(db,"ordinal",|part|format!(
        "SELECT ordinal::VARCHAR || chr(9) || details FROM hist.element_changes WHERE generation={id} AND sesno={sesno} {part}"
    ),|raw|{
        let (ordinal,details)=raw.split_once('\t').context("缺少变化序号")?;
        ensure!(changes.insert(ordinal.parse()?,serde_json::from_str(details)?).is_none(),"重复变化序号");
        Ok(())
    }).with_context(||format!("保存 {sesno} 的变化明细"))?;
    ensure!(
        changes.keys().copied().eq(0..changes.len() as u64),
        "变化序号不连续"
    );
    frame["changes"] = Value::Array(changes.into_values().collect());
    ensure!(frame["sesno"] == sesno, "归档帧标识不匹配");
    Ok(frame)
}

/// Load only the selected node, its unit label and the values needed for a
/// point-in-time property lookup. Avoid decoding thousands of unrelated meshes.
pub(super) fn load_element(db: &mut Engine, g: &str, sesno: u32, k: &str) -> Result<Value> {
    ensure!(super::store::valid_mesh(k), "元素参考号格式无效");
    let id = literal(g);
    let key = literal(k);
    let r = db.rows(&format!(
        "SELECT payload FROM hist.model_checkpoints WHERE generation={id} AND sesno={sesno}"
    ))?;
    ensure!(r.len() == 1, "缺少归档属性时点");
    let mut frame: Value = serde_json::from_str(&r[0])?;
    ensure!(frame["sesno"] == sesno, "归档属性修订不一致");
    let base = format!(
        "WITH stop AS (SELECT chain_pos AS hi FROM hist.sessions WHERE generation={id} AND sesno={sesno}), bounds AS (SELECT max(chain_pos) AS lo FROM hist.model_checkpoints,stop WHERE generation={id} AND is_full AND chain_pos<=hi)"
    );
    let read = |db: &mut Engine, table: &str, reference: &str| -> Result<Option<Value>> {
        let query = format!(
            "{base} SELECT details FROM (SELECT ordinal,details FROM hist.{table},stop,bounds WHERE generation={id} AND chain_pos BETWEEN lo AND hi AND refno={} ORDER BY chain_pos DESC LIMIT 1) WHERE ordinal>=0",
            literal(reference)
        );
        db.rows(&query)?
            .into_iter()
            .next()
            .map(|source| Ok(serde_json::from_str(&source)?))
            .transpose()
    };
    let mut nodes = Vec::new();
    if let Some(node) = read(db, "hierarchy_changes", k)? {
        if let Some(unit) = node["unit"].as_str().filter(|&u| u != k)
            && let Some(ancestor) = read(db, "hierarchy_changes", unit)?
        {
            nodes.push(ancestor);
        }
        nodes.push(node);
    }
    let mut attrs = serde_json::Map::new();
    if let Some(field) = read(db, "attribute_changes", k)? {
        attrs.insert(k.into(), field);
    }
    let changes=db.rows(&format!("SELECT details FROM hist.element_changes WHERE generation={id} AND sesno={sesno} AND refno={key} ORDER BY ordinal"))?;
    frame["changes"] = Value::Array(
        changes
            .into_iter()
            .map(|v| serde_json::from_str(&v))
            .collect::<serde_json::Result<_>>()?,
    );
    frame["nodes"] = Value::Array(nodes);
    frame["attributes"] = Value::Object(attrs);
    Ok(frame)
}
