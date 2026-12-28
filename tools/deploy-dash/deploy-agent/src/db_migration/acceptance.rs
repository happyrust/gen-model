//! 按已落盘的任务验收；不信任浏览器提供的表名、数量、目标或 URL。
use super::{Action, Destination, catalog, failure, field, rejected, single_result, validate_name};
use crate::db_access::{self, Auth, DbError, DbTarget};
use crate::db_admin::err;
use crate::http::{Request, Response};
use crate::proto::{
    self, DbMigrationAcceptance as Check, DbMigrationApi as Api, DbMigrationCount as Count,
    DbMigrationReport as Report, DbMigrationState as State, JobState, error_code as code,
};
use crate::server::{Shared, Site};
use crate::surreal_cbor::Cbor;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::{Cursor, Read};
use std::time::Duration;

const HOLES: &str = "hole_data";
const RECORDS: &str = "HOLE_RECORD";
const MAX_BODY: usize = 64 * 1024 * 1024;
const MAX_JSON: u64 = 256 * 1024 * 1024;

pub(super) fn digest(t: &Destination) -> String {
    let mut hash = Sha256::new();
    for part in [&t.addr, &t.ns, &t.db] {
        hash.update(part.as_bytes());
        hash.update([0]);
    }
    format!("{:x}", hash.finalize())
}

