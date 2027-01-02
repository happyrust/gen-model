use super::*;
use glam::{DMat3, DVec3};
use tty::Truth;

fn axis(s: &str) -> Option<DVec3> {
    Some(match s {
        "E" | "X" => DVec3::X,
        "W" | "-X" => -DVec3::X,
        "N" | "Y" => DVec3::Y,
        "S" | "-Y" => -DVec3::Y,
        "U" | "Z" => DVec3::Z,
        "D" | "-Z" => -DVec3::Z,
        _ => return None,
    })
}
fn direction(s: &str) -> Option<DVec3> {
    let mut words = s.split_whitespace();
    let mut v = axis(words.next()?)?;
    while let Some(deg) = words.next() {
        let rad = deg
            .trim_end_matches("DEGREE")
            .parse::<f64>()
            .ok()?
            .to_radians();
        let other = axis(words.next()?)?;
        if v.dot(other).abs() > 1e-8 || !rad.is_finite() {
            return None;
        }
        v = (v * rad.cos() + other * rad.sin()).try_normalize()?;
    }
    Some(v)
}
fn orientation(s: &str) -> Option<DMat3> {
    let (a, b) = s.split_once(" AND ")?;
    let mut xyz = [DVec3::ZERO; 3];
    for s in [a, b] {
        let (key, dir) = s.split_once(" IS ")?;
        let i = ["X", "Y", "Z"].iter().position(|x| *x == key)?;
        if xyz[i] != DVec3::ZERO {
            return None;
        }
        xyz[i] = direction(dir)?;
    }
    let i = xyz.iter().position(|v| *v == DVec3::ZERO)?;
    xyz[i] = xyz[(i + 1) % 3].cross(xyz[(i + 2) % 3]).try_normalize()?;
    let y = xyz[1];
    let x = y.cross(xyz[2]).try_normalize()?;
    let z = x.cross(y);
    (z.dot(xyz[2]) > 0.99999 && x.dot(xyz[0]) > 0.99999).then(|| DMat3::from_cols(x, y, z))
}
pub(super) fn world_rotation(raw: &str) -> Option<[f64; 4]> {
    let raw = raw.trim().to_ascii_uppercase();
    let raw = raw
        .strip_prefix("ORIENTATION ")
        .or_else(|| raw.strip_prefix("ORI "))
        .unwrap_or(&raw);
    let raw = raw
        .strip_suffix(" WRT /*")
        .or_else(|| raw.strip_suffix(" WRT WORLD"))
        .unwrap_or(raw);
    Some(
        glam::DQuat::from_mat3(&orientation(raw)?)
            .normalize()
            .to_array(),
    )
}
fn position(s: &str) -> Option<DVec3> {
    let s = s.replace("MM", "");
    let mut words = s.split_whitespace();
    let mut pos = DVec3::ZERO;
    let mut seen = DVec3::ZERO;
    for _ in 0..3 {
        let dir = axis(words.next()?)?;
        let amount = words.next()?.parse::<f64>().ok()?;
        pos += dir * amount;
        seen += dir.abs();
    }
    (seen == DVec3::ONE && words.next().is_none() && pos.is_finite()).then_some(pos)
}
fn vector(v: &Value) -> Option<DVec3> {
    let a = v.as_array()?;
    if a.len() != 3 {
        return None;
    }
    Some(DVec3::new(a[0].as_f64()?, a[1].as_f64()?, a[2].as_f64()?))
}
fn number(s: &str) -> Option<f64> {
    let lower = s.to_ascii_lowercase();
    let s = lower.trim();
    for (unit, factor) in [
        ("degrees", 1.),
        ("degree", 1.),
        ("deg", 1.),
        ("mm", 1.),
        ("cm", 10.),
        ("rad", 180. / std::f64::consts::PI),
        ("m", 1000.),
        ("°", 1.),
        ("degc", 1.),
        ("pascal", 1.),
        ("pa", 1.),
        ("kg", 1.),
        ("mm2", 1.),
        ("mm3", 1.),
        ("", 1.),
    ] {
        if let Some(raw) = s.strip_suffix(unit)
            && let Ok(n) = raw.trim().parse::<f64>()
        {
            return (n * factor).is_finite().then_some(n * factor);
        }
    }
    None
}
fn equals_ref(raw: &str, id: &str, names: &Map<String>) -> Option<bool> {
    let id = canonical_ref(id)?;
    if raw.eq_ignore_ascii_case("nulref") || raw.eq_ignore_ascii_case("unset") {
        return Some(id == "0/0");
    }
    if let Some(r) = canonical_ref(raw) {
        return Some(id == r);
    }
    let name = names.get(&id)?;
    if names
        .values()
        .filter(|x| x.eq_ignore_ascii_case(name))
        .count()
        > 1
    {
        return None;
    }
    Some(name.eq_ignore_ascii_case(raw))
}
fn equals_tty(
    key: &str,
    raw: &str,
    field: &Field,
    policy: &Policy,
    ev: &Evidence,
    angle: bool,
) -> Option<bool> {
    let v = &field.value;
    let s = raw.trim();
    let upper = s.to_ascii_uppercase();
    if field.origin == "explicit-stream-default" && field.kind == "word" {
        return Some(matches!(upper.as_str(), "UNSET" | "" | "0"));
    }
    if field.unset || field.kind == "unset" || v.is_null() {
        return Some(
            matches!(upper.as_str(), "UNSET" | "NULREF" | "")
                || (field.kind == "word" && number(s) == Some(0.)),
        );
    }
    if key == "OWNER" || key == "REFNO" || field.kind == "ref" {
        return equals_ref(s, v.as_str()?, &ev.names);
    }
    if field.kind == "ref-array" {
        let refs = v
            .as_array()?
            .iter()
            .map(|v| canonical_ref(v.as_str()?))
            .collect::<Option<Vec<_>>>()?;
        let live: Vec<_> = refs
            .iter()
            .enumerate()
            .filter(|(_, id)| id.as_str() != "0/0")
            .collect();
        if live.is_empty() {
            return Some(matches!(upper.as_str(), "UNSET" | "NULREF" | ""));
        }
        if live.len() == 1 {
            return equals_ref(s, live[0].1, &ev.names);
        }
        let mut rendered = vec![];
        for (i, id) in live {
            let name = ev.names.get(id)?;
            if !equals_ref(name, id, &ev.names)? {
                return None;
            }
            rendered.push(format!("{} {name}", i + 1));
        }
        if rendered.join(" ").eq_ignore_ascii_case(s) {
            return Some(true);
        }
        if s.split_whitespace().next()?.parse::<usize>().is_ok() {
            return Some(false);
        }
    }
    // A dictionary can supply the literal text "unset" as its default.
    // Preserve case-sensitive text comparison before interpreting sentinels.
    if field.kind == "text" && v.as_str().is_some_and(|v| v.trim() == s) {
        return Some(true);
    }
    // E3D renders the zero IMPSTC state as Undefined (e3d_io::tty).
    if key == "IMPSTC" && field.kind == "int" && upper == "UNDEFINED" {
        return Some(v.as_i64()? == 0);
    }
    if upper == "UNSET" {
        return Some(
            v.as_str().is_some_and(|s| s.trim().is_empty())
                || v.as_array()
                    .is_some_and(|a| a.iter().all(|n| n.as_f64() == Some(0.))),
        );
    }
    let tol = if angle {
        policy.angle_deg
    } else if key.contains("POS") || upper.ends_with("MM") {
        policy.position_mm
    } else {
        policy.number
    };
    if matches!(key, "ORI" | "BFORI") && upper.contains(" IS ") {
        let m = orientation(&upper)?;
        let v = vector(v)?;
        let (y, z) = e3d_io::record::orientation::axes(v.to_array());
        let (y, z) = (DVec3::from_array(y), DVec3::from_array(z));
        let r = DMat3::from_cols(y.cross(z), y, z);
        let diff = m.transpose() * r;
        let trace = diff.x_axis.x + diff.y_axis.y + diff.z_axis.z;
        return Some(((trace - 1.) * 0.5).clamp(-1., 1.).acos().to_degrees() <= policy.angle_deg);
    }
    if let Some(vec) = vector(v) {
        if let Some(pos) = position(&upper) {
            return Some((vec - pos).abs().max_element() <= policy.position_mm);
        }
        if let Some(d) = direction(&upper) {
            return Some(d.angle_between(vec.try_normalize()?).to_degrees() <= policy.angle_deg);
        }
    }
    if let Some(array) = v.as_array() {
        let raw = s.trim_matches(['(', ')', '[', ']', ' ']);
        let values: Vec<_> = if field.kind == "text-array" {
            raw.split(',').map(str::trim).collect()
        } else {
            raw.split(|c: char| c.is_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .collect()
        };
        if values.len() != array.len() {
            return None;
        }
        for (raw, v) in values.into_iter().zip(array) {
            let sub = Field {
                kind: field.kind.trim_end_matches("-array").to_string(),
                value: v.clone(),
                ..Default::default()
            };
            if !equals_tty("", raw, &sub, policy, ev, angle)? {
                return Some(false);
            }
        }
        return Some(true);
    }
    if let Some(n) = v.as_f64() {
        return Some((number(s)? - n).abs() <= if field.kind == "int" { 0. } else { tol });
    }
    if let Some(b) = v.as_bool() {
        return Some(s.to_ascii_lowercase().parse::<bool>().ok()? == b);
    }
    if field.kind == "word"
        && let (Ok(n), Some(degrees)) = (v.as_str()?.parse::<u32>(), number(s))
    {
        if angle {
            return Some((f64::from(n as i32) / 100. - degrees).abs() <= policy.angle_deg);
        }
        if (n as i32) < 0 {
            return Some(f64::from(n as i32) == degrees);
        }
    }
    let actual = v.as_str()?.trim();
    Some(if field.kind == "word" {
        actual.eq_ignore_ascii_case(s)
    } else {
        actual == s
    })
}

fn matches_db(v: &Value, actual: &Value, p: &Policy) -> bool {
    if v == actual {
        return true;
    }
    if let (Some(a), Some(b)) = (v.as_array(), actual.as_array()) {
        return a.len() == b.len() && a.iter().zip(b).all(|(a, b)| matches_db(a, b, p));
    }
    if let (Some(a), Some(b)) = (v.as_f64(), actual.as_f64()) {
        return (a - b).abs() <= p.number;
    }
    if let (Some(a), Some(b)) = (
        v.as_str().and_then(canonical_ref),
        actual.as_str().and_then(canonical_ref),
    ) {
        return a == b;
    }
    false
}
/// The direct reader keeps the WORD codes. Typed tables can store the same
/// ordered array as decoded words, whereas integer arrays must stay numeric.
fn matches_stored_field(field: &Field, actual: &Value, policy: &Policy) -> bool {
    // ATT_UDA.v retains NamedAttrValue's externally tagged representation.
    // Only accept the single expected variant for this physical UDA type.
    // Scalar legacy rows and PE record links still take the ordinary path.
    let actual = if field.origin == "uda-stored"
        && let Some(object) = actual.as_object()
    {
        if object.len() != 1 {
            return false;
        }
        let tag = match field.kind.as_str() {
            "text" => "StringType",
            "int" => "IntegerType",
            "real" => "F32Type",
            "bool" => "BoolType",
            "int-array" | "raw-words" => "IntArrayType",
            "real-array" | "vec3" => "F32VecType",
            "ref-array" => "RefU64Array",
            "text-array" => "StringArrayType",
            "bool-array" => "BoolArrayType",
            _ => return false,
        };
        let Some(value) = object.get(tag) else {
            return false;
        };
        value
    } else {
        actual
    };
    if field.origin == "uda-stored"
        && matches!(
            field.kind.as_str(),
            "text" | "text-array" | "bool" | "bool-array" | "int" | "int-array"
        )
    {
        // A text UDA that resembles a reference still has literal text semantics.
        return field.value == *actual;
    }
    if field.kind != "word-array" {
        return matches_db(&field.value, actual, policy);
    }
    let (Some(expected), Some(values)) = (field.value.as_array(), actual.as_array()) else {
        return false;
    };
    expected.len() == values.len()
        && expected.iter().zip(values).all(|(raw, stored)| {
            let Some(code) = raw.as_u64().and_then(|v| u32::try_from(v).ok()) else {
                return false;
            };
            stored == raw
                || stored
                    .as_str()
                    .is_some_and(|s| s == aios_e3d_record::direct_attmap::word_text(code, None))
        })
}

// The type table can widen a source f32 exactly, while the frozen JSON
// holds its shorter decimal spelling. Do not round the stored f64.
fn matches_storage_value(key: &str, field: &Field, actual: &Value, policy: &Policy) -> bool {
    if matches_stored_field(field, actual, policy) || (field.unset && actual.is_null()) {
        return true;
    }
    if field.unset
        || !matches!(key, "POS" | "HPOS" | "TPOS")
        || !matches!(field.origin.as_str(), "stored" | "explicit")
        || !matches!(field.kind.as_str(), "vec3" | "real-array")
    {
        return false;
    }
    let (Some(a), Some(b)) = (field.value.as_array(), actual.as_array()) else {
        return false;
    };
    a.len() == 3
        && b.len() == 3
        && a.iter().zip(b).all(|(source, stored)| {
            let (Some(x), Some(y)) = (source.as_f64(), stored.as_f64()) else {
                return false;
            };
            (x - y).abs() <= policy.number || f64::from(x as f32) == y
        })
}

fn named_value<'a>(row: &'a Value, key: &str) -> Option<&'a Value> {
    row.as_object()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}
