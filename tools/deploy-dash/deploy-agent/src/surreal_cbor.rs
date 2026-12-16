//! SurrealDB `POST /rpc` 用的 CBOR（ADR-109）：编请求、解答复，把答复里的值换成给网页的「带类型标记的 JSON」，
//! 以及能原样读回库里的 SurrealQL 写法。
//!
//! 为什么走 `/rpc`：2.1.4 的 `/sql` 不管回 JSON 还是 CBOR，记录 ID、时间、小数、时长、UUID 都成了字符串，
//! 值为 NONE 的字段直接不见（实测），拿它们回填会把记录链接写成字符串。`/rpc` 的 CBOR 带 SurrealDB 的标签：
//! 6 NONE、7 表名、8 记录 ID（`[表, 键]`）、9 / 37 UUID、10 小数、0 / 12 时间（12 是 `[秒, 纳秒]`）、
//! 13 / 14 时长（14 是 `[秒, 纳秒]`，是零的省掉）、88–94 几何。
//!
//! 写法的规矩照 SurrealDB 自己的显示，实测过能读回：表名和记录键不是简单标识符就用 `⟨…⟩` 括起来（里面的
//! `⟩`、`\` 前加 `\`）；字符串用双引号、JSON 那一套转义；值是整数的浮点写 `1f`。NaN、无穷大、区间
//! 写不回去（2.1.4 没有 `math::inf` 这类常量），标成 `unknown`，含它们的记录不许编辑。

use std::fmt::Write as _;

use serde_json::{Map, Number, Value};

use crate::proto::{DB_TYPED_MARK, db_value_kind as kind};
use crate::timefmt;

/// 解出来的一个 CBOR 值。
#[derive(Clone, Debug, PartialEq)]
pub enum Cbor {
    /// 主类型 0 / 1：-2^64 .. 2^64-1，i128 装得下。
    Int(i128),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Tag(u64, Box<Cbor>),
    Bool(bool),
    Null,
    Undefined,
    Float(f64),
}

const TAG_DATETIME_TEXT: u64 = 0;
const TAG_NONE: u64 = 6;
const TAG_TABLE: u64 = 7;
const TAG_RECORD: u64 = 8;
const TAG_UUID_TEXT: u64 = 9;
const TAG_DECIMAL: u64 = 10;
const TAG_DATETIME: u64 = 12;
const TAG_DURATION_TEXT: u64 = 13;
const TAG_DURATION: u64 = 14;
const TAG_UUID: u64 = 37;
const TAG_POINT: u64 = 88;
const TAG_LINE: u64 = 89;
const TAG_POLYGON: u64 = 90;
const TAG_MULTI_POINT: u64 = 91;
const TAG_MULTI_LINE: u64 = 92;
const TAG_MULTI_POLYGON: u64 = 93;
const TAG_COLLECTION: u64 = 94;

/// 嵌套最多这么深：库里的值不会这么深，防坏数据把栈撑爆。
const MAX_DEPTH: usize = 256;
/// 按声明的长度预先分配最多这么多项，再多边读边长：声明的长度可以是坏的。
const PREALLOC_MAX: usize = 1024;
/// JavaScript 的数字能精确表示的整数范围。
const MAX_SAFE_INT: i128 = 9_007_199_254_740_992;

// ───────────────────────── 解码 ─────────────────────────

/// 解一整段 CBOR：只认定长的项（SurrealDB 的答复都是定长的），后面不许多出字节。
pub fn decode(bytes: &[u8]) -> Result<Cbor, String> {
    let mut r = Reader { buf: bytes, pos: 0 };
    let v = r.item(0)?;
    if r.pos != bytes.len() {
        return Err(format!("CBOR 后面多出 {} 字节", bytes.len() - r.pos));
    }
    Ok(v)
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8, String> {
        let b = *self.buf.get(self.pos).ok_or("CBOR 没完就断了")?;
        self.pos += 1;
        Ok(b)
    }

    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len()).ok_or("CBOR 没完就断了")?;
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let mut a = [0u8; N];
        a.copy_from_slice(self.take(N)?);
        Ok(a)
    }

    fn arg(&mut self, info: u8) -> Result<u64, String> {
        Ok(match info {
            0..=23 => u64::from(info),
            24 => u64::from(self.byte()?),
            25 => u64::from(u16::from_be_bytes(self.fixed()?)),
            26 => u64::from(u32::from_be_bytes(self.fixed()?)),
            27 => u64::from_be_bytes(self.fixed()?),
            31 => return Err("不支持不定长的 CBOR".into()),
            _ => return Err(format!("CBOR 附加信息 {info} 不合法")),
        })
    }

    /// 声明的长度不能超过剩下的字节数（每一项至少一个字节）。
    fn len(&mut self, info: u8) -> Result<usize, String> {
        let n = self.arg(info)?;
        let left = (self.buf.len() - self.pos) as u64;
        if n > left {
            return Err("CBOR 声明的长度比剩下的数据还长".into());
        }
        Ok(n as usize)
    }

    fn item(&mut self, depth: usize) -> Result<Cbor, String> {
        if depth > MAX_DEPTH {
            return Err("CBOR 嵌套太深".into());
        }
        let first = self.byte()?;
        let (major, info) = (first >> 5, first & 0x1f);
        Ok(match major {
            0 => Cbor::Int(i128::from(self.arg(info)?)),
            1 => Cbor::Int(-1 - i128::from(self.arg(info)?)),
            2 => {
                let n = self.len(info)?;
                Cbor::Bytes(self.take(n)?.to_vec())
            }
            3 => {
                let n = self.len(info)?;
                let s = std::str::from_utf8(self.take(n)?).map_err(|_| "CBOR 文字不是 UTF-8".to_string())?;
                Cbor::Text(s.to_string())
            }
            4 => {
                let n = self.len(info)?;
                let mut v = Vec::with_capacity(n.min(PREALLOC_MAX));
                for _ in 0..n {
                    v.push(self.item(depth + 1)?);
                }
                Cbor::Array(v)
            }
            5 => {
                let n = self.len(info)?;
                let mut v = Vec::with_capacity(n.min(PREALLOC_MAX));
                for _ in 0..n {
                    let k = self.item(depth + 1)?;
                    let x = self.item(depth + 1)?;
                    v.push((k, x));
                }
                Cbor::Map(v)
            }
            6 => {
                let tag = self.arg(info)?;
                Cbor::Tag(tag, Box::new(self.item(depth + 1)?))
            }
            _ => match info {
                20 => Cbor::Bool(false),
                21 => Cbor::Bool(true),
                22 => Cbor::Null,
                23 => Cbor::Undefined,
                25 => Cbor::Float(f16_to_f64(u16::from_be_bytes(self.fixed()?))),
                26 => Cbor::Float(f64::from(f32::from_be_bytes(self.fixed()?))),
                27 => Cbor::Float(f64::from_be_bytes(self.fixed()?)),
                _ => return Err(format!("不认识的 CBOR 简单值 {info}")),
            },
        })
    }
}

/// 半精度浮点：SurrealDB 把能精确表示的小数字（1.0、1.5、-0.0）编成它。
fn f16_to_f64(h: u16) -> f64 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((h >> 10) & 0x1f);
    let frac = f64::from(h & 0x3ff);
    let magnitude = match exp {
        0 => frac * 2f64.powi(-24),
        31 if frac == 0.0 => f64::INFINITY,
        31 => f64::NAN,
        _ => (1.0 + frac / 1024.0) * 2f64.powi(exp - 15),
    };
    sign * magnitude
}

// ───────────────────────── 编码 ─────────────────────────

pub fn encode(v: &Cbor) -> Vec<u8> {
    let mut out = Vec::new();
    write_item(&mut out, v);
    out
}

fn head(out: &mut Vec<u8>, major: u8, n: u64) {
    let m = major << 5;
    if n < 24 {
        out.push(m | n as u8);
    } else if n <= 0xff {
        out.extend_from_slice(&[m | 24, n as u8]);
    } else if n <= 0xffff {
        out.push(m | 25);
        out.extend_from_slice(&(n as u16).to_be_bytes());
    } else if n <= 0xffff_ffff {
        out.push(m | 26);
        out.extend_from_slice(&(n as u32).to_be_bytes());
    } else {
        out.push(m | 27);
        out.extend_from_slice(&n.to_be_bytes());
    }
}