fn compare_tables(report: &Report, target: &catalog::Catalog) -> Vec<Count> {
    report
        .tables
        .iter()
        .map(|row| {
            let actual = target.counts.get(&row.name).copied();
            let issue = match target.tables.get(&row.name) {
                None => "目标缺表",
                Some(t) if t.drop_writes || t.kind == proto::db_table_kind::VIEW => {
                    "目标不是可存储表"
                }
                _ if actual.is_none() => "目标行数未知，检查读取权限或超时",
                _ if row.total != Some(row.inserted) => "迁移写入数与源库不符",
                _ if actual != row.total => "目标行数与源库不符",
                _ => "",
            };
            Count {
                name: row.name.clone(),
                actual,
                passed: issue.is_empty(),
                message: if issue.is_empty() { "一致" } else { issue }.into(),
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
enum Endpoint {
    Holes,
    Records,
}

impl Endpoint {
    fn path(self) -> &'static str {
        match self {
            Self::Holes => "/get_hole_data_all",
            Self::Records => "/get_hole_record",
        }
    }

    fn table(self) -> &'static str {
        match self {
            Self::Holes => HOLES,
            Self::Records => RECORDS,
        }
    }

    async fn keys(
        self,
        dst: &DbTarget,
        auth: &Auth,
    ) -> Result<HashMap<String, String>, &'static str> {
        let sql = match self {
            Self::Holes => "SELECT _key AS k, Code AS v FROM hole_data TIMEOUT 15s;",
            Self::Records => {
                "SELECT record::id(id) AS k, crypto::sha256(data) AS v FROM HOLE_RECORD TIMEOUT 15s;"
            }
        };
        let reply = db_access::rpc(dst, auth, sql, vec![], Duration::from_secs(18))
            .await
            .map_err(failure)?;
        let Cbor::Array(rows) = single_result(reply)? else {
            return Err("无法读取孔洞标识");
        };
        let mut keys = HashMap::new();
        for row in rows {
            let Some(Cbor::Text(key)) = field(&row, "k") else {
                return Err("库中孔洞标识缺失或格式异常");
            };
            let Some(Cbor::Text(value)) = field(&row, "v") else {
                return Err("库中缺少 Code 或 data 字段");
            };
            if key.trim().is_empty() || keys.insert(key.clone(), value.clone()).is_some() {
                return Err("库中孔洞标识为空或重复");
            }
        }
        Ok(keys)
    }

    fn decode(
        self,
        body: Vec<u8>,
        keys: HashMap<String, String>,
    ) -> Result<(u64, bool), &'static str> {
        match self {
            Self::Holes => self.json(&body, keys),
            Self::Records => {
                let mut zip =
                    zip::ZipArchive::new(Cursor::new(body)).map_err(|_| "提资记录不是有效 ZIP")?;
                if zip.len() != 1 {
                    return Err("提资记录 ZIP 文件数异常");
                }
                let entry = zip
                    .by_name("hole_record_data.json")
                    .map_err(|_| "压缩包缺少 hole_record_data.json")?;
                let size = entry.size();
                if size > MAX_JSON {
                    return Err("提资记录解压大小超过限制");
                }
                let mut data = Vec::new();
                entry
                    .take(MAX_JSON + 1)
                    .read_to_end(&mut data)
                    .map_err(|_| "提资记录压缩包损坏")?;
                if data.len() as u64 != size {
                    return Err("提资记录解压长度异常");
                }
                self.json(&data, keys)
            }
        }
    }

    // 一次只反序列化一条记录；不向面板、审计或任务文件写孔洞标识和正文。
    fn json(
        self,
        data: &[u8],
        mut keys: HashMap<String, String>,
    ) -> Result<(u64, bool), &'static str> {
        use serde::de::{Deserializer, SeqAccess, Visitor};
        #[derive(Deserialize)]
        struct Row {
            _key: String,
            #[serde(rename = "Code")]
            code: Option<String>,
            #[serde(rename = "type")]
            noun: Option<String>,
            data: Option<String>,
        }
        struct Rows<'a>(Endpoint, &'a mut HashMap<String, String>);
        impl<'de> Visitor<'de> for Rows<'_> {
            type Value = (u64, bool);
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("孔洞数组")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut n = 0;
                let mut matched = true;
                while let Some(row) = seq.next_element::<Row>()? {
                    n += 1;
                    let expected = self.1.remove(&row._key);
                    matched &= expected.is_some()
                        && match self.0 {
                            Endpoint::Holes => row.code == expected,
                            Endpoint::Records => {
                                row.noun.is_some()
                                    && row.data.map(|data| {
                                        format!("{:x}", Sha256::digest(data.as_bytes()))
                                    }) == expected
                            }
                        };
                }
                Ok((n, matched && self.1.is_empty()))
            }
        }
        let mut parser = serde_json::Deserializer::from_slice(data);
        let result = parser
            .deserialize_seq(Rows(self, &mut keys))
            .map_err(|_| "返回的不是有效孔洞记录数组")?;
        parser.end().map_err(|_| "孔洞数组后有多余内容")?;
        Ok(result)
    }

    async fn probe(
        self,
        dst: &DbTarget,
        auth: &Auth,
        target: &catalog::Catalog,
        port: Option<u16>,
    ) -> Api {
        let mut api = Api {
            path: self.path().into(),
            ..Default::default()
        };
        let result = async {
            let port = port.ok_or("rs-server 未配置或已禁用")?;
            let (status, body) =
                db_access::local_get(port, self.path(), Duration::from_secs(45), MAX_BODY)
                    .await
                    .map_err(|e| match e {
                        DbError::Timeout => "等待 rs-server 响应超时",
                        DbError::TooLarge => "孔洞响应超过 64 MiB",
                        DbError::Down(_) => "无法连接 rs-server，请检查站点服务和端口",
                        _ => "rs-server 未返回完整响应，请检查孔洞数据格式和服务日志",
                    })?;
            api.status = Some(status);
            if status != 200 {
                return Err("接口请求失败");
            }
            let exists = target.tables.contains_key(self.table());
            let keys = if exists {
                self.keys(dst, auth).await?
            } else {
                HashMap::new()
            };
            let (rows, matched) = tokio::task::spawn_blocking(move || self.decode(body, keys))
                .await
                .map_err(|_| "解析孔洞数据中断")??;
            api.rows = Some(rows);
            if exists && target.counts.get(self.table()) != Some(&rows) {
                return Err("返回条数与目标库不符，请检查连接或缓存");
            }
            if !matched {
                return Err("记录标识或字段与目标库不符，请检查连接或缓存");
            }
            Ok(if exists {
                match self {
                    Self::Holes => "条数、标识和 Code 一致",
                    Self::Records => "条数、标识和 data 内容一致",
                }
            } else {
                "目标无此表，接口返回空数组"
            })
        }
        .await;
        api.passed = result.is_ok();
        api.message = match result {
            Ok(msg) | Err(msg) => msg.into(),
        };
        api
    }
}

