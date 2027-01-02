//! 每个项目保留一份稀疏覆盖表。提交和原始审计事件共用同一笔数据库事务。
//! 使用绑定参数存 JSON 文本，避免用户输入、空值和 RefNo 被 SurrealQL 转型。
use super::domain::*;
use crate::{ApiError, ServiceIdentity};
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use surrealdb::{Surreal, engine::any::Any};

pub type Db = Surreal<Any>;
#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub revision: u64,
    pub values: Overrides,
    /// 即使恢复自动归属，也要能检测到该构件在原始批次之后被修改过。
    pub latest: std::collections::BTreeMap<String, String>,
}
pub fn key(identity: &ServiceIdentity) -> String {
    // 持久化主键须在工具链和进程升级后保持不变。各段编码成十六进制，避免分隔符歧义。
    let mut key = String::from("p");
    for part in [&identity.project, &identity.mdb, &identity.namespace] {
        key.push('_');
        for byte in part.bytes() {
            write!(&mut key, "{byte:02x}").expect("写入字符串");
        }
    }
    key
}
pub fn failure(e: impl std::fmt::Display) -> ApiError {
    log::error!("房间纠正持久化失败: {e}");
    ApiError::service_unavailable(
        "room_assignment.storage",
        "房间纠正记录暂不可用，请刷新重试",
    )
}
pub async fn snapshot(db: &Db, scope: &str) -> Result<Snapshot, ApiError> {
    let mut r = db
        .query(format!(
            "SELECT VALUE payload FROM room_assignment_override:{scope};"
        ))
        .await
        .map_err(failure)?
        .check()
        .map_err(failure)?;
    let rows: Vec<String> = r.take(0).map_err(failure)?;
    Ok(match rows.first() {
        Some(s) => serde_json::from_str(s).map_err(failure)?,
        None => Snapshot::default(),
    })
}
pub async fn event(db: &Db, scope: &str, id: &str) -> Result<Option<History>, ApiError> {
    if !(1..=96).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return Err(ApiError::bad_request("批次号格式无效"));
    }
    let mut r = db
        .query(format!(
            "SELECT VALUE payload FROM room_assignment_history:{scope}_{id};"
        ))
        .await
        .map_err(failure)?
        .check()
        .map_err(failure)?;
    let rows: Vec<String> = r.take(0).map_err(failure)?;
    rows.first()
        .map(|s| serde_json::from_str(s).map_err(failure))
        .transpose()
}
pub async fn history(
    db: &Db,
    scope: &str,
    start: usize,
    limit: usize,
) -> Result<Vec<History>, ApiError> {
    let mut r=db.query("SELECT payload, seq FROM room_assignment_history WHERE scope_id=$scope ORDER BY seq DESC LIMIT $limit START $start;")
        .bind(("scope",scope.to_owned())).bind(("limit",limit)).bind(("start",start))
        .await.map_err(failure)?.check().map_err(failure)?;
    #[derive(Deserialize)]
    struct Entry {
        payload: String,
    }
    let rows: Vec<Entry> = r.take(0).map_err(failure)?;
    rows.into_iter()
        .map(|r| serde_json::from_str(&r.payload).map_err(failure))
        .collect()
}
pub async fn commit(
    db: &Db,
    scope: &str,
    mut state: Snapshot,
    log: &History,
    epoch: u64,
) -> Result<(), ApiError> {
    let previous = state.revision;
    state.revision += 1;
    for c in &log.changes {
        let id = &c.before.refno;
        state.latest.insert(id.clone(), log.batch.clone());
        if let Some(v) = &c.after.correction {
            state.values.insert(id.clone(), v.clone());
        } else {
            state.values.remove(id);
        }
    }
    let sql=format!("BEGIN TRANSACTION;
        LET $prev = (SELECT VALUE seq FROM room_assignment_override:{scope})[0] ?? 0;
        LET $geo = (SELECT VALUE `value` FROM room_member_epoch:current)[0] ?? 0;
        IF $prev != $previous OR $geo != $epoch {{ THROW 'assignment_stale'; }};
        UPSERT room_assignment_override:{scope} SET seq=$seq, payload=$snapshot;
        CREATE ONLY room_assignment_history:{scope}_{} SET scope_id=$scope, seq=$seq, payload=$event;
        COMMIT TRANSACTION;",log.batch);
    let resp = db
        .query(sql)
        .bind(("previous", previous))
        .bind(("epoch", epoch))
        .bind(("seq", state.revision))
        .bind(("scope", scope.to_owned()))
        .bind(("snapshot", serde_json::to_string(&state).map_err(failure)?))
        .bind(("event", serde_json::to_string(log).map_err(failure)?))
        .await
        .map_err(failure)?;
    if let Err(e) = resp.check() {
        if e.to_string().contains("assignment_stale")
            || snapshot(db, scope).await?.revision != previous
        {
            return Err(ApiError::conflict("房间归属已更新，请重新预览"));
        }
        return Err(failure(e));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn atomic_history_and_compare_exchange() {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("test").use_db("room_assignment").await.unwrap();
        let edit = Edit {
            action: Action::Add,
            refnos: Rooms::from(["x".into()]),
            from: None,
            to: Some("r".into()),
            primary: None,
            allow_empty: false,
            undo_batch: None,
        };
        let valid = Rooms::from(["r".into()]);
        let changes = plan(
            &edit,
            &[(
                "x".into(),
                Assignment::resolve("x".into(), Rooms::new(), None, None, &valid),
            )]
            .into(),
            &valid,
            &Default::default(),
            None,
            "a",
        )
        .unwrap();
        let mut e = History {
            batch: "a".into(),
            actor: "test".into(),
            time: "now".into(),
            reason: "复核 ' / 中文".into(),
            edit,
            changes,
            revision: "1".into(),
            previous_revision: "0".into(),
        };
        let start = snapshot(&db, "p1").await.unwrap();
        commit(&db, "p1", start.clone(), &e, 0).await.unwrap();
        assert_eq!(event(&db, "p1", "a").await.unwrap(), Some(e.clone()));
        assert_eq!(snapshot(&db, "p1").await.unwrap().values["x"].rooms, valid);
        assert!(snapshot(&db, "p2").await.unwrap().values.is_empty());
        e.batch = "b".into();
        assert!(commit(&db, "p1", start, &e, 0).await.is_err());
        assert!(event(&db, "p1", "b").await.unwrap().is_none());
        assert_eq!(history(&db, "p1", 0, 10).await.unwrap().len(), 1);
    }
}