fn write_item(out: &mut Vec<u8>, v: &Cbor) {
    match v {
        Cbor::Int(i) if *i >= 0 => head(out, 0, u64::try_from(*i).unwrap_or(u64::MAX)),
        Cbor::Int(i) => head(out, 1, u64::try_from(-1 - *i).unwrap_or(u64::MAX)),
        Cbor::Bytes(b) => {
            head(out, 2, b.len() as u64);
            out.extend_from_slice(b);
        }
        Cbor::Text(s) => {
            head(out, 3, s.len() as u64);
            out.extend_from_slice(s.as_bytes());
        }
        Cbor::Array(a) => {
            head(out, 4, a.len() as u64);
            for x in a {
                write_item(out, x);
            }
        }
        Cbor::Map(m) => {
            head(out, 5, m.len() as u64);
            for (k, x) in m {
                write_item(out, k);
                write_item(out, x);
            }
        }
        Cbor::Tag(t, x) => {
            head(out, 6, *t);
            write_item(out, x);
        }
        Cbor::Bool(false) => out.push(0xf4),
        Cbor::Bool(true) => out.push(0xf5),
        Cbor::Null => out.push(0xf6),
        Cbor::Undefined => out.push(0xf7),
        Cbor::Float(f) => {
            out.push(0xfb);
            out.extend_from_slice(&f.to_be_bytes());
        }
    }
}

/// `query` 方法的请求体：`{ id, method: "query", params: [语句, { 变量 }] }`。
pub fn query_request(id: u64, sql: &str, vars: Vec<(String, Cbor)>) -> Vec<u8> {
    let vars = Cbor::Map(vars.into_iter().map(|(k, v)| (Cbor::Text(k), v)).collect());
    encode(&Cbor::Map(vec![
        (Cbor::Text("id".into()), Cbor::Int(i128::from(id))),
        (Cbor::Text("method".into()), Cbor::Text("query".into())),
        (Cbor::Text("params".into()), Cbor::Array(vec![Cbor::Text(sql.into()), vars])),
    ]))
}

// ───────────────────────── 答复 ─────────────────────────

/// 一条语句的结果。
#[derive(Clone, Debug, PartialEq)]
pub struct Statement {
    pub ok: bool,
    pub time: String,
    /// `ok` 时是结果，否则多半是一段错误文字。
    pub result: Cbor,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RpcReply {
    /// 每条语句一项。
    Statements(Vec<Statement>),
    /// 整次请求没执行（多半是语法错误，错误码 -32000）。
    Error { code: i64, message: String },
}

pub fn parse_reply(bytes: &[u8]) -> Result<RpcReply, String> {
    let Cbor::Map(entries) = decode(bytes)? else {
        return Err("库的答复不是映射".into());
    };
    let (mut result, mut error) = (None, None);
    for (k, v) in entries {
        match k {
            Cbor::Text(t) if t == "result" => result = Some(v),
            Cbor::Text(t) if t == "error" => error = Some(v),
            _ => {}
        }
    }
    if let Some(e) = error {
        let Cbor::Map(e) = e else {
            return Err("库的错误答复认不出来".into());
        };
        let (mut code, mut message) = (0, String::new());
        for (k, v) in e {
            match (k, v) {
                (Cbor::Text(k), Cbor::Int(i)) if k == "code" => code = i64::try_from(i).unwrap_or(0),
                (Cbor::Text(k), Cbor::Text(m)) if k == "message" => message = m,
                _ => {}
            }
        }
        return Ok(RpcReply::Error { code, message });
    }
    match result {
        Some(Cbor::Array(items)) => items.into_iter().map(statement).collect::<Result<Vec<_>, _>>().map(RpcReply::Statements),
        _ => Err("库的答复里没有 result".into()),
    }
}

fn statement(v: Cbor) -> Result<Statement, String> {
    let Cbor::Map(m) = v else {
        return Err("库的答复里有一条语句的结果认不出来".into());
    };
    let mut s = Statement { ok: false, time: String::new(), result: Cbor::Null };
    for (k, v) in m {
        let Cbor::Text(k) = k else { continue };
        match (k.as_str(), v) {
            ("status", Cbor::Text(t)) => s.ok = t == "OK",
            ("time", Cbor::Text(t)) => s.time = t,
            ("result", v) => s.result = v,
            _ => {}
        }
    }
    Ok(s)
}

/// 库的语法错误文字里 ` --> [行:列]` 那一段。
pub fn error_position(message: &str) -> Option<(u32, u32)> {
    let at = message.find("--> [")? + 5;
    let rest = &message[at..];
    let (line, col) = rest[..rest.find(']')?].split_once(':')?;
    Some((line.trim().parse().ok()?, col.trim().parse().ok()?))
}

// ───────────────────────── 给网页的 JSON ─────────────────────────

/// 带类型标记的 JSON（协议 6.15）。
pub fn to_json(v: &Cbor) -> Value {
    match v {
        Cbor::Int(i) if i.abs() <= MAX_SAFE_INT => Value::from(*i as i64),
        Cbor::Int(i) => typed(kind::INT, Some(i.to_string()), Value::String(i.to_string())),
        Cbor::Float(f) => float_json(*f),
        Cbor::Text(s) => Value::String(s.clone()),
        Cbor::Bool(b) => Value::Bool(*b),
        Cbor::Null => Value::Null,
        Cbor::Undefined => typed(kind::NONE, Some("NONE".into()), Value::Null),
        Cbor::Bytes(b) => typed(kind::BYTES, Some(bytes_surql(b)), bytes_plain(b)),
        Cbor::Array(a) => Value::Array(a.iter().map(to_json).collect()),
        Cbor::Map(m) => object_json(m),
        Cbor::Tag(t, inner) => {
            let (k, q, plain) = describe_tag(*t, inner);
            typed(k, q, plain)
        }
    }
}

fn typed(k: &str, q: Option<String>, v: Value) -> Value {
    let mut o = Map::new();
    o.insert(DB_TYPED_MARK.into(), k.into());
    if let Some(q) = q {
        o.insert("q".into(), q.into());
    }
    o.insert("v".into(), v);
    Value::Object(o)
}

fn float_json(f: f64) -> Value {
    match float_surql(f) {
        None => typed(kind::UNKNOWN, None, Value::String(float_words(f).into())),
        Some(q) if f.fract() == 0.0 => typed(kind::FLOAT, Some(q), number(f)),
        Some(_) => number(f),
    }
}

fn float_words(f: f64) -> &'static str {
    if f.is_nan() {
        "NaN"
    } else if f > 0.0 {
        "Infinity"
    } else {
        "-Infinity"
    }
}

fn number(f: f64) -> Value {
    Number::from_f64(f).map_or(Value::Null, Value::Number)
}

fn object_json(m: &[(Cbor, Cbor)]) -> Value {
    let mut o = Map::new();
    for (k, v) in m {
        o.insert(key_text(k), to_json(v));
    }
    if o.contains_key(DB_TYPED_MARK) {
        let mut wrapped = Map::new();
        wrapped.insert(DB_TYPED_MARK.into(), kind::OBJECT.into());
        wrapped.insert("o".into(), Value::Object(o));
        return Value::Object(wrapped);
    }
    Value::Object(o)
}

fn key_text(k: &Cbor) -> String {
    match k {
        Cbor::Text(s) => s.clone(),
        other => surql(other).unwrap_or_else(|| format!("{other:?}")),
    }
}

