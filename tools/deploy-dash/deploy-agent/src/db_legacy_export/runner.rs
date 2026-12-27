use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use super::project::{self, field, is_none, object, record, record_key, record_table};
use crate::db_access::{self, DbError, DbTarget};
use crate::surreal_cbor::{self, Cbor, RpcReply};

pub(super) const TIMEOUT: Duration = Duration::from_secs(60);
const PAGE_BYTES: usize = 2 * 1024 * 1024;
pub(super) type Result<T> = std::result::Result<T, &'static str>;
pub(super) type Vars = Vec<(String, Cbor)>;

fn number(value: Option<&Cbor>) -> Option<u32> {
    match value {
        Some(Cbor::Int(n)) => u32::try_from(*n).ok(),
        _ => None,
    }
}

pub(super) fn single(reply: RpcReply) -> Result<Cbor> {
    match reply {
        RpcReply::Statements(mut s) if s.len() == 1 && s[0].ok => Ok(s.remove(0).result),
        _ => Err("数据库未确认操作，请核对权限、数据类型和版本"),
    }
}

pub(super) async fn read(root: &Path, t: &DbTarget, sql: &str, vars: Vars) -> Result<Cbor> {
    single(
        db_access::read_rpc(root, t, sql, vars, TIMEOUT)
            .await
            .map_err(|_| "读取站点新库失败")?,
    )
}

pub(super) async fn page(
    root: &Path,
    t: &DbTarget,
    table: &str,
    last: Option<&Cbor>,
    limit: &mut usize,
    destination: bool,
) -> Result<Vec<Cbor>> {
    loop {
        let mut vars = vec![
            ("tb".into(), Cbor::Text(table.into())),
            ("lim".into(), Cbor::Int(*limit as i128)),
        ];
        let sql = if let Some(last) = last {
            vars.push(("last".into(), last.clone()));
            "SELECT * FROM type::thing($tb, record::id($last)>..) LIMIT $lim;"
        } else {
            "SELECT * FROM type::table($tb) LIMIT $lim;"
        };
        // 同一工程的实例和管段可能分属两代存储格式。只在内联值缺失时解引用原值表。
        let model_sql;
        let sql = if !destination && matches!(table, "inst_relate" | "tubi_relate") {
            model_sql = sql.replacen(
                "SELECT *",
                "SELECT *, (aabb_d ?? aabb.d) AS aabb_d, (world_trans_d ?? world_trans.d) AS world_trans_d",
                1,
            );
            model_sql.as_str()
        } else {
            sql
        };
        let reply = if destination {
            db_access::rpc(
                t,
                &crate::db_access::Auth::ExternalOwner,
                sql,
                vars,
                TIMEOUT,
            )
            .await
        } else {
            db_access::read_rpc(root, t, sql, vars, TIMEOUT).await
        };
        let reply = match reply {
            Err(DbError::TooLarge) if *limit > 1 => {
                *limit /= 2;
                continue;
            }
            Err(_) => return Err("旧库导出分页读取失败"),
            Ok(reply) => reply,
        };
        let Cbor::Array(mut rows) = single(reply)? else {
            return Err("分页结果格式错误");
        };
        if rows.len() > *limit {
            return Err("分页返回行数超过限制");
        }
        let mut bytes = 0;
        for (i, row) in rows.iter().enumerate() {
            let id = field(row, "id").ok_or("记录缺少 id")?;
            if record_table(id) != Some(table) || Some(id) == last {
                return Err("分页记录键错误");
            }
            bytes += surreal_cbor::encode(row).len();
            if bytes > PAGE_BYTES {
                if i == 0 {
                    return Err("单行超过导出批次上限");
                }
                *limit = i;
                rows.truncate(i);
                break;
            }
        }
        return Ok(rows);
    }
}

fn baked(row: &Cbor) -> Result<bool> {
    match field(row, "booled_id").filter(|v| !is_none(v)) {
        None => Ok(false),
        Some(Cbor::Text(id)) => Ok(!id.is_empty() && !id.eq_ignore_ascii_case("none")),
        _ => Err("烘焙网格编号格式错误"),
    }
}

// 历史键为 [原记录的字符串键, sesno]，不能把别的构件或当前版本当成前一版。
fn previous(id: &Cbor, seq: u32, refs: &[Cbor]) -> Option<Cbor> {
    let key = record_key(id)?;
    refs.iter()
        .filter_map(|link| {
            if record_table(link) != Some("pe") {
                return None;
            }
            let Cbor::Array(parts) = record_key(link)? else {
                return None;
            };
            let [original, version] = parts.as_slice() else {
                return None;
            };
            let version = number(Some(version))?;
            (original == key && version < seq).then_some((version, link))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, link)| link.clone())
}

fn set(row: &mut Cbor, key: &str, value: Option<Cbor>) {
    let Cbor::Map(entries) = row else {
        unreachable!()
    };
    entries.retain(|(k, _)| !matches!(k,Cbor::Text(s) if s == key));
    if let Some(v) = value {
        entries.push((Cbor::Text(key.into()), v));
    }
}

