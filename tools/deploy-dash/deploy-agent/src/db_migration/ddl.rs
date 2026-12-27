//! Only emit a small, non-executable subset of the canonical 2.1.4 schema syntax.
//! Never submit source DEFINE strings, expressions, permissions or events to root.
use super::{catalog::Schema, field, ident, validate_name};
use crate::proto::db_table_kind;
use crate::surreal_cbor::Cbor;
const UNSAFE: &str = "字段、默认值或索引无法安全原样重建";

fn path(s: &str) -> Option<String> {
    s.split('.')
        .map(|part| {
            let v = part
                .strip_prefix('`')
                .and_then(|s| s.strip_suffix('`'))
                .unwrap_or(part);
            (!v.is_empty() && v.chars().all(|c| c.is_alphanumeric() || c == '_')).then(|| ident(v))
        })
        .collect::<Option<Vec<_>>>()
        .map(|v| v.join("."))
}

fn kind(k: &str) -> Option<String> {
    if k.len() > 256 {
        return None;
    }
    if let Some((head, rest)) = k.split_once('<') {
        let inner = rest.strip_suffix('>')?;
        let x = match head {
            "record" => inner
                .split('|')
                .map(|n| path(n.trim()))
                .collect::<Option<Vec<_>>>()?
                .join(" | "),
            "array" | "set" | "option" => kind(inner)?,
            _ => return None,
        };
        return Some(format!("{head}<{x}>"));
    }
    matches!(
        k,
        "any"
            | "bool"
            | "bytes"
            | "datetime"
            | "decimal"
            | "duration"
            | "float"
            | "int"
            | "number"
            | "object"
            | "point"
            | "record"
            | "string"
            | "uuid"
            | "array"
            | "set"
            | "geometry"
    )
    .then(|| k.into())
}

fn literal(s: &str) -> bool {
    matches!(
        s,
        "true" | "false" | "NONE" | "NULL" | "[]" | "{}" | "time::now()" | "rand::uuid()"
    ) || (s.parse::<f64>().is_ok_and(f64::is_finite)
        && s.bytes()
            .all(|b| b.is_ascii_digit() || b".-eE+".contains(&b))
        && !s.contains("--"))
        || s.strip_prefix('\'')
            .and_then(|v| v.strip_suffix('\''))
            .is_some_and(|v| !v.contains(['\'', '\\', '\n', '\r', ';']))
}

fn column(tb: &str, key: &str, def: &str) -> Option<String> {
    let rest = def.strip_prefix(&format!("DEFINE FIELD {key} ON "))?;
    let (owner, spec) = rest.split_once(' ')?;
    if path(owner)? != ident(tb) {
        return None;
    }
    let mut spec = spec.strip_suffix(" PERMISSIONS FULL")?;
    let mut sql = format!("DEFINE FIELD {} ON {}", path(key)?, ident(tb));
    if let Some(s) = spec.strip_prefix("FLEXIBLE ") {
        sql.push_str(" FLEXIBLE");
        spec = s;
    }
    if let Some(s) = spec.strip_prefix("TYPE ") {
        let (k, rest) = s.split_once(' ').unwrap_or((s, ""));
        sql.push_str(&format!(" TYPE {}", kind(k)?));
        spec = rest;
    }
    if let Some(s) = spec.strip_prefix("READONLY") {
        sql.push_str(" READONLY");
        spec = s.trim_start();
    }
    let (base, assert) = if let Some(a) = spec.strip_prefix("ASSERT ") {
        ("", a)
    } else {
        spec.split_once(" ASSERT ").unwrap_or((spec, ""))
    };
    if !base.is_empty() {
        let v = base.strip_prefix("DEFAULT ")?;
        if !literal(v) {
            return None;
        }
        sql.push_str(&format!(" DEFAULT {v}"));
    }
    if !assert.is_empty() {
        let (op, v) = assert.strip_prefix("$value ")?.split_once(' ')?;
        if !matches!(op, "=" | "!=" | ">" | "<" | ">=" | "<=") || !literal(v) {
            return None;
        }
        sql.push_str(&format!(" ASSERT $value {op} {v}"));
    }
    Some(sql)
}

