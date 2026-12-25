//! 几何输入按设计窗外的依赖共享。原设计版本跟随几何行，完整摘要绑定二者。
use aios_increment::surql::{escape_surql_str, sha256_hex};
use serde_json::Value;
use surrealdb::{Surreal, engine::any::Any};

use super::{memory_store::RootReceipt, types::ModelTarget};

#[derive(Default)]
pub(super) struct GeometryInput {
    pub(super) field: String,
    pub(super) insert: String,
}

impl GeometryInput {
    pub(super) fn of(receipt: Option<&RootReceipt>) -> anyhow::Result<Self> {
        let Some(receipt) = receipt else {
            return Ok(Self::default());
        };
        let Some(target) = receipt.model_target.as_ref() else {
            return Ok(Self::default());
        };
        anyhow::ensure!(
            target.design.session == receipt.source_sesno && target.design.session != 0,
            "geometry input session does not match publication session"
        );
        let full_key = sha256_hex(&serde_json::to_vec(target)?);
        let mut shared = target.clone();
        let session = std::mem::take(&mut shared.design.session);
        let digest = std::mem::take(&mut shared.design.digest);
        let payload = serde_json::to_string(&shared)?;
        let key = sha256_hex(payload.as_bytes());
        let version = serde_json::to_string(&(&key, session, digest))?;
        Ok(Self {
            field: format!(
                ",input_sha256:'{full_key}',input_version:'{}'",
                escape_surql_str(&version)
            ),
            insert: format!(
                "INSERT IGNORE INTO model_input [{{id:model_input:⟨{key}⟩,payload:'{}'}}] RETURN NONE;\n",
                escape_surql_str(&payload)
            ),
        })
    }
}

/// 先检查全部原始行，再去重。旧格式的完整输入从原摘要回读，不以当前目录补证。
pub(super) fn common_input<'a>(
    mut rows: impl Iterator<Item = &'a Value>,
) -> Option<(&'a str, Option<&'a str>)> {
    fn identity(row: &Value) -> Option<(&str, Option<&str>)> {
        let key = row.get("input_sha256")?.as_str()?;
        let version = match row.get("input_version") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_str()?),
        };
        Some((key, version))
    }
    let first = identity(rows.next()?)?;
    rows.all(|row| identity(row) == Some(first)).then_some(first)
}

pub(super) async fn read(
    db: &Surreal<Any>,
    (full_key, version): (&str, Option<&str>),
    dbnum: u32,
    latest_row: u32,
) -> anyhow::Result<Option<ModelTarget>> {
    let stamp = match version {
        Some(v) => match serde_json::from_str::<(String, u32, String)>(v) {
            Ok(s) if s.1 > 0 => Some(s),
            _ => return Ok(None),
        },
        None => None,
    };
    let key = stamp.as_ref().map_or(full_key, |s| s.0.as_str());
    if key.len() != 64 || !key.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let mut response = db
        .query("SELECT VALUE payload FROM ONLY type::thing('model_input', $key);")
        .bind(("key", key.to_owned()))
        .await?
        .check()?;
    let payload: Option<String> = response.take(0)?;
    let Some(payload) = payload.filter(|s| sha256_hex(s.as_bytes()) == key) else {
        return Ok(None);
    };
    let Ok(mut target) = serde_json::from_str::<ModelTarget>(&payload) else {
        return Ok(None);
    };
    if let Some((_, session, digest)) = stamp {
        if target.design.session != 0 || !target.design.digest.is_empty() {
            return Ok(None);
        }
        target.design.session = session;
        target.design.digest = digest;
        if sha256_hex(&serde_json::to_vec(&target)?) != full_key {
            return Ok(None);
        }
    }
    Ok((target.design.dbnum == dbnum && target.design.session >= latest_row).then_some(target))
}
