//! 只展示枚举化事件和非敏感索引，不把原始下载地址、错误或清单写入事件。
use crate::{Relay, RelayError};
use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventQuery {
    pub limit: Option<u32>,
    pub kind: Option<String>,
    pub dbnum: Option<u32>,
    pub peer: Option<String>,
    pub before: Option<i64>,
    pub after: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct Event {
    pub id: i64,
    pub ts: String,
    pub kind: String,
    pub peer: String,
    pub dbnum: Option<u32>,
    pub sesno: Option<u32>,
    pub attempt: Option<u32>,
}

#[derive(Debug, Serialize)]
pub struct EventPage {
    pub events: Vec<Event>,
    pub oldest_id: Option<i64>,
    pub limit: u32,
}

impl Relay {
    pub async fn events(&self, query: EventQuery) -> Result<EventPage, RelayError> {
        let limit = query.limit.unwrap_or(100);
        if !(1..=500).contains(&limit)
            || (query.before.is_some() && query.after.is_some())
            || query.before.is_some_and(|n| n < 1)
            || query.after.is_some_and(|n| n < 0)
            || query.peer.as_ref().is_some_and(|s| !crate::config::is_ident(s))
            || query.kind.as_ref().is_some_and(|s| s.len() > 256 || s.split(',').any(|k| !crate::config::is_ident(k)))
        {
            return Err(RelayError::InvalidParam { param: "events", message: "请核对事件筛选条件和翻页游标".into() });
        }
        let store = self.core.store.clone();
        tokio::task::spawn_blocking(move || store.events_ro(query, limit))
            .await
            .map_err(|_| RelayError::Internal("读取协同事件的任务失败".into()))?
            .map_err(|_| RelayError::Internal("无法读取协同事件".into()))
    }
}
