//! 新库停写快照的证据。只核对已落库的完成状态，不要求文件最新，不触发入队。
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use super::project::{field, is_none, object, value_hash};
use super::runner::{self, Result};
use crate::db_access::DbTarget;
use crate::surreal_cbor::Cbor;

#[derive(Clone, Default, PartialEq)]
pub(super) struct Evidence {
    pub digest: String,
    pub gaps: Vec<String>,
}

fn text<'a>(row: &'a Cbor, name: &str) -> Option<&'a str> {
    match field(row, name)? {
        Cbor::Text(s) => Some(s),
        _ => None,
    }
}

fn int(row: &Cbor, key: &str) -> Option<i64> {
    match field(row, key)? {
        Cbor::Int(i) => i64::try_from(*i).ok(),
        _ => None,
    }
}

fn by_db(rows: &Cbor) -> Result<BTreeMap<u32, &Cbor>> {
    let Cbor::Array(rows) = rows else {
        return Err("源库状态无法解析");
    };
    let mut map = BTreeMap::new();
    for row in rows {
        let Some(db) = int(row, "dbnum").and_then(|n| u32::try_from(n).ok()) else {
            continue;
        };
        if map.insert(db, row).is_some() {
            return Err("源库库号状态重复");
        }
    }
    Ok(map)
}