fn index(tb: &str, key: &str, def: &str) -> Option<String> {
    let rest = def.strip_prefix(&format!("DEFINE INDEX {key} ON "))?;
    let (owner, cols) = rest.split_once(" FIELDS ")?;
    if path(owner)? != ident(tb) {
        return None;
    }
    let (cols, unique) = cols
        .strip_suffix(" UNIQUE")
        .map_or((cols, ""), |s| (s, " UNIQUE"));
    let fields = cols
        .split(',')
        .map(|p| path(p.trim()))
        .collect::<Option<Vec<_>>>()?
        .join(", ");
    Some(format!(
        "DEFINE INDEX {} ON {} FIELDS {fields}{unique}",
        path(key)?,
        ident(tb)
    ))
}

pub(super) fn create(s: &Schema) -> Result<Vec<String>, &'static str> {
    if !s.plain || s.events || !validate_name(&s.name) {
        return Err("含事件、依赖视图、非默认权限或变更流，不能自动建表");
    }
    let mut mode = match s.constraints.as_ref().and_then(|c| field(c, "kind")) {
        Some(Cbor::Text(k)) if matches!(k.as_str(), "NORMAL" | "ANY" | "RELATION") => k.clone(),
        None if s.kind == db_table_kind::NORMAL => "ANY".into(),
        _ => return Err("无法核实表类型"),
    };
    let relation = mode == "RELATION";
    if relation {
        let ty = s.constraints.as_ref().ok_or(UNSAFE)?;
        for (key, word) in [("in", "IN"), ("out", "OUT")] {
            if let Some(v) = field(ty, key) {
                let Cbor::Array(names) = v else {
                    return Err(UNSAFE);
                };
                let names = names
                    .iter()
                    .map(|n| match n {
                        Cbor::Text(n) if validate_name(n) => Ok(ident(n)),
                        _ => Err(UNSAFE),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                if !names.is_empty() {
                    mode.push_str(&format!(" {word} {}", names.join(" | ")));
                }
            }
        }
        if field(ty, "enforced") == Some(&Cbor::Bool(true)) {
            mode.push_str(" ENFORCED");
        }
    }
    let mut sql = vec![format!(
        "DEFINE TABLE {} TYPE {mode} {} PERMISSIONS NONE",
        ident(&s.name),
        if s.full { "SCHEMAFULL" } else { "SCHEMALESS" }
    )];
    for (name, value) in &s.fields {
        // TYPE array<T> also appears in INFO as an implicit field "field[*]".
        // Verify its exact definition and let the parent field create it once.
        if let Some(parent) = name.strip_suffix("[*]") {
            let def = s.fields.get(parent).ok_or(UNSAFE)?;
            let element = def
                .split_once(" TYPE array<")
                .or_else(|| def.split_once(" TYPE set<"))
                .and_then(|(_, v)| v.split_once("> ").map(|(k, _)| k))
                .ok_or(UNSAFE)?;
            if !value.ends_with(&format!(" TYPE {element} PERMISSIONS FULL"))
                || !value.starts_with(&format!("DEFINE FIELD {name} ON "))
                || kind(element).is_none()
            {
                return Err(UNSAFE);
            }
            continue;
        }
        let q = column(&s.name, name, value).ok_or(UNSAFE)?;
        // SurrealDB defines the two endpoint fields when creating TYPE RELATION.
        if relation && matches!(name.as_str(), "in" | "out") {
            if q.contains(" DEFAULT ") || q.contains(" ASSERT ") || q.contains(" READONLY") {
                return Err(UNSAFE);
            }
        } else {
            sql.push(q);
        }
    }
    for (name, value) in &s.indexes {
        sql.push(index(&s.name, name, value).ok_or(UNSAFE)?);
    }
    Ok(sql)
}

#[test]
fn arbitrary_ddl_is_never_replayed() {
    assert!(
        column(
            "t",
            "a",
            "DEFINE FIELD a ON t TYPE string DEFAULT time::now() PERMISSIONS FULL"
        )
        .is_some()
    );
    assert!(
        column(
            "t",
            "a",
            "DEFINE FIELD a ON t TYPE string DEFAULT fn::custom() PERMISSIONS FULL"
        )
        .is_none()
    );
    assert!(
        column(
            "t",
            "a",
            "DEFINE FIELD a ON other TYPE int PERMISSIONS FULL"
        )
        .is_none()
    );
    assert!(index("t", "ix", "DEFINE INDEX ix ON t FIELDS a; DELETE pe").is_none());
}