async fn verify(site: &Site, report: &Report, check: &mut Check) -> Result<(), &'static str> {
    let names: HashSet<_> = report.tables.iter().map(|t| t.name.clone()).collect();
    if names.is_empty()
        || names.len() != report.tables.len()
        || names.iter().any(|n| !validate_name(n))
    {
        return Err("任务表清单为空、重复或无效");
    }
    let records = names.contains(RECORDS);
    let holes = names.contains(HOLES);
    if site.mock {
        let (_, target) = crate::db_mock::migration_catalogs(site);
        check.tables = compare_tables(report, &target);
        return Err("模拟站点只核对样例表，未请求真实 rs-server，不能通过正式验收");
    }
    let target = || {
        let dst = db_access::target(site.root()).map_err(failure)?;
        if digest(&dst.clone().into()) != report.target_digest {
            return Err("目标库已改变，请核对本站点数据库配置");
        }
        Ok(dst)
    };
    let dst = target()?;
    let auth = db_access::saved_viewer(site.root(), &dst)
        .ok_or("只读账号缺失，请刷新数据管理的表清单后重试")?;
    let mut selected = names;
    selected.insert(HOLES.into());
    let catalog = catalog::acceptance_counts(&dst, &auth, &selected).await?;
    check.tables = compare_tables(report, &catalog);
    let rs_port = || crate::meta_rules::rs_server_port(site).ok();
    let port = rs_port();
    // 先取提资 ZIP。旧版服务遇到无法反序列化的孔洞行时可能中止进程，仍要保留独立的提资检查结果。
    if records {
        check
            .apis
            .push(Endpoint::Records.probe(&dst, &auth, &catalog, port).await);
    }
    check
        .apis
        .push(Endpoint::Holes.probe(&dst, &auth, &catalog, port).await);
    check.apis.reverse();
    target()?;
    if port != rs_port() {
        return Err("rs-server 端口发生变化，请重新检查");
    }
    if !report.outstanding.is_empty() {
        return Err("仍有跳过或阻塞的业务表，不能整体验收");
    }
    if !holes && !records {
        return Err("本次未迁移孔洞表，无法核验孔洞数据");
    }
    if !check.tables.iter().all(|t| t.passed) {
        return Err("目标表或行数不一致，请查看逐表结果");
    }
    if !check.apis.iter().all(|a| a.passed) {
        return Err("孔洞接口检查未通过，修复后可重新检查");
    }
    Ok(())
}

async fn run(sh: &Shared, site: &Site, id: u64) -> Result<proto::JobDetail, Response> {
    let _scan = site
        .migrations
        .comparing
        .try_lock()
        .map_err(|_| rejected("站点正在比对或验收，请稍后重试"))?;
    let _submit = site
        .submit
        .try_lock()
        .map_err(|_| rejected("站点正在提交任务，请稍后重试"))?;
    if let Some(active) = site.active_job_id() {
        return Err(crate::server::busy(active));
    }
    let job = site
        .migration_job(id)
        .ok_or_else(|| err(404, code::NOT_FOUND, "没有这条迁移任务"))?;
    let report = job.migration.ok_or_else(|| rejected("任务没有迁移明细"))?;
    if job.state != JobState::Done
        || !matches!(job.exit_code, Some(0 | proto::EXIT_PARTIAL))
        || report.pending_file.is_some()
        || report.tables.iter().any(|t| {
            t.state != State::Succeeded
                || !matches!(t.action, Some(Action::ClearImport | Action::CreateImport))
                || t.total.is_none()
        })
    {
        return Err(rejected("任务未正常写入，不能验收"));
    }
    if report.target_digest.is_empty() {
        return Err(rejected("历史任务未记录目标库标识，无法安全验收"));
    }
    // 重查时先撤销旧结论，代理异常退出也不能继续显示上次通过。
    if job.migration_acceptance.is_some() {
        site.record_migration_check(id, None)?;
        sh.publish(site);
    }
    let mut check = Check {
        expected: report.tables.len(),
        ..Default::default()
    };
    let outcome = tokio::time::timeout(Duration::from_secs(180), verify(site, &report, &mut check))
        .await
        .unwrap_or(Err("验收超时，请稍后重试"));
    check.checked_at = crate::timefmt::now_iso();
    check.matched = check.tables.iter().filter(|t| t.passed).count();
    check.passed = outcome.is_ok() && job.exit_code == Some(0);
    check.message = match outcome {
        Ok(()) if check.passed => "迁移验收通过",
        Ok(()) => "任务只部分完成，不能整体验收",
        Err(reason) => reason,
    }
    .into();
    let job = site.record_migration_check(id, Some(check))?;
    sh.publish(site);
    Ok(proto::JobDetail {
        schema: proto::SCHEMA,
        agent_version: crate::AGENT_VERSION.into(),
        job,
    })
}