fn status_config(root: &Path) -> Option<(String, bool)> {
    use crate::{config::site_paths, stackcfg};
    let stack = stackcfg::read_toml_file(&site_paths::stack_toml(root))?;
    let wd = stack
        .get("backend")
        .and_then(|v| v.get("work_dir"))
        .and_then(|x| x.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("work/backend");
    let opts =
        stackcfg::read_toml_file(&stackcfg::resolve_cfg_path(root, wd).join("DbOption.toml"))?;
    let name = opts
        .get("mdb_name")?
        .as_str()?
        .trim()
        .trim_start_matches('/');
    if name.is_empty() {
        return None;
    }
    Some((
        name.into(),
        opts.get("room_enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(true),
    ))
}

fn query_arg(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

async fn full_status(port: u16, src: &DbTarget, mdb: &str) -> Result<Option<Value>> {
    if port == 0 {
        return Ok(None);
    }
    let path = format!(
        "/api/v1/dbnums?project={}&mdb={}&namespace={}",
        query_arg(&src.db),
        query_arg(mdb),
        query_arg(&src.ns)
    );
    let Ok((code, body)) =
        crate::server::send_backend_json("GET", port, &path, "", runner::TIMEOUT).await
    else {
        return Ok(None);
    };
    if matches!(code, 400 | 409 | 422) {
        return Err("后端拒绝当前工程、命名空间或 MDB，请核对源库身份");
    }
    if code != 200 {
        return Ok(None);
    }
    Ok(serde_json::from_str(&body).ok())
}

pub(super) async fn collect(root: &Path, src: &DbTarget, port: u16) -> Result<Evidence> {
    // 控制表只读；查询报错直接停，不把失败解释为空。
    let signature = runner::read(
        root,
        src,
        "SELECT project, namespace, data_face, schema_version FROM data_face_signature:current;",
        vec![],
    )
    .await?;
    let writes = runner::read(
        root,
        src,
        "SELECT dbnum, status, end_sesno, finished_at FROM dbnum_write_state ORDER BY dbnum;",
        vec![],
    )
    .await?;
    let marks = runner::read(
        root,src,
        "SELECT dbnum, db_type, state_revision, applied_sesno, model_sesno, confirmed_empty_baseline_sesno, \
         model_room_generation, model_room_stray_generations, model_dead_roots FROM dbnum_watermark ORDER BY dbnum;",
        vec![]
    ).await?;
    let counts = runner::read(
        root,
        src,
        "SELECT dbnum, count() AS n FROM pe WHERE dbnum != NONE GROUP BY dbnum ORDER BY dbnum;",
        vec![],
    )
    .await?;
    let (mdb, rooms) = status_config(root).unwrap_or_default();
    let status = if mdb.is_empty() {
        None
    } else {
        full_status(port, src, &mdb).await?
    };
    evaluate(
        src,
        &mdb,
        rooms,
        status.as_ref(),
        &signature,
        &writes,
        &marks,
        &counts,
    )
}

#[allow(clippy::too_many_arguments)]
fn evaluate(
    src: &DbTarget,
    mdb: &str,
    rooms: bool,
    status: Option<&Value>,
    signature: &Cbor,
    writes: &Cbor,
    marks: &Cbor,
    counts: &Cbor,
) -> Result<Evidence> {
    let mut gaps = BTreeSet::new();
    let Cbor::Array(sig) = signature else {
        return Err("无法确认源库身份");
    };
    if let [s] = sig.as_slice() {
        if text(s, "project") != Some(&src.db)
            || text(s, "namespace") != Some(&src.ns)
            || text(s, "data_face") != Some("ingest")
        {
            return Err("源库身份与当前站点不符或不是持久导入数据面");
        }
        if int(s, "schema_version").is_none() {
            gaps.insert("缺少源库版本证据".to_owned());
        }
    } else {
        gaps.insert("缺少源库归属签名".to_owned());
    }
    let Cbor::Array(ws) = writes else {
        return Err("无法确认源库写入状态");
    };
    if ws.iter().any(|s| text(s, "status") == Some("writing")) {
        return Err("新库存在未完成写入，禁止镜像");
    }
    if ws
        .iter()
        .any(|s| text(s, "status") != Some("finished") || int(s, "dbnum").is_none())
    {
        gaps.insert("存在无法核实的写入状态".into());
    }
    let written = by_db(writes)?;
    let wm = by_db(marks)?;
    let rows = by_db(counts)?;
    let report = status.unwrap_or(&Value::Null);
    let scope = &report["mirror_scope"];
    if !scope.is_null()
        && (scope["project"] != src.db
            || scope["mdb"].as_str().map(|x| x.trim_start_matches('/')) != Some(mdb)
            || report["data_face"] != "ingest")
    {
        return Err("后端登记的项目、MDB 或数据面与新库不一致");
    }
    let expected = scope["dbnums"]
        .as_array()
        .and_then(|v| {
            v.iter()
                .map(|n| u32::try_from(n.as_u64()?).ok().filter(|k| *k != 0))
                .collect::<Option<BTreeSet<_>>>()
        })
        .unwrap_or_default();
    if expected.is_empty() {
        gaps.insert("无法获取完整的 MDB 登记及额外库范围".to_owned());
    }
    let mut states = BTreeMap::new();
    for row in report["dbnums"].as_array().into_iter().flatten() {
        if let Some(n) = row["dbnum"].as_u64().and_then(|n| u32::try_from(n).ok()) {
            if states.insert(n, row).is_some() {
                return Err("后端库号重复");
            }
            if row["write_state"]["status"] == "writing" {
                return Err("新库仍有写入任务");
            }
        }
    }
    let mut fingerprint = Vec::new();
    for n in &expected {
        let Some(m) = wm.get(n) else {
            gaps.insert(format!("库 {n} 缺少数据水位"));
            continue;
        };
        let Some(s) = states.get(n) else {
            gaps.insert(format!("库 {n} 缺少后端完整状态"));
            continue;
        };
        let data = int(m, "applied_sesno");
        let empty = data.is_some() && data == int(m, "confirmed_empty_baseline_sesno");
        if s["initialized"] != true
            || s["excluded"] != false
            || s["blocked"] != false
            || s["not_in_project"] == true
            || !data.is_some_and(|i| i > 0)
            || s["applied_sesno"].as_i64() != data
            || (!empty
                && !rows
                    .get(n)
                    .is_some_and(|x| int(x, "n").is_some_and(|v| v > 0)))
        {
            gaps.insert(format!("库 {n} 数据或空基线未证实"));
        }
        if !written.get(n).is_some_and(|x| {
            text(x, "status") == Some("finished")
                && field(x, "finished_at").is_some_and(|v| !is_none(v))
        }) || s["write_state"]["status"] != "finished"
        {
            gaps.insert(format!("库 {n} 缺少写入完成标记"));
        }
        if !matches!(text(m, "db_type"), Some("DESI" | "ISOD")) {
            gaps.insert(format!("库 {n} 缺少有效的设计库类型"));
        }
        if !matches!(text(m, "db_type"), Some("ISOD")) {
            if s["model_verdict"] != "in_sync"
                || int(m, "model_sesno") != data
                || s["model_sesno"].as_i64() != data
                || int(m, "model_dead_roots").unwrap_or(0) > 0
                || s["model_chasing_roots"] != 0
                || s["model_dead_roots"] != 0
                || !s["rebuild_request"].is_null()
            {
                gaps.insert(format!("库 {n} 模型尚未证实完整"));
            }
            if rooms
                && (s["room_alignment"]["current"] != true
                    || !s["room_pending_reason"].is_null()
                    || text(m, "model_room_generation").is_none()
                    || text(m, "model_room_generation")
                        != s["room_alignment"]["resident_generation"].as_str()
                    || matches!(field(m,"model_room_stray_generations"),Some(Cbor::Array(v)) if !v.is_empty()))
            {
                gaps.insert(format!("库 {n} 房间归属未就绪"));
            }
        }
        fingerprint.push(serde_json::json!([
            n,
            s["model_verdict"],
            s["room_alignment"],
            s["write_state"]
        ]));
    }
    let digest = value_hash(&object([
        ("signature".into(), signature.clone()),
        ("writes".into(), writes.clone()),
        ("watermarks".into(), marks.clone()),
        ("counts".into(), counts.clone()),
        (
            "scope".into(),
            Cbor::Text(serde_json::json!([mdb, rooms, expected, fingerprint]).to_string()),
        ),
    ]));
    Ok(Evidence {
        digest,
        gaps: gaps.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surreal_cbor::parse_literal;
    use serde_json::json;

    fn source() -> DbTarget {
        DbTarget::external(
            String::new(),
            crate::proto::DbMigrationConnect {
                host: String::new(),
                port: 0,
                ns: "ns".into(),
                db: "demo".into(),
                user: String::new(),
                password: String::new(),
            },
        )
    }

    #[test]
    fn a_complete_frozen_database_needs_no_newer_file_session() {
        let sig =
            parse_literal("[{project:'demo',namespace:'ns',data_face:'ingest',schema_version:1}]")
                .unwrap();
        let markers =
            parse_literal("[{dbnum:11,status:'finished',finished_at:'checked'}]").unwrap();
        let marks = parse_literal(
            "[{dbnum:11,db_type:'DESI',applied_sesno:4,model_sesno:4,model_room_generation:'A'}]",
        )
        .unwrap();
        let counts = parse_literal("[{dbnum:11,n:1}]").unwrap();
        let status = json!({"data_face":"ingest","mirror_scope":{"project":"demo","mdb":"ALL","dbnums":[11]},
        "dbnums":[{"dbnum":11,"initialized":true,"excluded":false,"blocked":false,"applied_sesno":4,"file_latest_sesno":12,
        "model_sesno":4,"model_verdict":"in_sync","model_chasing_roots":0,"model_dead_roots":0,"room_alignment":{"resident_generation":"A","current":true},"write_state":{"status":"finished"}}]});
        let check = |s: &Value, w: &Cbor, m: &Cbor, c: &Cbor| {
            evaluate(&source(), "ALL", true, Some(s), &sig, w, m, c)
        };
        assert!(
            check(&status, &markers, &marks, &counts)
                .unwrap()
                .gaps
                .is_empty()
        );
        let empty = Cbor::Array(vec![]);
        for (k, v) in [
            ("initialized", json!(false)),
            ("model_verdict", json!("lagging")),
            ("write_state", Value::Null),
            ("room_alignment", Value::Null),
            ("room_pending_reason", json!("debt")),
        ] {
            let mut changed = status.clone();
            changed["dbnums"][0][k] = v;
            assert!(
                !check(&changed, &markers, &marks, &counts)
                    .unwrap()
                    .gaps
                    .is_empty(),
                "{k}"
            );
        }
        assert!(
            !check(&status, &markers, &marks, &empty)
                .unwrap()
                .gaps
                .is_empty()
        );
        let confirmed=parse_literal("[{dbnum:11,db_type:'DESI',applied_sesno:4,model_sesno:4,model_room_generation:'A',confirmed_empty_baseline_sesno:4}]").unwrap();
        assert!(
            check(&status, &markers, &confirmed, &empty)
                .unwrap()
                .gaps
                .is_empty()
        );
        let mut partial = status.clone();
        partial["mirror_scope"]["dbnums"] = json!([11, 12]);
        assert!(
            !check(&partial, &markers, &marks, &counts)
                .unwrap()
                .gaps
                .is_empty()
        );
        let mut wrong = status.clone();
        wrong["mirror_scope"]["project"] = json!("other");
        assert!(check(&wrong, &markers, &marks, &counts).is_err());
        let writing = parse_literal("[{dbnum:99,status:'writing'}]").unwrap();
        assert!(check(&status, &writing, &marks, &counts).is_err());
    }
}
