//! SurrealDB 4 的查询适配。行使用 serde，语句和字段选择由 SDK 处理。
//! 保留原生记录键、事务错误和多语句下标，避免通过字符串往返转换。
use serde::{Serialize, de::DeserializeOwned};
use surrealdb::types::{RecordIdKey, SurrealValue, ToSql, Value};
use surrealdb::{IndexedResults, Result};

pub use surrealdb::types::{RecordId as Thing, SerdeWrapper};

pub fn record_id_to_sql(id: &Thing) -> String {
    id.to_sql()
}

/// 供外部日志、账本与历史业务键使用。这个文本不可直接拼接 SQL。
pub fn record_id_raw(id: &Thing) -> String {
    format!("{}:{}", id.table.as_str(), record_key_raw(&id.key))
}

/// 用于已有的业务键比较。拼接查询须使用绑定参数或者 record_id_to_sql。
pub fn record_key_raw(key: &RecordIdKey) -> String {
    match key {
        RecordIdKey::String(value) => value.clone(),
        RecordIdKey::Number(value) => value.to_string(),
        other => other.to_sql(),
    }
}

pub fn is_missing_table_error(error: &surrealdb::Error) -> bool {
    matches!(
        error.not_found_details(),
        Some(surrealdb::types::NotFoundError::Table { .. })
    ) || (error.is_internal()
        && error.message().starts_with("The table '")
        && error.message().ends_with("' does not exist"))
}

// chrono 通过 deserialize_str 读取日期，而 4.x 只在 deserialize_any 中转换 Datetime。
// 在 serde 行边界统一这两条路径，保留 RecordId、数字和 NONE 的原生表示。
fn deserialize_row<T: DeserializeOwned>(mut row: Value) -> Result<T> {
    fn normalize(value: &mut Value) {
        match value {
            Value::Datetime(dt) => *value = Value::String(dt.to_rfc3339()),
            Value::Array(array) => array.iter_mut().for_each(normalize),
            Value::Object(object) => object.values_mut().for_each(normalize),
            _ => {}
        }
    }
    normalize(&mut row);
    T::deserialize(row)
}

/// 将普通 serde 数据转为可绑定的参数，返回序列化错误。
/// 已有的原生 Value 和 RecordId 应直接传给 bind。
pub fn to_value<T: Serialize + ?Sized>(data: &T) -> Result<Value> {
    serde_json::to_value(data)
        .map(SurrealValue::into_value)
        .map_err(|e| surrealdb::Error::serialization(e.to_string(), None))
}

/// SDK 对整条语句及指定列分别支持零或一行、多行和原生值三种读取方式。
pub trait SerdeIndex:
    surrealdb::opt::QueryResult<Value>
    + surrealdb::opt::QueryResult<Option<Value>>
    + surrealdb::opt::QueryResult<Vec<Value>>
{
}

impl SerdeIndex for usize {}
impl SerdeIndex for (usize, &str) {}
impl SerdeIndex for &str {}

pub trait Rows: Sized {
    fn read(results: &mut IndexedResults, index: impl SerdeIndex) -> Result<Self>;
}

impl<T: DeserializeOwned> Rows for Vec<T> {
    fn read(results: &mut IndexedResults, index: impl SerdeIndex) -> Result<Self> {
        results
            .take::<Vec<Value>>(index)?
            .into_iter()
            .map(deserialize_row)
            .collect()
    }
}

impl<T: DeserializeOwned> Rows for Option<T> {
    fn read(results: &mut IndexedResults, index: impl SerdeIndex) -> Result<Self> {
        match results.take::<Option<Value>>(index)? {
            None | Some(Value::None) => Ok(None),
            // NULL 可直接表示为 JSON null。对不接受 null 的可选业务字段则表示未设置。
            Some(Value::Null) => Ok(T::deserialize(Value::Null).ok()),
            Some(row) => deserialize_row(row).map(Some),
        }
    }
}

impl Rows for Value {
    fn read(results: &mut IndexedResults, index: impl SerdeIndex) -> Result<Self> {
        results.take(index)
    }
}

pub trait TakeSerde {
    fn take_serde<T: Rows>(&mut self, index: impl SerdeIndex) -> Result<T>;
}

impl TakeSerde for IndexedResults {
    fn take_serde<T: Rows>(&mut self, index: impl SerdeIndex) -> Result<T> {
        T::read(self, index)
    }
}

#[cfg(test)]
mod tests;