fn storage(t: &Ticket, ev: &Evidence, id: &str, e: &Element, report: &mut Report) {
    let cat = "storage";
    let Some(s) = ev.stored.get(id) else {
        report.gap(id, cat, "pe", "无法读取持久化快照");
        return;
    };
    let active = s.pe.is_object() && s.pe["deleted"] != true;
    report.check(
        id,
        cat,
        "pe.exists",
        json!(!e.deleted),
        json!(active),
        active != e.deleted,
        "pe 存在性不一致",
    );
    report.check(
        id,
        cat,
        "residual",
        json!([]),
        json!(s.residual),
        s.residual.is_empty(),
        "删除、类型变更或 UDA 定义存在残留",
    );
    let owners: Vec<_> = if e.deleted {
        vec![]
    } else {
        e.owner.clone().into_iter().collect()
    };
    report.check(
        id,
        cat,
        "pe_owner.out",
        json!(owners),
        json!(s.owners),
        s.owners == owners,
        "属主边不一致",
    );
    report.check(
        id,
        cat,
        "pe_owner.in",
        json!(e.members),
        json!(s.children),
        s.children == e.members,
        "成员或顺序不一致",
    );
    report.check(
        id,
        cat,
        "noun.exists",
        json!(!e.deleted),
        json!(s.row.is_object()),
        s.row.is_object() != e.deleted,
        "类型表存在性不一致",
    );
    if e.deleted {
        return;
    }
    let expected = e
        .stored_name
        .as_deref()
        .unwrap_or_default()
        .trim_start_matches('/');
    if s.row.is_object() {
        report.check(
            id,
            cat,
            "noun.TYPE",
            json!(e.noun),
            s.row["TYPE"].clone(),
            s.row["TYPE"] == e.noun,
            "类型表类型不一致",
        );
        report.check(
            id,
            cat,
            "noun.REFNO",
            json!(id),
            s.row["REFNO"].clone(),
            typed_link(&s.row["REFNO"], "pe", id),
            "类型表对象链接不一致",
        );
        let owner = &s.row["OWNER"];
        let owner_ok = e.owner.as_ref().map_or_else(
            || owner.is_null() || typed_link(owner, "pe", "0/0"),
            |o| typed_link(owner, "pe", o),
        );
        report.check(
            id,
            cat,
            "noun.OWNER",
            json!(e.owner),
            owner.clone(),
            owner_ok,
            "类型表属主不一致",
        );
        let actual = s.row["NAME"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches('/');
        report.check(
            id,
            cat,
            "noun.NAME",
            json!(expected),
            json!(actual),
            actual == expected,
            "类型表名称不一致",
        );
    }
    if active {
        let name = s.pe["name"]
            .as_str()
            .unwrap_or_default()
            .trim_start_matches('/');
        report.check(
            id,
            cat,
            "pe.dbnum",
            json!(t.dbnum),
            s.pe["dbnum"].clone(),
            s.pe["dbnum"] == t.dbnum,
            "对象归属库错误",
        );
        report.check(
            id,
            cat,
            "pe.refno",
            json!(id),
            s.pe["refno"].clone(),
            typed_link(&s.pe["refno"], &e.noun, id),
            "对象类型链接错误",
        );
        report.check(
            id,
            cat,
            "pe.name",
            json!(expected),
            json!(name),
            name == expected,
            "名称未更新",
        );
        report.check(
            id,
            cat,
            "pe.noun",
            json!(e.noun),
            s.pe["noun"].clone(),
            s.pe["noun"] == e.noun,
            "类型未更新",
        );
        let actual = s.pe["owner"]
            .as_str()
            .and_then(canonical_ref)
            .filter(|r| r != "0/0");
        report.check(
            id,
            cat,
            "pe.owner",
            json!(e.owner),
            json!(actual),
            actual == e.owner,
            "属主未更新",
        );
        let ses = s.pe["sesno"].as_i64();
        let min = if ev.changes.contains(id) && !t.model_only {
            // The receipt's included sessions are authoritative even for older
            // tickets that used the first included session as their left edge.
            t.sessions
                .iter()
                .copied()
                .filter_map(|s| i32::try_from(s).ok())
                .filter(|s| *s >= t.start && *s <= t.end)
                .min()
                .unwrap_or_else(|| t.start.saturating_add(1).min(t.end))
        } else {
            0
        };
        report.check(
            id,
            cat,
            "pe.sesno",
            json!([min, t.end]),
            json!(ses),
            ses.is_some_and(|n| n >= i64::from(min) && n <= i64::from(t.end)),
            "落库会话超出窗口",
        );
    }
    for (key, f) in &e.fields {
        if matches!(key.as_str(), "NAME" | "TYPE" | "OWNER" | "REFNO") {
            continue;
        }
        let uda = key.starts_with(':');
        // The attribute reader preserves undecoded UKEYs as UDA:xxxxxxxx.
        // There is no trustworthy name to look up in ATT_UDA in that case.
        if key.starts_with(":UDA:") {
            report.gap(id, cat, key, "UDA 缺少字典定义，无法将源键对应到落库记录");
            continue;
        }
        let actual = if uda {
            s.udas.get(key)
        } else {
            named_value(&s.row, key)
        };
        if ev
            .ambiguous_udas
            .get(id)
            .is_some_and(|names| names.contains(key))
            && (actual.is_some() || f.origin == "uda-stored")
        {
            report.gap(id, cat, key, "同名 UDA 无法唯一对应落库定义");
            continue;
        }
        let required =
            matches!(f.origin.as_str(), "stored" | "explicit" | "uda-stored") && !f.unset;
        if !required && actual.is_none() {
            continue;
        }
        let missing = Value::Null;
        let actual = actual.unwrap_or(&missing);
        let ok = matches_storage_value(key, f, actual, &t.policy);
        report.check(
            id,
            cat,
            key,
            f.value.clone(),
            actual.clone(),
            ok,
            if uda {
                "UDA 定义或值不一致"
            } else {
                "类型表属性不一致"
            },
        );
    }
    for (key, value) in &s.udas {
        if !e.fields.contains_key(key) {
            report.check(id, cat, key, Value::Null, value.clone(), false, "多余 UDA");
        }
    }
    if let Some(row) = s.row.as_object() {
        for (key, value) in row {
            let k = key.to_ascii_uppercase();
            if !matches!(
                k.as_str(),
                "ID" | "REFNO" | "TYPE" | "NAME" | "OWNER" | "DBNUM" | "SESNO" | "DELETED"
            ) && !value.is_null()
                && !e.fields.contains_key(&k)
            {
                report.gap(id, cat, key, "类型表存在无法映射的属性");
            }
        }
    }
}

fn field_key(e: &Element, k: &str) -> String {
    let k = k.trim().to_ascii_uppercase();
    if e.fields.contains_key(&k) {
        return k;
    }
    if let Some(alias) = e.aliases.get(&k) {
        return alias.clone();
    }
    match k.as_str() {
        "POSITION" => "POS".into(),
        "ORIENTATION" => "ORI".into(),
        "DESCRIPTION" => "DESC".into(),
        "PURPOSE" => "PURP".into(),
        "FUNCTION" => "FUNC".into(),
        "POSFLAG" => "POSF".into(),
        "DETREF" => "DETA".into(),
        "HPOSITION" => "HPOS".into(),
        "TPOSITION" => "TPOS".into(),
        "HDIRECTION" => "HDIR".into(),
        "TDIRECTION" => "TDIR".into(),
        _ => k,
    }
}

pub(super) fn attributes(
    t: &Ticket,
    ev: &Evidence,
    truth: &Truth,
    report: &mut Report,
    check_storage: bool,
) {
    let cat = "attributes";
    let same_source = !t.source_token.is_empty() && truth.source == digest(&t.source_token);
    if !truth.objects.is_empty() && !t.source_token.is_empty() && !same_source {
        report.gap("", cat, "identity", "TTY 证据与目标会话不一致");
        return;
    }
    for gap in &ev.gaps {
        report.gap("", cat, "scope", gap);
    }
    for (id, gaps) in &ev.attribute_gaps {
        for gap in gaps {
            report.gap(id, cat, "attributes", gap);
        }
    }
    for (id, gap) in &truth.gaps {
        report.gap(
            id,
            if gap.starts_with("RVM") {
                "geometry"
            } else {
                cat
            },
            "identity",
            gap,
        );
    }
    for (id, e) in &ev.elements {
        if check_storage {
            storage(t, ev, id, e, report)
        }
        let Some(obj) = truth.objects.get(id) else {
            report.gap(id, cat, "ATTLIST", "缺少同版 TTY 属性");
            continue;
        };
        if e.deleted {
            if obj.missing && !truth.deletions.contains(id) {
                report.gap(id, cat, "delete", "同版索引或存活祖先无法佐证删除");
                continue;
            }
            report.check(
                id,
                cat,
                "delete",
                json!(false),
                json!(!obj.missing),
                obj.missing,
                "TTY 仍存在已删除对象",
            );
            continue;
        }
        report.check(
            id,
            cat,
            "TYPE",
            json!(obj.noun),
            json!(e.noun),
            obj.noun == e.noun,
            "对象类型不一致",
        );
        report.check(
            id,
            cat,
            "NAME",
            json!(obj.name),
            json!(e.name),
            obj.name.eq_ignore_ascii_case(&e.name),
            "对象身份或层级名称不一致",
        );
        let mut seen = Set::new();
        let bound = same_source
            && obj.noun == e.noun
            && obj.name.eq_ignore_ascii_case(&e.name)
            && !truth.gaps.contains_key(id)
            && !ev.attribute_gaps.contains_key(id);
        if let Some(names) = ev.ambiguous_udas.get(id) {
            for key in names {
                report.gap(
                    id,
                    cat,
                    key,
                    "当前对象类型有多个同名 UDA 定义，无法确认 TTY 对应的定义键",
                );
                seen.insert(key.clone());
            }
        }
        for (k, reason) in &obj.unavailable {
            let key = field_key(e, k);
            if seen.insert(key.clone()) {
                if bound && native::not_applicable(ev, id, e, obj, &key, check_storage) {
                    report
                        .not_applicable
                        .entry(id.clone())
                        .or_default()
                        .insert(key);
                } else {
                    report.gap(id, cat, &key, reason);
                }
            }
        }
        for (heading, raw) in &obj.values {
            if obj.unavailable.contains_key(heading) {
                continue;
            }
            let k = field_key(e, heading);
            if ev
                .ambiguous_udas
                .get(id)
                .is_some_and(|names| names.contains(&k))
            {
                continue;
            }
            if !seen.insert(k.clone()) {
                report.gap(id, cat, &k, "多个 TTY 字段映射到同一属性");
                continue;
            }
            if k == "NAME" || k == "TYPE" {
                let expected = if k == "NAME" { &e.name } else { &e.noun };
                if !raw.eq_ignore_ascii_case(expected)
                    && !report
                        .findings
                        .iter()
                        .any(|f| f.refno == *id && f.category == cat && f.field == k)
                {
                    report.check(
                        id,
                        cat,
                        &k,
                        json!(raw),
                        json!(expected),
                        false,
                        "ATTLIST 身份不一致",
                    );
                }
                continue;
            }
            if k == "LOCK" && !e.fields.contains_key(&k) && raw.eq_ignore_ascii_case("false") {
                // Native unlocked structural default, see e3d_io::tty::reconcile_attlist.
                report.count(cat).checked += 1;
                continue;
            }
            let Some(f) = e.fields.get(&k) else {
                if let Some(default) = e.tty_defaults.get(&k) {
                    report.check(
                        id, cat, &k, json!(raw), json!(default),
                        raw.trim().eq_ignore_ascii_case(default),
                        "TTY 与未存储属性的类型默认值不一致",
                    );
                } else {
                    report.gap(id, cat, &k, "TTY 字段未映射到解析结果");
                }
                continue;
            };
            if f.origin == "pseudo-unevaluated" {
                report.gap(id, cat, &k, "Design 运行时伪属性缺少独立计算值");
                if let Some(gap) = report.findings.last_mut() {
                    gap.expected = json!(raw);
                }
                continue;
            }
            if k.starts_with(':')
                && let Some(lists) = &obj.lists
                && (lists.exact.get(&k).is_some_and(|v| v != raw)
                    || lists.attlist.contains(&k) != lists.udalis.contains(&k))
            {
                report.gap(id, cat, &k, "公开清单或 Q ATT 与属性取值冲突");
                continue;
            }
            let matched = match k.as_str() {
                "TYPEX" | "NAPP" => native::scalar(&k, raw, f, &e.noun),
                "SPAMAP" | "UNUSED" => None,
                _ => equals_tty(&k, raw, f, &t.policy, ev, e.angles.contains(&k)),
            };
            match matched {
                Some(ok) => report.check(
                    id,
                    cat,
                    &k,
                    json!(raw),
                    f.value.clone(),
                    ok,
                    "TTY 与同版解析值不一致",
                ),
                None => report.gap(id, cat, &k, "单位、引用或字段值无法可靠解析"),
            }
        }
        for k in e
            .fields
            .keys()
            .chain(ev.uda_names.get(&e.noun).into_iter().flatten())
        {
            if k != "REFNO" && !k.starts_with(":UDA:") && seen.insert(k.clone()) {
                if bound
                    && k == "UNUSED"
                    && ev.empty_unused.contains(id)
                    && e.fields.get(k).is_some_and(native::null_reference)
                {
                    report
                        .reserved_slots
                        .entry(id.clone())
                        .or_default()
                        .insert(k.clone());
                    continue;
                }
                if bound && k == "SPAMAP" {
                    native::check_spatial(t, ev, id, &e.fields[k], report);
                    continue;
                }
                let reason = if k.starts_with(':') {
                    "TTY 未返回字典声明的 UDA"
                } else {
                    "Design 的 ATTLIST 未列出此属性"
                };
                report.gap(id, cat, k, reason);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn type_defaults_are_only_evidence_for_the_fields_design_actually_reports() {
        let id = "24382/25";
        let mut ev = Evidence::default();
        ev.elements.insert(id.into(), Element {
            noun: "BOX".into(),
            tty_defaults: [
                ("ORRF".into(), "Nulref".into()),
                ("PURP".into(), "unset".into()),
                ("REPCOU".into(), "0".into()),
                ("UNLISTED".into(), "unset".into()),
            ].into(),
            aliases: [("REPCOUNT".into(), "REPCOU".into())].into(),
            ..Default::default()
        });
        let mut truth = Truth::default();
        truth.objects.insert(id.into(), tty::Object {
            noun: "BOX".into(),
            values: [
                ("ORRF".into(), "Nulref".into()),
                ("PURPOSE".into(), "unset".into()),
                ("REPCOUNT".into(), "0".into()),
            ].into(),
            ..Default::default()
        });
        let mut report = Report::default();
        attributes(&test_ticket(), &ev, &truth, &mut report, false);
        assert!(report.findings.is_empty());
        assert_eq!(report.attributes.checked, 5);
        let values = &mut truth.objects.get_mut(id).unwrap().values;
        values.insert("ORRF".into(), "unset".into());
        values.insert("PURPOSE".into(), "Nulref".into());
        values.insert("REPCOUNT".into(), "1".into());
        values.insert("UNKNOWN".into(), "unset".into());
        let mut report = Report::default();
        attributes(&test_ticket(), &ev, &truth, &mut report, false);
        assert_eq!(report.attributes.different, 3);
        assert_eq!(report.attributes.unavailable, 1);
        assert!(report.findings.iter().any(|f| f.gap && f.field == "UNKNOWN"));
    }

    #[test]
    fn stored_positions_accept_only_the_exact_widening_of_the_source_float() {
        let p = Policy::default();
        let f = Field {
            origin: "stored".into(),
            kind: "vec3".into(),
            value: json!([-312661.02, 304799.83, 107278.84]),
            unset: false,
        };
        let exact = json!([-312661.03125, 304799.84375, 107278.84375]);
        for key in ["POS", "HPOS", "TPOS"] {
            assert!(matches_storage_value(key, &f, &exact, &p));
            // A different f32, and a non-canonical f64 in the same f32 bin.
            for x in [-312661.0625, -312661.032] {
                let mut wrong = exact.clone();
                wrong[0] = json!(x);
                assert!(!matches_storage_value(key, &f, &wrong, &p));
            }
            assert!(!matches_storage_value(key, &f, &json!([0, 0]), &p));
            assert!(!matches_storage_value(key, &f, &Value::Null, &p));
        }
        assert!(!matches_storage_value("ORI", &f, &exact, &p));
        let mut other = f;
        other.kind = "int-array".into();
        assert!(!matches_storage_value("POS", &other, &exact, &p));
    }

    #[test]
    fn stored_uda_tags_are_checked_by_type_and_value() {
        let field = |kind: &str, value: Value| Field {
            kind: kind.to_owned(),
            origin: "uda-stored".into(),
            value,
            unset: false,
        };
        let policy = Policy::default();
        let text = field("text", json!("1"));
        assert!(matches_stored_field(&text, &json!({"StringType":"1"}), &policy));
        assert!(matches_stored_field(&text, &json!("1"), &policy));
        for wrong in [
            Value::Null, json!({"StringType":"2"}), json!({"IntegerType":1}),
            json!({"StringType":1}), json!({"Unknown":"1"}),
            json!({"StringType":"1","extra":0}),
        ] {
            assert!(!matches_stored_field(&text, &wrong, &policy), "{wrong:?}");
        }
        for (kind, tag, payload) in [
            ("text-array", "StringArrayType", json!(["foo", "bar"])),
            ("real-array", "F32VecType", json!([0.25, 1.5])),
            ("vec3", "F32VecType", json!([1.0, 2.0, 3.0])),
            ("bool-array", "BoolArrayType", json!([true, false])),
        ] {
            let tagged = json!({(tag):payload.clone()});
            assert!(matches_stored_field(&field(kind, payload), &tagged, &policy));
        }
        assert!(!matches_stored_field(
            &field("text", json!("24382/21")), &json!({"StringType":"24382_21"}), &policy,
        ));
        assert!(matches_stored_field(
            &field("ref", json!("24382/21")), &json!("pe:24382_21"), &policy,
        ));
        let mut system = text.clone();
        system.origin = "stored".into();
        assert!(!matches_stored_field(&system, &json!({"StringType":"1"}), &policy));
        assert!(matches_stored_field(&field("int", json!(0)), &json!({"IntegerType":0}), &policy));
        assert!(matches_stored_field(&field("bool", json!(false)), &json!({"BoolType":false}), &policy));
        assert!(matches_stored_field(&field("real", json!(1.2)), &json!({"F32Type":1.2001}), &policy));
        assert!(!matches_stored_field(&field("real", json!(1.2)), &json!({"F32Type":1.9}), &policy));
        assert!(matches_stored_field(&field("int-array", json!([3,4])), &json!({"IntArrayType":[3,4]}), &policy));
        assert!(!matches_stored_field(&field("int-array", json!([3,4])), &json!({"IntArrayType":[4,3]}), &policy));
    }

    #[test]
    fn pseudo_uda_needs_an_evaluator_and_only_template_stream_defaults_use_unset() {
        let id = "32576/65";
        let mut ev = Evidence::default();
        ev.elements.insert(
            id.into(),
            Element {
                name: "/B".into(),
                noun: "BEND".into(),
                fields: [
                    (
                        "CLUTCH".into(),
                        Field {
                            origin: "explicit-stream-default".into(),
                            kind: "word".into(),
                            value: json!("AUTO"),
                            unset: false,
                        },
                    ),
                    (
                        ":CUTLENGTH".into(),
                        Field {
                            origin: "pseudo-unevaluated".into(),
                            kind: "unset".into(),
                            value: Value::Null,
                            unset: true,
                        },
                    ),
                ]
                .into(),
                ..Default::default()
            },
        );
        let mut truth = Truth::default();
        truth.objects.insert(
            id.into(),
            tty::Object {
                name: "/B".into(),
                noun: "BEND".into(),
                values: [
                    ("CLUTCH".into(), "unset".into()),
                    (":CUTLENGTH".into(), "27mm".into()),
                ]
                .into(),
                ..Default::default()
            },
        );
        let mut report = Report::default();
        attributes(&test_ticket(), &ev, &truth, &mut report, false);
        assert_eq!(report.findings.len(), 1);
        assert!(report.findings[0].gap && report.findings[0].expected == "27mm");
        let e = ev.elements.get_mut(id).unwrap();
        e.fields.get_mut("CLUTCH").unwrap().origin = "explicit".into();
        e.fields.get_mut(":CUTLENGTH").unwrap().origin = "uda-stored".into();
        let mut report = Report::default();
        attributes(&test_ticket(), &ev, &truth, &mut report, false);
        assert_eq!(report.attributes.different, 2);
        assert_eq!(report.attributes.unavailable, 0);
    }

    #[test]
    fn word_arrays_use_the_persisted_decoder_and_preserve_order() {
        let policy = Policy::default();
        let mut field = Field {
            kind: "word-array".into(),
            value: json!([640481, 0, e3d_attlib::db1_hash("AUTO")]),
            ..Default::default()
        };
        assert!(matches_stored_field(
            &field,
            &json!(["NONE", "", "AUTO"]),
            &policy
        ));
        assert!(matches_stored_field(&field, &field.value, &policy));
        for wrong in [
            json!(["AUTO", "", "NONE"]),
            json!(["NONE", "AUTO"]),
            json!([640481.001, 0, "AUTO"]),
        ] {
            assert!(!matches_stored_field(&field, &wrong, &policy));
        }
        field.kind = "int-array".into();
        assert!(!matches_stored_field(
            &field,
            &json!(["NONE", "", "AUTO"]),
            &policy
        ));
    }

    #[test]
    fn design_sentinels_are_scoped_to_their_field_and_kind() {
        let ev = Evidence::default();
        let p = Policy::default();
        let check = |key, raw, kind: &str, value| {
            let field = Field {
                value,
                kind: kind.into(),
                ..Default::default()
            };
            equals_tty(key, raw, &field, &p, &ev, false)
        };
        for value in ["unset", "UNSET"] {
            assert_eq!(check(":NOTE", value, "text", json!(value)), Some(true));
            assert_eq!(
                check(":NOTE", value, "text", json!("specified")),
                Some(false)
            );
        }
        assert_eq!(check("IMPSTC", "Undefined", "int", json!(0)), Some(true));
        assert_eq!(check("IMPSTC", "Undefined", "int", json!(2)), Some(false));
        assert_eq!(check("NUMB", "Undefined", "int", json!(0)), None);
    }

    #[test]
    fn failed_dictionary_query_counts_once_even_if_attlist_also_failed() {
        let id = "24384/9";
        let mut ev = Evidence::default();
        let mut e = Element {
            noun: "EQUI".into(),
            name: "/A".into(),
            ..Default::default()
        };
        e.fields.insert(":ROOM".into(), Field::default());
        ev.uda_names.insert("EQUI".into(), [":ROOM".into()].into());
        ev.elements.insert(id.into(), e);
        let log = "VERIFY-0-BEGIN\nEQUIPMENT /A\nRef =24384/9\nType EQUI\nNOUN-ATTLIST-BEGIN\nZZA :Room\n(2,204) User defined attribute :Room not valid for element\nNOUN-ATTLIST-END\nVERIFY-UDA :ROOM\n(2,204) User defined attribute :Room not valid for element\nVERIFY-0-END";
        let mut report = Report::default();
        attributes(
            &test_ticket(),
            &ev,
            &tty::parse(log, &ev),
            &mut report,
            false,
        );
        report.complete(&ev);
        assert_eq!(report.attributes.unavailable, 1);
        assert_eq!(report.attributes.different, 0);
        assert_eq!(report.findings[0].field, ":ROOM");
        assert!(report.findings[0].reason.contains("(2,204)"));
        assert!(report.findings[0].reason.contains("不适用"));
        assert!(!report.findings[0].reason.contains("User defined"));
        assert_eq!(report.verdict(), "incomplete");
    }

    #[test]
    fn ambiguous_uda_never_matches_by_name_alone() {
        let mut ev = Evidence::default();
        let id = "24384/9";
        let key = ":HXYSIZE";
        let mut element = Element {
            noun: "BRAN".into(),
            name: "/B".into(),
            ..Default::default()
        };
        element.fields.insert(
            key.into(),
            Field {
                origin: "uda-default".into(),
                kind: "text".into(),
                value: json!("A"),
                unset: false,
            },
        );
        ev.elements.insert(id.into(), element);
        ev.ambiguous_udas.insert(id.into(), [key.into()].into());
        for repeats in 0..=2 {
            let rows = "ZZA :HXYSIZE\n:HXYSIZE A\n".repeat(repeats);
            let log = format!(
                "VERIFY-0-BEGIN\nBRANCH /B\nRef =24384/9\nType BRAN\nNOUN-ATTLIST-BEGIN\nZZA Name\nName /B\n{rows}NOUN-ATTLIST-END\nVERIFY-UDA :HXYSIZE\n:HXYSIZE A\nVERIFY-0-END"
            );
            let mut report = Report::default();
            attributes(
                &test_ticket(),
                &ev,
                &tty::parse(&log, &ev),
                &mut report,
                false,
            );
            report.complete(&ev);
            assert_eq!(report.verdict(), "incomplete");
            assert_eq!(report.attributes.unavailable, 1);
            assert_eq!(report.attributes.checked, 2);
            assert!(report.findings[0].reason.contains("同名 UDA"));
        }
    }
    #[test]
    fn direction_and_position_compare_in_native_units() {
        let ev = Evidence::default();
        let p = Policy::default();
        let f = |v| Field {
            value: v,
            kind: "vec3".into(),
            ..Default::default()
        };
        assert_eq!(
            equals_tty(
                "POS",
                "W 30mm N 2mm D 3mm",
                &f(json!([-30, 2, -3])),
                &p,
                &ev,
                false
            ),
            Some(true)
        );
        assert_eq!(
            equals_tty(
                "POS",
                "W 30mm N 2mm D 3mm",
                &f(json!([-30, 2, 497])),
                &p,
                &ev,
                false
            ),
            Some(false)
        );
        assert_eq!(
            equals_tty(
                "ORI",
                "Y is W and Z is U",
                &f(json!([0, 0, 90])),
                &p,
                &ev,
                false
            ),
            Some(true)
        );
        assert_eq!(
            equals_tty(
                "ORI",
                "Y is W and Z is U",
                &f(json!([0, 0, 89])),
                &p,
                &ev,
                false
            ),
            Some(false)
        );
        assert!(matches_db(
            &json!("=24384/24776"),
            &json!("pe:⟨24384_24776⟩"),
            &p
        ));
        assert!(!matches_db(&json!([1, 2]), &json!([2, 1]), &p));
        assert_eq!(number("-100000degC"), Some(-100000.));
        assert_eq!(number("0pascal"), Some(0.));
        assert_eq!(number("100unknown"), None);
        assert!(world_rotation("Orientation Y is N 0.1765 U and Z is S 89.823 U").is_some());
        assert!(world_rotation("Orientation Y is N and Z is N").is_none());
        assert_eq!(
            world_rotation("Orientation Y is N and Z is U WRT /*"),
            Some([0., 0., 0., 1.])
        );
    }

    #[test]
    fn a_dictionary_gap_only_reduces_coverage_of_affected_objects() {
        let mut ev = Evidence::default();
        let mut truth = Truth::default();
        for id in ["24384/10", "24384/11"] {
            ev.elements.insert(id.into(), Element::default());
            truth.objects.insert(id.into(), Default::default());
        }
        ev.attribute_gaps
            .insert("24384/10".into(), ["字典定义缺失".into()].into());
        let mut report = Report::default();
        attributes(&test_ticket(), &ev, &truth, &mut report, false);
        report.complete(&ev);
        assert_eq!((report.verified_objects, report.objects), (1, 2));
        assert_eq!(report.verdict(), "incomplete");
        report.gap("", "attributes", "TTY", "TTY 未配置");
        report.complete(&ev);
        assert_eq!(report.verified_objects, 0);
    }

    #[test]
    fn deletion_and_missing_tty_evidence_never_false_pass() {
        let id = "24384/22";
        let mut ev = Evidence::default();
        ev.elements.insert(
            id.into(),
            Element {
                deleted: true,
                ..Default::default()
            },
        );
        ev.stored.insert(id.into(), Stored::default());
        let run = |truth: &Truth| {
            let mut r = Report::default();
            attributes(&test_ticket(), &ev, truth, &mut r, true);
            r.complete(&ev);
            r
        };
        let mut truth = Truth::default();
        assert_eq!(run(&truth).verdict(), "incomplete");
        truth.objects.insert(
            id.into(),
            tty::Object {
                missing: true,
                ..Default::default()
            },
        );
        assert_eq!(run(&truth).verdict(), "incomplete");
        truth.deletions.insert(id.into());
        assert_eq!(run(&truth).verdict(), "passed");
        truth.objects.get_mut(id).unwrap().missing = false;
        assert_eq!(run(&truth).verdict(), "different");
    }
}