/// 一个带标签的值：种类、SurrealQL 写法（写不回去是 `None`）、SurrealDB 的 JSON 写法。
fn describe_tag(t: u64, inner: &Cbor) -> (&'static str, Option<String>, Value) {
    let described = match (t, inner) {
        (TAG_NONE, _) => Some((kind::NONE, "NONE".to_string(), Value::Null)),
        (TAG_TABLE, Cbor::Text(name)) => Some((kind::TABLE, format!("type::table({})", string_literal(name)), Value::String(name.clone()))),
        (TAG_RECORD, _) => record_text(inner).map(|q| (kind::RECORD, q.clone(), Value::String(q))),
        (TAG_UUID_TEXT, Cbor::Text(u)) if parse_uuid(u).is_some() => Some((kind::UUID, format!("u\"{u}\""), Value::String(u.clone()))),
        (TAG_UUID, Cbor::Bytes(b)) if b.len() == 16 => {
            let u = uuid_text(b);
            Some((kind::UUID, format!("u\"{u}\""), Value::String(u)))
        }
        (TAG_DECIMAL, Cbor::Text(d)) if is_decimal_text(d) => Some((kind::DECIMAL, format!("{d}dec"), Value::String(d.clone()))),
        (TAG_DATETIME_TEXT, Cbor::Text(d)) if parse_datetime(d).is_some() => Some((kind::DATETIME, format!("d{}", string_literal(d)), Value::String(d.clone()))),
        (TAG_DATETIME, _) => datetime_parts(inner).and_then(|(s, n)| datetime_text(s, n)).map(|d| (kind::DATETIME, format!("d\"{d}\""), Value::String(d))),
        (TAG_DURATION_TEXT, Cbor::Text(d)) => parse_duration(&d.replace('µ', "u")).map(|(s, n)| (kind::DURATION, duration_text(s, n, "us"), Value::String(duration_text(s, n, "µs")))),
        (TAG_DURATION, _) => duration_parts(inner).map(|(s, n)| (kind::DURATION, duration_text(s, n, "us"), Value::String(duration_text(s, n, "µs")))),
        (TAG_POINT..=TAG_COLLECTION, _) => geometry_plain(t, inner).map(|g| (kind::GEOMETRY, geometry_surql(t, inner, &g), g)),
        _ => None,
    };
    match described {
        Some((k, q, plain)) => (k, Some(q), plain),
        None => (kind::UNKNOWN, None, Value::String(format!("标签 {t} 的值"))),
    }
}

// ───────────────────────── SurrealQL 写法 ─────────────────────────

/// 这个值的 SurrealQL 写法（一行）；里面有写不回去的东西是 `None`。
pub fn surql(v: &Cbor) -> Option<String> {
    let mut out = String::new();
    write_surql(&mut out, v)?;
    Some(out)
}

fn write_surql(out: &mut String, v: &Cbor) -> Option<()> {
    match v {
        Cbor::Int(i) => {
            let _ = write!(out, "{i}");
        }
        Cbor::Float(f) => out.push_str(&float_surql(*f)?),
        Cbor::Text(s) => out.push_str(&string_literal(s)),
        Cbor::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Cbor::Null => out.push_str("NULL"),
        Cbor::Undefined => out.push_str("NONE"),
        Cbor::Bytes(b) => out.push_str(&bytes_surql(b)),
        Cbor::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_surql(out, x)?;
            }
            out.push(']');
        }
        Cbor::Map(m) if m.is_empty() => out.push_str("{}"),
        Cbor::Map(m) => {
            out.push_str("{ ");
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let Cbor::Text(k) = k else { return None };
                out.push_str(&key_literal(k));
                out.push_str(": ");
                write_surql(out, x)?;
            }
            out.push_str(" }");
        }
        Cbor::Tag(t, inner) => out.push_str(&describe_tag(*t, inner).1?),
    }
    Some(())
}

/// 浮点的写法：值是整数的带 `f`（不然读回来是整数），很大的用指数写法；NaN、无穷大写不回去。
fn float_surql(f: f64) -> Option<String> {
    if !f.is_finite() {
        return None;
    }
    Some(if f.fract() == 0.0 && f.abs() < 1e16 { format!("{f:.0}f") } else { format!("{f:?}") })
}

/// 字符串的写法：双引号，JSON 那一套转义（库认 `\" \\ \/ \b \f \n \r \t \uXXXX`）。
pub fn string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 对象键的写法：简单标识符不加引号，别的用字符串。
fn key_literal(k: &str) -> String {
    if is_ident(k) { k.to_string() } else { string_literal(k) }
}

/// `[A-Za-z_][A-Za-z0-9_]*`，且不是会被读成值的那几个词。
fn is_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else { return false };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !["true", "false", "null", "none"].iter().any(|w| s.eq_ignore_ascii_case(w))
}