fn text_key(row: &Cbor) -> Option<&str> {
    match record_key(field(row, "id")?)? {
        Cbor::Text(s) => Some(s),
        _ => None,
    }
}

async fn supplements(root: &Path, src: &DbTarget, table: &str, rows: &mut [Cbor]) -> Result<()> {
    let (related, sql) = match table {
        "pe" => ("his_pe", "SELECT id, refnos FROM $ids;"),
        "inst_info" => ("pe_ptset", "SELECT id, ptset FROM $ids;"),
        _ => return Ok(()),
    };
    let ids: Vec<_> = rows
        .iter()
        .filter_map(text_key)
        .map(|s| record(related, Cbor::Text(s.into())))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let Cbor::Array(data) = read(root, src, sql, vec![("ids".into(), Cbor::Array(ids))]).await?
    else {
        return Err("读取历史构件或点集失败");
    };
    let mut sources = BTreeMap::new();
    for item in &data {
        sources.insert(text_key(item).ok_or("关联记录键错误")?, item);
    }
    for row in rows {
        let Some(key) = text_key(row) else { continue };
        let item = sources.get(key).copied();
        if table == "pe" {
            if field(row, "old_pe").is_none_or(is_none)
                && let Some(seq) = number(field(row, "sesno"))
                && let Some(Cbor::Array(refs)) = item.and_then(|v| field(v, "refnos"))
                && let Some(old) = previous(field(row, "id").unwrap(), seq, refs)
            {
                set(row, "old_pe", Some(old));
            }
        } else if field(row, "ptset")
            .is_none_or(|v| is_none(v) || field(v, "legacy_export") == Some(&Cbor::Bool(true)))
        {
            set(
                row,
                "ptset",
                item.map(project::point_set).transpose()?.flatten(),
            );
        }
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Batch {
    pub rows: Vec<Cbor>,
    pub infos: Vec<Cbor>,
    pub boxes: Vec<Cbor>,
    pub transforms: Vec<Cbor>,
}

pub(super) async fn prepare(
    root: &Path,
    src: &DbTarget,
    table: &str,
    mut rows: Vec<Cbor>,
) -> Result<Batch> {
    let rule = super::catalog::projection(table).ok_or("不支持的旧库导出表")?;
    supplements(root, src, table, &mut rows).await?;
    let mut infos = Vec::new();
    let mut boxes = Vec::new();
    let mut transforms = Vec::new();
    for row in &mut rows {
        if matches!(table, "inst_relate" | "tubi_relate") {
            let patch = project::model_patch(table, row)?;
            boxes.push(project::inline_value(row, "aabb_d").ok_or("缺少世界盒")?);
            transforms.push(project::inline_value(row, "world_trans_d").ok_or("缺少世界变换")?);
            for (key, value) in patch.apply(Vec::new(), table) {
                set(row, &key, Some(value));
            }
            if table == "inst_relate" {
                if baked(row)? {
                    let out = field(row, "out").unwrap();
                    if record_key(out) == field(row, "id").and_then(record_key) {
                        let mut info = object([
                            ("id".into(), out.clone()),
                            ("visible".into(), Cbor::Bool(true)),
                        ]);
                        for (k, v) in [
                            ("noun", "generic"),
                            ("generic_type", "generic"),
                            ("dbnum", "dbnum"),
                            ("model_sesno", "model_sesno"),
                        ] {
                            set(&mut info, k, field(row, v).cloned());
                        }
                        infos.push(info);
                    }
                } else {
                    set(row, "booled_id", None);
                }
            }
        }
        if rule.relation
            && ["in", "out"]
                .iter()
                .any(|k| field(row, k).and_then(record_table).is_none())
        {
            return Err("关系记录缺少有效端点");
        }
    }
    supplements(root, src, "inst_info", &mut infos).await?;
    Ok(Batch {
        rows,
        infos,
        boxes: project::value_table_rows(project::AABB_TABLE, project::AABB_KEY_PREFIX, &boxes),
        transforms: project::value_table_rows(
            project::TRANS_TABLE,
            project::TRANS_KEY_PREFIX,
            &transforms,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surreal_cbor::parse_literal;

    #[test]
    fn previous_uses_the_latest_earlier_version_of_the_same_element() {
        let id = parse_literal("pe:8000_20").unwrap();
        let Cbor::Array(refs) = parse_literal(
            "[pe:['8000_20',6], pe:['8000_20',3], pe:['8000_21',7], pe:['8000_20',8], BRAN:['8000_20',7]]"
        ).unwrap() else { unreachable!() };
        assert_eq!(previous(&id, 8, &refs), Some(refs[0].clone()));
        assert_eq!(previous(&id, 3, &refs), None);
    }

    #[test]
    fn baked_uses_only_valid_mesh_ids() {
        for (literal, expected) in [
            ("NONE", false),
            ("NULL", false),
            ("''", false),
            ("'nOnE'", false),
            ("'abc'", true),
        ] {
            let row = parse_literal(&format!("{{ booled_id: {literal} }}")).unwrap();
            assert_eq!(baked(&row), Ok(expected));
        }
    }
}
