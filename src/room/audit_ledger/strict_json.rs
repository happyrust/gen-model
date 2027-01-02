//! 逐层校验对象字段。先解析为普通 Value 会丢掉前一个同名字段。
use serde::de::{Deserialize, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;

pub(super) fn parse(bytes: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<Unique>(bytes).map(|row| row.0)
}

struct Unique(Value);

impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(UniqueVisitor)
    }
}

struct UniqueVisitor;
impl<'de> Visitor<'de> for UniqueVisitor {
    type Value = Unique;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("复核报告的 JSON 字段必须唯一")
    }
    fn visit_bool<E>(self, v: bool) -> Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_unit<E>(self) -> Result<Unique, E> {
        Ok(Unique(Value::Null))
    }
    fn visit_i64<E>(self, v: i64) -> Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_u64<E>(self, v: u64) -> Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_f64<E: Error>(self, v: f64) -> Result<Unique, E> {
        serde_json::Number::from_f64(v)
            .map(|n| Unique(Value::Number(n)))
            .ok_or_else(|| E::custom("无效数值"))
    }
    fn visit_str<E>(self, v: &str) -> Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_string<E>(self, v: String) -> Result<Unique, E> {
        Ok(Unique(v.into()))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Unique, A::Error> {
        let mut values = Vec::new();
        while let Some(Unique(v)) = seq.next_element()? {
            values.push(v)
        }
        Ok(Unique(Value::Array(values)))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Unique, A::Error> {
        let mut values = serde_json::Map::new();
        while let Some(k) = map.next_key::<String>()? {
            if values.contains_key(&k) {
                return Err(A::Error::custom(format!("重复的 JSON 字段 {k}")));
            }
            let Unique(value) = map.next_value()?;
            values.insert(k, value);
        }
        Ok(Unique(Value::Object(values)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_keys_must_be_unique_even_when_escaped() {
        assert!(parse(br#"{"items":[{"a":0,"\u0061":1}]}"#).is_err());
        let valid = br#"{"items":[{"a":-1},{"a":1.25},true,null,18446744073709551615,"x"]}"#;
        assert_eq!(
            parse(valid).unwrap(),
            serde_json::from_slice::<Value>(valid).unwrap()
        );
        assert!(parse(br#"{} {}"#).is_err());
    }
}