/// 记录键能不加 `⟨⟩` 的：简单标识符，或者「数字 + 下划线 + 字母数字下划线」（`13292_0` 这种参考号，实测读回是字符串）。
/// 纯数字、`1e3` 这种像数字的都括起来。
fn is_plain_key(s: &str) -> bool {
    if is_ident(s) {
        return true;
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && s.as_bytes().get(digits) == Some(&b'_') && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub(crate) fn angle(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 6);
    out.push('⟨');
    for c in s.chars() {
        match c {
            '⟩' => out.push_str("\\⟩"),
            '\\' => out.push_str("\\\\"),
            c => out.push(c),
        }
    }
    out.push('⟩');
    out
}

/// 表名的写法。
pub fn table_ident(name: &str) -> String {
    if is_ident(name) { name.to_string() } else { angle(name) }
}

fn record_text(inner: &Cbor) -> Option<String> {
    match inner {
        Cbor::Array(parts) if parts.len() == 2 => {
            let Cbor::Text(tb) = &parts[0] else { return None };
            Some(format!("{}:{}", table_ident(tb), record_key(&parts[1])?))
        }
        // SurrealDB 也可以把整个 ID 写成一段文字
        Cbor::Text(s) if !s.is_empty() => Some(s.clone()),
        _ => None,
    }
}

fn record_key(k: &Cbor) -> Option<String> {
    match k {
        Cbor::Int(i) => Some(i.to_string()),
        Cbor::Text(s) if is_plain_key(s) => Some(s.clone()),
        Cbor::Text(s) => Some(angle(s)),
        Cbor::Array(_) | Cbor::Map(_) => surql(k),
        Cbor::Tag(TAG_UUID | TAG_UUID_TEXT, _) => surql(k),
        _ => None,
    }
}

fn is_decimal_text(d: &str) -> bool {
    let body = d.strip_prefix('-').unwrap_or(d);
    body.starts_with(|c: char| c.is_ascii_digit()) && body.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'))
}

fn bytes_surql(b: &[u8]) -> String {
    format!("encoding::base64::decode(\"{}\")", base64(b))
}

fn bytes_plain(b: &[u8]) -> Value {
    Value::Array(b.iter().map(|x| Value::from(*x)).collect())
}

pub(crate) fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(b.len().div_ceil(3) * 4);
    for chunk in b.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let body = s.trim_end_matches('=');
    let mut out = Vec::with_capacity(body.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in body.bytes() {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

fn uuid_text(b: &[u8]) -> String {
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

fn parse_uuid(s: &str) -> Option<Vec<u8>> {
    let hex: String = s.chars().filter(|c| *c != '-').collect();
    let groups: Vec<usize> = s.split('-').map(str::len).collect();
    if groups != [8, 4, 4, 4, 12] || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..16).map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()).collect()
}

// ───────────────────────── 时间与时长 ─────────────────────────

fn small_ints(v: &Cbor) -> Option<Vec<i128>> {
    let Cbor::Array(a) = v else { return None };
    if a.len() > 2 {
        return None;
    }
    a.iter().map(|x| if let Cbor::Int(i) = x { Some(*i) } else { None }).collect()
}

/// 标签 12 的 `[秒, 纳秒]`：秒可以是负的（1970 年以前），纳秒在 0 .. 1e9。
fn datetime_parts(v: &Cbor) -> Option<(i64, u32)> {
    let p = small_ints(v)?;
    let secs = i64::try_from(*p.first().unwrap_or(&0)).ok()?;
    let nanos = u32::try_from(*p.get(1).unwrap_or(&0)).ok().filter(|n| *n < 1_000_000_000)?;
    Some((secs, nanos))
}

/// RFC 3339，小数部分照 SurrealDB：没有就不写，否则取 3 / 6 / 9 位里够用的最短那种。年份出了 0..=9999 写不了。
fn datetime_text(secs: i64, nanos: u32) -> Option<String> {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = timefmt::civil_from_days(days);
    if !(0..=9999).contains(&y) {
        return None;
    }
    let frac = if nanos == 0 {
        String::new()
    } else if nanos % 1_000_000 == 0 {
        format!(".{:03}", nanos / 1_000_000)
    } else if nanos % 1000 == 0 {
        format!(".{:06}", nanos / 1000)
    } else {
        format!(".{nanos:09}")
    };
    Some(format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}{frac}Z", rem / 3600, rem % 3600 / 60, rem % 60))
}

/// `YYYY-MM-DDTHH:MM:SS[.小数](Z|±HH:MM)` → `[秒, 纳秒]`。
fn parse_datetime(s: &str) -> Option<(i64, u32)> {
    let b = s.as_bytes();
    let num = |from: usize, len: usize| -> Option<i64> { std::str::from_utf8(b.get(from..from + len)?).ok()?.parse().ok() };
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let (y, mo, d, h, mi, se) = (num(0, 4)?, num(5, 2)?, num(8, 2)?, num(11, 2)?, num(14, 2)?, num(17, 2)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut i = 19;
    let mut nanos = 0u32;
    if b.get(i) == Some(&b'.') {
        i += 1;
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        let digits = &s[start..i];
        if digits.is_empty() || digits.len() > 9 {
            return None;
        }
        nanos = format!("{digits:0<9}").parse().ok()?;
    }
    let offset = match b.get(i) {
        Some(b'Z' | b'z') if i + 1 == b.len() => 0,
        Some(sign @ (b'+' | b'-')) if b.len() == i + 6 && b[i + 3] == b':' => {
            let o = num(i + 1, 2)? * 3600 + num(i + 4, 2)? * 60;
            if *sign == b'+' { o } else { -o }
        }
        _ => return None,
    };
    let days = timefmt::days_from_civil(y, mo as u32, d as u32);
    Some((days * 86_400 + h * 3600 + mi * 60 + se - offset, nanos))
}

/// 标签 14 的 `[秒, 纳秒]`（是零的省掉）。
fn duration_parts(v: &Cbor) -> Option<(u64, u32)> {
    let p = small_ints(v)?;
    let secs = u64::try_from(*p.first().unwrap_or(&0)).ok()?;
    let nanos = u32::try_from(*p.get(1).unwrap_or(&0)).ok().filter(|n| *n < 1_000_000_000)?;
    Some((secs, nanos))
}

const DURATION_UNITS: [(&str, u64); 6] = [("y", 31_536_000), ("w", 604_800), ("d", 86_400), ("h", 3600), ("m", 60), ("s", 1)];

/// 照 SurrealDB 的写法拆成 年 周 天 时 分 秒 毫秒 微秒 纳秒（一年按 365 天）。`micro` 是微秒的单位写法。
fn duration_text(secs: u64, nanos: u32, micro: &str) -> String {
    if secs == 0 && nanos == 0 {
        return "0ns".into();
    }
    let mut out = String::new();
    let mut rest = secs;
    for (unit, size) in DURATION_UNITS {
        let n = rest / size;
        rest %= size;
        if n > 0 {
            let _ = write!(out, "{n}{unit}");
        }
    }
    for (n, unit) in [(nanos / 1_000_000, "ms"), (nanos / 1000 % 1000, micro), (nanos % 1000, "ns")] {
        if n > 0 {
            let _ = write!(out, "{n}{unit}");
        }
    }
    out
}

/// `1h30m`、`1y2w3d4h5m6s7ms8us9ns` → `(秒, 纳秒)`。
fn parse_duration(s: &str) -> Option<(u64, u32)> {
    let (mut secs, mut nanos, mut i) = (0u64, 0u64, 0usize);
    let b = s.as_bytes();
    if b.is_empty() {
        return None;
    }
    while i < b.len() {
        let start = i;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        let n: u64 = s.get(start..i)?.parse().ok()?;
        let rest = &s[i..];
        let (unit, len) = ["ms", "us", "ns", "y", "w", "d", "h", "m", "s"].iter().find(|u| rest.starts_with(**u)).map(|u| (*u, u.len()))?;
        i += len;
        match unit {
            "ms" => nanos += n * 1_000_000,
            "us" => nanos += n * 1000,
            "ns" => nanos += n,
            _ => secs += n * DURATION_UNITS.iter().find(|(u, _)| *u == unit)?.1,
        }
    }
    secs += nanos / 1_000_000_000;
    Some((secs, (nanos % 1_000_000_000) as u32))
}

fn duration_cbor(secs: u64, nanos: u32) -> Cbor {
    let mut parts = Vec::new();
    if secs > 0 || nanos > 0 {
        parts.push(Cbor::Int(i128::from(secs)));
    }
    if nanos > 0 {
        parts.push(Cbor::Int(i128::from(nanos)));
    }
    Cbor::Tag(TAG_DURATION, Box::new(Cbor::Array(parts)))
}

// ───────────────────────── 几何 ─────────────────────────

fn coord(v: &Cbor) -> Option<f64> {
    match v {
        Cbor::Int(i) => Some(*i as f64),
        Cbor::Float(f) if f.is_finite() => Some(*f),
        _ => None,
    }
}

fn untag(v: &Cbor, tag: u64) -> &Cbor {
    match v {
        Cbor::Tag(t, inner) if *t == tag => inner,
        other => other,
    }
}

fn point_plain(v: &Cbor) -> Option<Value> {
    let Cbor::Array(a) = untag(v, TAG_POINT) else { return None };
    if a.len() != 2 {
        return None;
    }
    Some(Value::Array(vec![number(coord(&a[0])?), number(coord(&a[1])?)]))
}

fn list_plain(v: &Cbor, tag: u64, each: fn(&Cbor) -> Option<Value>) -> Option<Value> {
    let Cbor::Array(a) = untag(v, tag) else { return None };
    a.iter().map(each).collect::<Option<Vec<_>>>().map(Value::Array)
}

fn line_plain(v: &Cbor) -> Option<Value> {
    list_plain(v, TAG_LINE, point_plain)
}

fn polygon_plain(v: &Cbor) -> Option<Value> {
    list_plain(v, TAG_POLYGON, line_plain)
}

fn geojson(kind_name: &str, field: &str, value: Value) -> Value {
    let mut o = Map::new();
    o.insert("type".into(), kind_name.into());
    o.insert(field.into(), value);
    Value::Object(o)
}

/// 几何的 GeoJSON（SurrealDB 的 JSON 写法就是它）。
fn geometry_plain(t: u64, inner: &Cbor) -> Option<Value> {
    let tagged = Cbor::Tag(t, Box::new(inner.clone()));
    Some(match t {
        TAG_POINT => geojson("Point", "coordinates", point_plain(inner)?),
        TAG_LINE => geojson("LineString", "coordinates", line_plain(&tagged)?),
        TAG_POLYGON => geojson("Polygon", "coordinates", polygon_plain(&tagged)?),
        TAG_MULTI_POINT => geojson("MultiPoint", "coordinates", list_plain(inner, TAG_MULTI_POINT, point_plain)?),
        TAG_MULTI_LINE => geojson("MultiLineString", "coordinates", list_plain(inner, TAG_MULTI_LINE, line_plain)?),
        TAG_MULTI_POLYGON => geojson("MultiPolygon", "coordinates", list_plain(inner, TAG_MULTI_POLYGON, polygon_plain)?),
        TAG_COLLECTION => {
            let Cbor::Array(items) = inner else { return None };
            let geometries = items
                .iter()
                .map(|g| match g {
                    Cbor::Tag(gt @ TAG_POINT..=TAG_MULTI_POLYGON, gi) => geometry_plain(*gt, gi),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            geojson("GeometryCollection", "geometries", Value::Array(geometries))
        }
        _ => return None,
    })
}

/// 点写 `(x, y)`，其它几何写成 GeoJSON 对象（实测库会把这样的对象认成几何）。
fn geometry_surql(t: u64, inner: &Cbor, plain: &Value) -> String {
    if t == TAG_POINT
        && let Cbor::Array(a) = inner
        && let (Some(x), Some(y)) = (a.first().and_then(coord), a.get(1).and_then(coord))
    {
        return format!("({}, {})", geo_number(x), geo_number(y));
    }
    plain_surql(plain)
}

fn geo_number(f: f64) -> String {
    if f.fract() == 0.0 && f.abs() < 1e16 { format!("{f:.1}") } else { format!("{f:?}") }
}

/// 普通 JSON 的 SurrealQL 写法（只用在 GeoJSON 上：里面只有字符串、数字、数组、对象）。
fn plain_surql(v: &Value) -> String {
    match v {
        Value::Null => "NULL".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() => geo_number(f),
            _ => n.to_string(),
        },
        Value::String(s) => string_literal(s),
        Value::Array(a) => format!("[{}]", a.iter().map(plain_surql).collect::<Vec<_>>().join(", ")),
        Value::Object(o) if o.is_empty() => "{}".into(),
        Value::Object(o) => format!("{{ {} }}", o.iter().map(|(k, x)| format!("{}: {}", key_literal(k), plain_surql(x))).collect::<Vec<_>>().join(", ")),
    }
}

// ───────────────────────── 读回写法 ─────────────────────────

/// 把一段 SurrealQL 值的写法读成 CBOR，结果和库的 `/rpc` 答复里同一个值的样子一致。
///
/// 只认一个子集：本模块和网页写出来的那些（对象、数组、字符串、数字、`true` / `false` / `NULL` / `NONE`、
/// 记录 ID、`d"…"`、`u"…"`、小数、时长、`type::table(…)`、`encoding::base64::decode(…)`、点、GeoJSON）。
/// 模拟站点的写接口用它读 `CONTENT` 后面的内容；单测用它核对写法能读回。
pub fn parse_literal(text: &str) -> Result<Cbor, String> {
    let mut p = Parser { s: text, i: 0 };
    let v = p.value(0)?;
    p.ws();
    if p.i != text.len() {
        return Err(format!("第 {} 个字节以后多了东西", p.i));
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a str,
    i: usize,
}

impl Parser<'_> {
    fn rest(&self) -> &str {
        &self.s[self.i..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += c.len_utf8();
        Some(c)
    }

    fn ws(&mut self) {
        loop {
            let r = self.rest();
            if let Some(c) = r.chars().next().filter(|c| c.is_whitespace()) {
                self.i += c.len_utf8();
            } else if r.starts_with("--") || r.starts_with("//") {
                self.i += r.find('\n').unwrap_or(r.len());
            } else {
                return;
            }
        }
    }

    fn eat(&mut self, c: char) -> bool {
        self.ws();
        if self.peek() == Some(c) {
            self.i += c.len_utf8();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: char) -> Result<(), String> {
        if self.eat(c) { Ok(()) } else { Err(format!("第 {} 个字节该是「{c}」", self.i)) }
    }

    fn word(&mut self) -> &str {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            self.i += 1;
        }
        &self.s[start..self.i]
    }

    fn value(&mut self, depth: usize) -> Result<Cbor, String> {
        if depth > MAX_DEPTH {
            return Err("嵌套太深".into());
        }
        self.ws();
        let c = self.peek().ok_or("内容没完就结束了")?;
        match c {
            '{' => self.object(depth),
            '[' => self.array(depth),
            '"' | '\'' => self.string().map(Cbor::Text),
            '(' => self.point(),
            '⟨' => {
                let table = self.angle()?;
                self.record_after_table(table, depth)
            }
            '-' | '0'..='9' => self.number(),
            c if c.is_ascii_alphabetic() || c == '_' => self.keyword(depth),
            other => Err(format!("第 {} 个字节的「{other}」认不出来", self.i)),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Cbor, String> {
        self.expect('{')?;
        let mut entries = Vec::new();
        loop {
            if self.eat('}') {
                break;
            }
            self.ws();
            let key = match self.peek() {
                Some('"' | '\'') => self.string()?,
                _ => {
                    let w = self.word().to_string();
                    if w.is_empty() {
                        return Err(format!("第 {} 个字节该是键", self.i));
                    }
                    w
                }
            };
            self.expect(':')?;
            let v = self.value(depth + 1)?;
            entries.push((Cbor::Text(key), v));
            if !self.eat(',') {
                self.expect('}')?;
                break;
            }
        }
        entries.sort_by(|a, b| key_of(&a.0).cmp(key_of(&b.0)));
        Ok(geometry_from_object(&entries).unwrap_or(Cbor::Map(entries)))
    }

    fn array(&mut self, depth: usize) -> Result<Cbor, String> {
        self.expect('[')?;
        let mut items = Vec::new();
        loop {
            if self.eat(']') {
                break;
            }
            items.push(self.value(depth + 1)?);
            if !self.eat(',') {
                self.expect(']')?;
                break;
            }
        }
        Ok(Cbor::Array(items))
    }

    fn string(&mut self) -> Result<String, String> {
        self.ws();
        let quote = self.bump().ok_or("该是字符串")?;
        let mut out = String::new();
        loop {
            let c = self.bump().ok_or("字符串没有收尾")?;
            if c == quote {
                return Ok(out);
            }
            if c != '\\' {
                out.push(c);
                continue;
            }
            match self.bump().ok_or("字符串没有收尾")? {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{8}'),
                'f' => out.push('\u{c}'),
                'u' => out.push(self.unicode_escape()?),
                other => out.push(other),
            }
        }
    }

    fn unicode_escape(&mut self) -> Result<char, String> {
        let code = if self.peek() == Some('{') {
            self.i += 1;
            let end = self.rest().find('}').ok_or("\\u{…} 没有收尾")?;
            let hex = &self.rest()[..end];
            let code = u32::from_str_radix(hex, 16).map_err(|_| "\\u{…} 里不是十六进制")?;
            self.i += end + 1;
            code
        } else {
            let hex = self.rest().get(..4).ok_or("\\u 后面要四位十六进制")?;
            let code = u32::from_str_radix(hex, 16).map_err(|_| "\\u 后面要四位十六进制")?;
            self.i += 4;
            code
        };
        char::from_u32(code).ok_or_else(|| "\\u 的码点不合法".to_string())
    }

    fn angle(&mut self) -> Result<String, String> {
        self.ws();
        if self.bump() != Some('⟨') {
            return Err("该是 ⟨".into());
        }
        let mut out = String::new();
        loop {
            match self.bump().ok_or("⟨…⟩ 没有收尾")? {
                '⟩' => return Ok(out),
                '\\' => out.push(self.bump().ok_or("⟨…⟩ 没有收尾")?),
                c => out.push(c),
            }
        }
    }

    fn point(&mut self) -> Result<Cbor, String> {
        self.expect('(')?;
        let x = self.number()?;
        self.expect(',')?;
        let y = self.number()?;
        self.expect(')')?;
        let as_float = |v: Cbor| match v {
            Cbor::Int(i) => Ok(Cbor::Float(i as f64)),
            Cbor::Float(f) => Ok(Cbor::Float(f)),
            _ => Err("点的坐标要是数字".to_string()),
        };
        Ok(Cbor::Tag(TAG_POINT, Box::new(Cbor::Array(vec![as_float(x)?, as_float(y)?]))))
    }

    /// 数字、带 `f` / `dec` 的数字、时长。
    fn number(&mut self) -> Result<Cbor, String> {
        self.ws();
        let start = self.i;
        if self.peek() == Some('-') {
            self.i += 1;
        }
        let digits_start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        if self.i == digits_start {
            return Err(format!("第 {start} 个字节该是数字"));
        }
        let negative = digits_start > start;
        let r = self.rest();
        if !negative && r.starts_with(|c: char| c.is_ascii_alphabetic() || c == 'µ') && !r.starts_with("dec") && !r.starts_with('f') && !r.starts_with('e') && !r.starts_with('E') {
            while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || c == 'µ') {
                self.bump();
            }
            let text = self.s[start..self.i].replace('µ', "u");
            let (secs, nanos) = parse_duration(&text).ok_or_else(|| format!("时长「{text}」认不出来"))?;
            return Ok(duration_cbor(secs, nanos));
        }
        let mut float = false;
        if self.peek() == Some('.') && self.s[self.i + 1..].starts_with(|c: char| c.is_ascii_digit()) {
            float = true;
            self.i += 1;
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            float = true;
            self.i += 1;
            if matches!(self.peek(), Some('+' | '-')) {
                self.i += 1;
            }
            while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                self.i += 1;
            }
        }
        let text = &self.s[start..self.i];
        if self.rest().starts_with("dec") {
            self.i += 3;
            return Ok(Cbor::Tag(TAG_DECIMAL, Box::new(Cbor::Text(text.to_string()))));
        }
        if self.peek() == Some('f') {
            self.i += 1;
            float = true;
        }
        if float {
            text.parse::<f64>().map(Cbor::Float).map_err(|_| format!("数字「{text}」认不出来"))
        } else {
            text.parse::<i128>().map(Cbor::Int).map_err(|_| format!("数字「{text}」认不出来"))
        }
    }

    fn keyword(&mut self, depth: usize) -> Result<Cbor, String> {
        let start = self.i;
        let w = self.word().to_string();
        // 带前缀的字符串：d"…" 时间、u"…" UUID、r"…" 记录
        if w.len() == 1 && matches!(self.peek(), Some('"' | '\'')) {
            let text = self.string()?;
            return match w.as_str() {
                "d" => parse_datetime(&text)
                    .map(|(s, n)| Cbor::Tag(TAG_DATETIME, Box::new(Cbor::Array(vec![Cbor::Int(i128::from(s)), Cbor::Int(i128::from(n))]))))
                    .ok_or_else(|| format!("时间「{text}」认不出来")),
                "u" => parse_uuid(&text).map(|b| Cbor::Tag(TAG_UUID, Box::new(Cbor::Bytes(b)))).ok_or_else(|| format!("UUID「{text}」认不出来")),
                "r" => parse_literal(&text),
                other => Err(format!("「{other}\"…\"」认不出来")),
            };
        }
        if self.rest().starts_with("::") {
            while self.rest().starts_with("::") {
                self.i += 2;
                self.word();
            }
            let path = self.s[start..self.i].to_string();
            self.expect('(')?;
            let arg = self.string()?;
            self.expect(')')?;
            return match path.as_str() {
                "type::table" => Ok(Cbor::Tag(TAG_TABLE, Box::new(Cbor::Text(arg)))),
                "encoding::base64::decode" => base64_decode(&arg).map(Cbor::Bytes).ok_or_else(|| "base64 认不出来".to_string()),
                other => Err(format!("函数 {other} 认不出来")),
            };
        }
        if self.peek() == Some(':') {
            return self.record_after_table(w, depth);
        }
        match w.to_ascii_lowercase().as_str() {
            "true" => Ok(Cbor::Bool(true)),
            "false" => Ok(Cbor::Bool(false)),
            "null" => Ok(Cbor::Null),
            "none" => Ok(Cbor::Tag(TAG_NONE, Box::new(Cbor::Null))),
            _ => Err(format!("「{w}」认不出来")),
        }
    }

    fn record_after_table(&mut self, table: String, depth: usize) -> Result<Cbor, String> {
        if self.bump() != Some(':') {
            return Err("记录 ID 的表名后面该是「:」".into());
        }
        let key = match self.peek() {
            Some('⟨') => Cbor::Text(self.angle()?),
            Some('[') => self.array(depth + 1)?,
            Some('{') => self.object(depth + 1)?,
            Some('u') if self.rest()[1..].starts_with(['"', '\'']) => {
                self.i += 1;
                let text = self.string()?;
                Cbor::Tag(TAG_UUID, Box::new(Cbor::Bytes(parse_uuid(&text).ok_or_else(|| format!("UUID「{text}」认不出来"))?)))
            }
            _ => {
                let start = self.i;
                if self.peek() == Some('-') {
                    self.i += 1;
                }
                self.word();
                let text = &self.s[start..self.i];
                if text.is_empty() || text == "-" {
                    return Err("记录 ID 的键是空的".into());
                }
                match text.parse::<i128>() {
                    Ok(i) => Cbor::Int(i),
                    Err(_) if !text.starts_with('-') => Cbor::Text(text.to_string()),
                    Err(_) => return Err(format!("记录 ID 的键「{text}」认不出来")),
                }
            }
        };
        Ok(Cbor::Tag(TAG_RECORD, Box::new(Cbor::Array(vec![Cbor::Text(table), key]))))
    }
}

fn key_of(k: &Cbor) -> &str {
    if let Cbor::Text(s) = k { s } else { "" }
}

/// 库把 GeoJSON 样子的对象当几何存；读回写法时照做，结果才和库里的一致。
fn geometry_from_object(entries: &[(Cbor, Cbor)]) -> Option<Cbor> {
    if entries.len() != 2 {
        return None;
    }
    let get = |name: &str| entries.iter().find(|(k, _)| key_of(k) == name).map(|(_, v)| v);
    let Some(Cbor::Text(kind_name)) = get("type") else { return None };
    let point = |v: &Cbor| -> Option<Cbor> {
        let Cbor::Array(a) = v else { return None };
        let n = |x: &Cbor| coord(x).map(Cbor::Float);
        (a.len() == 2).then_some(())?;
        Some(Cbor::Tag(TAG_POINT, Box::new(Cbor::Array(vec![n(&a[0])?, n(&a[1])?]))))
    };
    let list = |v: &Cbor, tag: u64, each: &dyn Fn(&Cbor) -> Option<Cbor>| -> Option<Cbor> {
        let Cbor::Array(a) = v else { return None };
        Some(Cbor::Tag(tag, Box::new(Cbor::Array(a.iter().map(each).collect::<Option<Vec<_>>>()?))))
    };
    let line = |v: &Cbor| list(v, TAG_LINE, &point);
    let polygon = |v: &Cbor| list(v, TAG_POLYGON, &line);
    if kind_name == "GeometryCollection" {
        let Some(Cbor::Array(items)) = get("geometries") else { return None };
        let geometries = items
            .iter()
            .map(|g| match g {
                Cbor::Tag(TAG_POINT..=TAG_MULTI_POLYGON, _) => Some(g.clone()),
                Cbor::Map(m) => geometry_from_object(m),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        return Some(Cbor::Tag(TAG_COLLECTION, Box::new(Cbor::Array(geometries))));
    }
    let coords = get("coordinates")?;
    match kind_name.as_str() {
        "Point" => point(coords),
        "LineString" => line(coords),
        "Polygon" => polygon(coords),
        "MultiPoint" => list(coords, TAG_MULTI_POINT, &point),
        "MultiLineString" => list(coords, TAG_MULTI_LINE, &line),
        "MultiPolygon" => list(coords, TAG_MULTI_POLYGON, &polygon),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|b| u8::from_str_radix(b, 16).unwrap()).collect()
    }

    fn text(s: &str) -> Cbor {
        Cbor::Text(s.into())
    }

    fn tag(t: u64, v: Cbor) -> Cbor {
        Cbor::Tag(t, Box::new(v))
    }

    fn rec(table: &str, key: Cbor) -> Cbor {
        tag(TAG_RECORD, Cbor::Array(vec![text(table), key]))
    }

    fn map(entries: Vec<(&str, Cbor)>) -> Cbor {
        Cbor::Map(entries.into_iter().map(|(k, v)| (text(k), v)).collect())
    }

    /// 实测：`SELECT * FROM ONLY probe_t:1`（中文、小数、时长、记录链接、时间、UUID）的 `/rpc` 答复。
    const RPC_RECORD: &str = "a1 66 72 65 73 75 6c 74 81 a3 66 72 65 73 75 6c 74 a7 62 63 6e 63 e4 b8 ad 63 64 65 63 ca 63 31 2e 35 63 64 75 72 ce 81 19 01 2c 62 69 64 c8 82 67 70 72 6f 62 65 5f 74 01 64 6c 69 6e 6b c8 82 67 70 72 6f 62 65 5f 74 02 61 74 cc 82 1a 65 92 00 80 00 61 75 d8 25 50 01 91 e5 b9 9f 8a 7c 55 b2 f9 7c 2a 1c 3f 5e 6d 66 73 74 61 74 75 73 62 4f 4b 64 74 69 6d 65 68 31 37 30 2e 33 c2 b5 73";
    /// 实测：`SELEC nope;` 的语法错误。
    const RPC_PARSE_ERROR: &str = "a1 65 65 72 72 6f 72 a2 64 63 6f 64 65 39 7c ff 67 6d 65 73 73 61 67 65 78 92 54 68 65 72 65 20 77 61 73 20 61 20 70 72 6f 62 6c 65 6d 20 77 69 74 68 20 74 68 65 20 64 61 74 61 62 61 73 65 3a 20 50 61 72 73 65 20 65 72 72 6f 72 3a 20 55 6e 65 78 70 65 63 74 65 64 20 74 6f 6b 65 6e 20 60 61 6e 20 69 64 65 6e 74 69 66 69 65 72 60 2c 20 65 78 70 65 63 74 65 64 20 45 6f 66 0a 20 2d 2d 3e 20 5b 31 3a 37 5d 0a 20 20 7c 0a 31 20 7c 20 53 45 4c 45 43 20 6e 6f 70 65 3b 0a 20 20 7c 20 20 20 20 20 20 20 5e 5e 5e 5e 20 0a";
    /// 实测：`RETURN 1; RETURN probe_t:2;`。
    const RPC_TWO: &str = "a1 66 72 65 73 75 6c 74 82 a3 66 72 65 73 75 6c 74 01 66 73 74 61 74 75 73 62 4f 4b 64 74 69 6d 65 67 34 33 2e 35 c2 b5 73 a3 66 72 65 73 75 6c 74 c8 82 67 70 72 6f 62 65 5f 74 02 66 73 74 61 74 75 73 62 4f 4b 64 74 69 6d 65 67 31 35 2e 35 c2 b5 73";
    /// 实测：只读账号按数组键取 `probe_o:[probe_t:2, 0]`。
    const RPC_ARRAY_KEY: &str = "a1 66 72 65 73 75 6c 74 81 a3 66 72 65 73 75 6c 74 a2 62 69 64 c8 82 67 70 72 6f 62 65 5f 6f 82 c8 82 67 70 72 6f 62 65 5f 74 02 00 61 76 09 66 73 74 61 74 75 73 62 4f 4b 64 74 69 6d 65 68 31 35 38 2e 39 c2 b5 73";

    fn only_result(fixture: &str) -> Cbor {
        let RpcReply::Statements(mut s) = parse_reply(&hex(fixture)).unwrap() else { panic!("该是语句结果") };
        assert_eq!(s.len(), 1);
        assert!(s[0].ok);
        s.remove(0).result
    }

    #[test]
    fn real_record_reply_decodes_with_its_types() {
        let v = only_result(RPC_RECORD);
        assert_eq!(
            v,
            map(vec![
                ("cn", text("中")),
                ("dec", tag(TAG_DECIMAL, text("1.5"))),
                ("dur", tag(TAG_DURATION, Cbor::Array(vec![Cbor::Int(300)]))),
                ("id", rec("probe_t", Cbor::Int(1))),
                ("link", rec("probe_t", Cbor::Int(2))),
                ("t", tag(TAG_DATETIME, Cbor::Array(vec![Cbor::Int(1_704_067_200), Cbor::Int(0)]))),
                ("u", tag(TAG_UUID, Cbor::Bytes(hex("01 91 e5 b9 9f 8a 7c 55 b2 f9 7c 2a 1c 3f 5e 6d")))),
            ])
        );
        assert_eq!(
            to_json(&v),
            json!({
                "cn": "中",
                "dec": { "$surreal": "decimal", "q": "1.5dec", "v": "1.5" },
                "dur": { "$surreal": "duration", "q": "5m", "v": "5m" },
                "id": { "$surreal": "record", "q": "probe_t:1", "v": "probe_t:1" },
                "link": { "$surreal": "record", "q": "probe_t:2", "v": "probe_t:2" },
                "t": { "$surreal": "datetime", "q": "d\"2024-01-01T00:00:00Z\"", "v": "2024-01-01T00:00:00Z" },
                "u": { "$surreal": "uuid", "q": "u\"0191e5b9-9f8a-7c55-b2f9-7c2a1c3f5e6d\"", "v": "0191e5b9-9f8a-7c55-b2f9-7c2a1c3f5e6d" }
            })
        );
        assert_eq!(
            surql(&v).unwrap(),
            "{ cn: \"中\", dec: 1.5dec, dur: 5m, id: probe_t:1, link: probe_t:2, t: d\"2024-01-01T00:00:00Z\", u: u\"0191e5b9-9f8a-7c55-b2f9-7c2a1c3f5e6d\" }"
        );
    }

    #[test]
    fn parse_errors_and_several_statements_come_apart() {
        let RpcReply::Error { code, message } = parse_reply(&hex(RPC_PARSE_ERROR)).unwrap() else { panic!("该是错误") };
        assert_eq!(code, -32000);
        assert!(message.contains("Parse error") && message.contains("SELEC nope"));
        assert_eq!(error_position(&message), Some((1, 7)));
        assert_eq!(error_position("没有位置"), None);

        let RpcReply::Statements(s) = parse_reply(&hex(RPC_TWO)).unwrap() else { panic!("该是语句结果") };
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].ok, s[0].time.as_str(), &s[0].result), (true, "43.5µs", &Cbor::Int(1)));
        assert_eq!(s[1].result, rec("probe_t", Cbor::Int(2)));

        let v = only_result(RPC_ARRAY_KEY);
        assert_eq!(to_json(&v)["id"]["q"], "probe_o:[probe_t:2, 0]");
    }

    #[test]
    fn broken_input_is_an_error_not_a_panic() {
        let whole = hex(RPC_RECORD);
        for cut in [1, 10, 50, whole.len() - 1] {
            assert!(decode(&whole[..cut]).is_err(), "断在第 {cut} 字节");
        }
        assert!(decode(&[0x9f, 0x01, 0xff]).is_err(), "不定长不认");
        assert!(decode(&[0x5b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).is_err(), "声明的长度超过数据");
        assert!(decode(&[0x01, 0x02]).is_err(), "后面多出字节");
        let mut deep = vec![0x81; 300];
        deep.push(0x01);
        assert!(decode(&deep).is_err(), "嵌套太深");
    }

    #[test]
    fn requests_encode_the_way_the_database_reads_them() {
        let body = query_request(1, "RETURN $x;", vec![("x".into(), text("probe_t:1"))]);
        assert_eq!(
            decode(&body).unwrap(),
            map(vec![("id", Cbor::Int(1)), ("method", text("query")), ("params", Cbor::Array(vec![text("RETURN $x;"), map(vec![("x", text("probe_t:1"))])]))])
        );
        for n in [0i128, 23, 24, 255, 256, 65_535, 65_536, 4_294_967_296, -1, -25, -9_007_199_254_740_993] {
            assert_eq!(decode(&encode(&Cbor::Int(n))).unwrap(), Cbor::Int(n), "{n}");
        }
        let long = "字".repeat(100);
        assert_eq!(decode(&encode(&text(&long))).unwrap(), text(&long));
    }

    #[test]
    fn floats_keep_their_kind() {
        assert_eq!(decode(&[0xf9, 0x3c, 0x00]).unwrap(), Cbor::Float(1.0));
        assert_eq!(decode(&[0xf9, 0x3e, 0x00]).unwrap(), Cbor::Float(1.5));
        assert!(matches!(decode(&[0xf9, 0x80, 0x00]).unwrap(), Cbor::Float(f) if f == 0.0 && f.is_sign_negative()));
        assert_eq!(to_json(&Cbor::Float(1.0)), json!({ "$surreal": "float", "q": "1f", "v": 1.0 }));
        assert_eq!(to_json(&Cbor::Float(0.25)), json!(0.25));
        assert_eq!(surql(&Cbor::Float(-0.0)).unwrap(), "-0f");
        assert_eq!(surql(&Cbor::Float(1e300)).unwrap(), "1e300");
        assert_eq!(surql(&Cbor::Float(1.5e-7)).unwrap(), "1.5e-7");
        assert_eq!(to_json(&Cbor::Float(f64::NAN)), json!({ "$surreal": "unknown", "v": "NaN" }));
        assert_eq!(surql(&Cbor::Array(vec![Cbor::Float(f64::INFINITY)])), None, "无穷大写不回去，整个值都写不回去");
        assert_eq!(to_json(&Cbor::Int(9_007_199_254_740_993)), json!({ "$surreal": "int", "q": "9007199254740993", "v": "9007199254740993" }));
        assert_eq!(to_json(&Cbor::Int(-42)), json!(-42));
    }

    #[test]
    fn record_ids_are_written_the_way_surrealdb_reads_them_back() {
        // 左边是库给的 [表, 键]，右边是实测能读回同一个值的写法
        let cases = [
            (rec("pe", text("13292_0")), "pe:13292_0"),
            (rec("pe", text("123")), "pe:⟨123⟩"),
            (rec("pe", text("1e3")), "pe:⟨1e3⟩"),
            (rec("pe", Cbor::Int(-5)), "pe:-5"),
            (rec("pe", text("-5")), "pe:⟨-5⟩"),
            (rec("pe", text("a⟩b")), "pe:⟨a\\⟩b⟩"),
            (rec("pe", text("a\\b")), "pe:⟨a\\\\b⟩"),
            (rec("pe", text("中文")), "pe:⟨中文⟩"),
            (rec("odd table", text("x")), "⟨odd table⟩:x"),
            (rec("中", Cbor::Int(1)), "⟨中⟩:1"),
            (rec("pe", Cbor::Array(vec![text("a"), Cbor::Int(1), rec("pe", Cbor::Int(1))])), "pe:[\"a\", 1, pe:1]"),
            (rec("pe", map(vec![("a", Cbor::Int(1)), ("b c", text("d"))])), "pe:{ a: 1, \"b c\": \"d\" }"),
            (rec("USER", text("24575_314")), "USER:24575_314"),
            (rec("pe", text("none")), "pe:⟨none⟩"),
        ];
        for (v, want) in cases {
            assert_eq!(surql(&v).unwrap(), want);
            assert_eq!(parse_literal(want).unwrap(), v, "{want} 读回来要是同一个值");
        }
    }

    #[test]
    fn special_values_round_trip_through_their_written_form() {
        let line = tag(TAG_LINE, Cbor::Array(vec![tag(TAG_POINT, Cbor::Array(vec![Cbor::Float(1.0), Cbor::Float(2.0)])), tag(TAG_POINT, Cbor::Array(vec![Cbor::Float(3.0), Cbor::Float(4.0)]))]));
        let values = vec![
            tag(TAG_DATETIME, Cbor::Array(vec![Cbor::Int(1_704_067_200), Cbor::Int(123_456_789)])),
            tag(TAG_DATETIME, Cbor::Array(vec![Cbor::Int(-1), Cbor::Int(500_000_000)])),
            tag(TAG_DURATION, Cbor::Array(vec![Cbor::Int(33_019_506), Cbor::Int(7_008_009)])),
            tag(TAG_DURATION, Cbor::Array(vec![])),
            tag(TAG_DURATION, Cbor::Array(vec![Cbor::Int(5400)])),
            tag(TAG_TABLE, text("pe")),
            Cbor::Bytes(vec![0, 1, 2]),
            Cbor::Bytes(vec![255, 254, 253, 252]),
            tag(TAG_NONE, Cbor::Null),
            Cbor::Null,
            tag(TAG_POINT, Cbor::Array(vec![Cbor::Float(1.5), Cbor::Float(2.0)])),
            line.clone(),
            tag(TAG_DECIMAL, text("-0.001")),
            text("a\"b\\c\nd\te\u{1}f/g中文😀"),
            map(vec![("", Cbor::Int(5)), ("9x", Cbor::Int(4)), ("_ok", Cbor::Int(3)), ("a⟩", Cbor::Int(1)), ("true", Cbor::Bool(true))]),
            Cbor::Array(vec![Cbor::Float(1.0), Cbor::Float(0.1), Cbor::Int(9_007_199_254_740_993), Cbor::Bool(false)]),
        ];
        for v in values {
            let q = surql(&v).unwrap_or_else(|| panic!("{v:?} 写不出来"));
            assert_eq!(parse_literal(&q).unwrap_or_else(|e| panic!("{q}：{e}")), v, "{q}");
        }
        assert_eq!(surql(&tag(TAG_DURATION, Cbor::Array(vec![Cbor::Int(33_019_506), Cbor::Int(7_008_009)]))).unwrap(), "1y2w3d4h5m6s7ms8us9ns");
        assert_eq!(to_json(&tag(TAG_DURATION, Cbor::Array(vec![Cbor::Int(33_019_506), Cbor::Int(7_008_009)])))["v"], "1y2w3d4h5m6s7ms8µs9ns");
        assert_eq!(to_json(&tag(TAG_DATETIME, Cbor::Array(vec![Cbor::Int(-1), Cbor::Int(500_000_000)])))["v"], "1969-12-31T23:59:59.500Z");
        assert_eq!(surql(&tag(TAG_TABLE, text("pe"))).unwrap(), "type::table(\"pe\")");
        assert_eq!(surql(&Cbor::Bytes(vec![0, 1, 2])).unwrap(), "encoding::base64::decode(\"AAEC\")");
        assert_eq!(surql(&line).unwrap(), "{ coordinates: [[1.0, 2.0], [3.0, 4.0]], type: \"LineString\" }");
        assert_eq!(to_json(&line)["v"], json!({ "type": "LineString", "coordinates": [[1.0, 2.0], [3.0, 4.0]] }));
    }

    #[test]
    fn unknown_values_cannot_be_written_back() {
        let range = tag(49, Cbor::Array(vec![Cbor::Int(1), Cbor::Int(5)]));
        assert_eq!(to_json(&range), json!({ "$surreal": "unknown", "v": "标签 49 的值" }));
        assert_eq!(surql(&map(vec![("r", range)])), None);
        assert_eq!(to_json(&tag(TAG_DECIMAL, text("not a number")))["$surreal"], "unknown");
        assert_eq!(to_json(&tag(TAG_DATETIME, Cbor::Array(vec![Cbor::Int(i128::from(i64::MAX))])))["$surreal"], "unknown", "年份出了 0..=9999");
    }

    #[test]
    fn objects_that_already_carry_the_mark_are_wrapped() {
        let v = map(vec![("$surreal", Cbor::Int(2)), ("a b", Cbor::Int(1))]);
        assert_eq!(to_json(&v), json!({ "$surreal": "object", "o": { "$surreal": 2, "a b": 1 } }));
        assert_eq!(surql(&v).unwrap(), "{ \"$surreal\": 2, \"a b\": 1 }");
        assert_eq!(to_json(&Cbor::Undefined), json!({ "$surreal": "none", "q": "NONE", "v": null }));
    }

    #[test]
    fn datetimes_and_durations_parse_like_surrealdb() {
        assert_eq!(parse_datetime("2024-01-01T00:00:00Z"), Some((1_704_067_200, 0)));
        assert_eq!(parse_datetime("2024-01-01T08:00:00.5+08:00"), Some((1_704_067_200, 500_000_000)));
        assert_eq!(parse_datetime("1969-12-31T23:59:59.500Z"), Some((-1, 500_000_000)));
        assert_eq!(parse_datetime("2024-13-01T00:00:00Z"), None);
        assert_eq!(parse_datetime("2024-01-01"), None);
        assert_eq!(parse_duration("1h30m"), Some((5400, 0)));
        assert_eq!(parse_duration("1500ms"), Some((1, 500_000_000)));
        assert_eq!(parse_duration("5x"), None);
        assert_eq!(datetime_text(1_704_067_200, 123_000), Some("2024-01-01T00:00:00.000123Z".into()));
        assert_eq!(base64(b"ab"), "YWI=");
        assert_eq!(base64_decode("YWI="), Some(b"ab".to_vec()));
        assert_eq!(parse_uuid("0191e5b9-9f8a-7c55-b2f9-7c2a1c3f5e6d").map(|b| uuid_text(&b)), Some("0191e5b9-9f8a-7c55-b2f9-7c2a1c3f5e6d".into()));
        assert_eq!(parse_uuid("not-a-uuid"), None);
    }

    #[test]
    fn the_literal_reader_takes_what_the_page_writes() {
        let content = "{ name: \"/1RX\", owner: pe:13292_1, tags: [\"a\", 'b'], t: d'2026-11-26T06:17:13.500Z', n: NONE, nl: NULL, ok: true, -- 注释\n f: 2f, big: 12.50dec, g: { type: \"Point\", coordinates: [1, 2] }, }";
        let v = parse_literal(content).unwrap();
        let j = to_json(&v);
        assert_eq!(j["owner"]["q"], "pe:13292_1");
        assert_eq!(j["tags"], json!(["a", "b"]));
        assert_eq!(j["t"]["v"], "2026-11-26T06:17:13.500Z");
        assert_eq!((j["n"]["$surreal"].as_str(), &j["nl"], &j["ok"]), (Some("none"), &Value::Null, &json!(true)));
        assert_eq!(j["f"]["q"], "2f");
        assert_eq!(j["big"]["v"], "12.50");
        assert_eq!(j["g"]["q"], "(1.0, 2.0)");
        for bad in ["{ a: }", "[1, 2", "\"open", "pe:", "d\"yesterday\"", "unknown_word", "{ a: 1 } extra", "type::thing(\"a\")"] {
            assert!(parse_literal(bad).is_err(), "{bad}");
        }
    }
}