pub(super) async fn handle(sh: &Shared, site: &Site, req: &Request) -> Response {
    let request = serde_json::from_slice::<proto::DbMigrationVerify>(&req.body);
    let id = request.as_ref().ok().map(|r| r.job_id);
    let result = match request {
        Ok(body) => run(sh, site, body.job_id).await,
        Err(_) => Err(err(400, code::BAD_REQUEST, "请仅提供迁移任务编号")),
    };
    let check = result
        .as_ref()
        .ok()
        .and_then(|r| r.job.migration_acceptance.as_ref());
    let audit = serde_json::json!({
        "expected": check.map(|c| c.expected),
        "matched": check.map(|c| c.matched),
        "apis": check.map(|c| &c.apis),
    });
    let outcome = match check {
        Some(c) if c.passed => "passed",
        Some(_) => "failed",
        None => "rejected",
    };
    sh.audit(req, "db.migration.verify", audit, id, None, outcome);
    result
        .map(|detail| {
            Response::json(200, proto::encode(&detail)).with_header("Cache-Control", "no-store")
        })
        .unwrap_or_else(|r| r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_empty_and_unknown_are_distinct() {
        let report = Report {
            tables: vec![proto::DbMigrationProgress {
                name: HOLES.into(),
                total: Some(0),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut target = catalog::Catalog::default();
        assert_eq!(compare_tables(&report, &target)[0].message, "目标缺表");
        target
            .tables
            .insert(HOLES.into(), catalog::Schema::default());
        assert!(!compare_tables(&report, &target)[0].passed);
        target.counts.insert(HOLES.into(), 0);
        assert!(compare_tables(&report, &target)[0].passed);
        target.tables.get_mut(HOLES).unwrap().drop_writes = true;
        assert!(!compare_tables(&report, &target)[0].passed);
    }

    #[test]
    fn hole_arrays_check_shape_keys_and_values_without_requiring_order() {
        let keys = || {
            HashMap::from([
                ("x".to_string(), "A".to_string()),
                ("y".to_string(), "B".to_string()),
            ])
        };
        let decode = |data: &[u8]| Endpoint::Holes.json(data, keys());
        assert_eq!(
            decode(br#"[{"_key":"y","Code":"B"},{"_key":"x","Code":"A"}]"#),
            Ok((2, true))
        );
        assert_eq!(
            decode(br#"[{"_key":"x","Code":"A"},{"_key":"x","Code":"A"}]"#),
            Ok((2, false))
        );
        assert_eq!(
            decode(br#"[{"_key":"x"},{"_key":"y","Code":"B"}]"#),
            Ok((2, false))
        );
        assert!(decode(b"[] trailing").is_err());
        assert!(decode(b"<html>error</html>").is_err());
        assert!(decode(br#"{"error":"bad"}"#).is_err());
        assert!(
            Endpoint::Records
                .decode(b"[]".to_vec(), HashMap::new())
                .is_err()
        );
    }
}
