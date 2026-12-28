//! 只生成要合并的兼容字段。用 CBOR 绑定参数保留记录链接和浮点类型。

use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

use crate::surreal_cbor::{self, Cbor};

/// 旧读侧的世界盒值表键前缀。
///
/// 新系统也写 `aabb` 表，但那是「按 mesh 去重的网格**本地**盒」，键是 mesh id
/// （`db_adapter.rs:2039`）。两者同表不同语义，键前缀必须区分开——mesh id
/// 不会以 `legacy_` 开头，所以不撞。
pub(crate) const AABB_TABLE: &str = "aabb";
/// 世界盒值表的键前缀。
pub(crate) const AABB_KEY_PREFIX: &str = "legacy_world_";
/// 世界变换值表（`trans`）的键前缀。新系统已完全不写 `trans` 表。
pub(crate) const TRANS_TABLE: &str = "trans";
/// 世界变换值表的键前缀。
pub(crate) const TRANS_KEY_PREFIX: &str = "legacy_worldtrans_";

/// 从一行里取字段。
pub(crate) fn field<'a>(row: &'a Cbor, key: &str) -> Option<&'a Cbor> {
    let Cbor::Map(m) = row else { return None };
    m.iter()
        .find(|(k, _)| matches!(k, Cbor::Text(s) if s == key))
        .map(|(_, v)| v)
}

/// 字段值是不是「空」（SurrealDB 的 `NONE`）。
///
/// `NONE` 在 CBOR 里是标签 6（`surreal_cbor::TAG_NONE`），`NULL` 是 0 值。
/// 两者对旧读侧不等价：`aabb.d != none` 判的是 `NONE`，`NULL` 会通过这个过滤
/// 然后解引用炸掉，所以这里两个都当空。
pub(crate) fn is_none(v: &Cbor) -> bool {
    matches!(v, Cbor::Null | Cbor::Undefined) || matches!(v, Cbor::Tag(6, _))
}

/// 一行的键：记录链接 `[表, 键]`。
pub(crate) fn record_table(v: &Cbor) -> Option<&str> {
    let Cbor::Tag(8, inner) = v else { return None };
    let Cbor::Array(parts) = inner.as_ref() else {
        return None;
    };
    let [Cbor::Text(name), _] = parts.as_slice() else {
        return None;
    };
    Some(name)
}

/// 一行的键（键部分）。
pub(crate) fn record_key(v: &Cbor) -> Option<&Cbor> {
    let Cbor::Tag(8, inner) = v else { return None };
    let Cbor::Array(parts) = inner.as_ref() else {
        return None;
    };
    match parts.as_slice() {
        [Cbor::Text(_), key] => Some(key),
        _ => None,
    }
}

/// 补值层要补的东西。
#[derive(Clone, Debug, Default)]
pub(crate) struct Supplements {
    /// `inst_relate.out`：`inst_info` 的记录链接。
    pub inst_out: Option<Cbor>,
    /// `inst_relate.aabb`：`aabb:⟨legacy_world_…⟩` 的记录链接。
    pub aabb_ref: Option<Cbor>,
    /// `inst_relate.world_trans`：`trans:⟨legacy_worldtrans_…⟩` 的记录链接。
    pub world_trans_ref: Option<Cbor>,
}

impl Supplements {
    /// 把补的字段并进投影结果。同名的**替换**（补的值是权威的）。
    pub(crate) fn apply(
        &self,
        mut fields: Vec<(String, Cbor)>,
        target: &str,
    ) -> Vec<(String, Cbor)> {
        let mut put = |name: &str, value: &Option<Cbor>| {
            if let Some(v) = value {
                fields.retain(|(k, _)| k != name);
                fields.push((name.to_string(), v.clone()));
            }
        };
        match target {
            "inst_relate" | "tubi_relate" => {
                put("out", &self.inst_out);
                put("aabb", &self.aabb_ref);
                put("world_trans", &self.world_trans_ref);
            }
            _ => {}
        }
        fields
    }
}

// 对象字段的传输顺序不应改变值表键，数组顺序和数值类型则必须保留。
fn canonical(value: &Cbor) -> Cbor {
    match value {
        Cbor::Map(entries) => {
            let mut sorted: Vec<_> = entries
                .iter()
                .map(|(k, v)| (k.clone(), canonical(v)))
                .collect();
            sorted.sort_by_cached_key(|(key, _)| surreal_cbor::encode(key));
            Cbor::Map(sorted)
        }
        Cbor::Array(items) => Cbor::Array(items.iter().map(canonical).collect()),
        Cbor::Tag(tag, inner) => Cbor::Tag(*tag, Box::new(canonical(inner))),
        _ => value.clone(),
    }
}

pub(super) fn row_digest(v: &Cbor) -> [u8; 32] {
    Sha256::digest(surreal_cbor::encode(&canonical(v))).into()
}

pub(crate) fn value_hash(value: &Cbor) -> String {
    format!(
        "{:x}",
        Sha256::digest(surreal_cbor::encode(&canonical(value)))
    )
}

/// 值表行的键：`<前缀><哈希>` 的记录链接。
pub(crate) fn value_ref(table: &str, prefix: &str, value: &Cbor) -> Cbor {
    record(table, Cbor::Text(format!("{prefix}{}", value_hash(value))))
}

/// 值表行的内容：`{ id: …, d: <值> }`。
///
/// 旧读侧读 `aabb.d` / `world_trans.d`——`.d` 是旧写侧约定的「数据字段」
/// （旧写侧 `export_data.rs:679` 的 `INSERT IGNORE INTO aabb { id: {}, d: {} }`）。
pub(crate) fn value_row(table: &str, prefix: &str, value: &Cbor) -> Cbor {
    let id = value_ref(table, prefix, value);
    Cbor::Map(vec![
        (Cbor::Text("id".into()), id),
        (Cbor::Text("d".into()), value.clone()),
    ])
}

/// 源行里已有的值字段（`aabb_d` / `world_trans_d`）。
pub(crate) fn inline_value(row: &Cbor, key: &str) -> Option<Cbor> {
    let v = field(row, key)?;
    if is_none(v) { None } else { Some(v.clone()) }
}

/// 一行渲染成 SurrealQL 的对象字面量。
///
/// 字段值用 `surreal_cbor::surql` 写回。记录链接写 `表:⟨键⟩`，与旧写侧一致。
#[cfg(test)]
fn render_object(id: &Cbor, fields: &[(String, Cbor)]) -> String {
    let entries = std::iter::once(("id".to_owned(), id.clone()))
        .chain(fields.iter().filter(|(name, _)| name != "id").cloned());
    surreal_cbor::surql(&object(entries)).expect("夹具应能无损表示")
}

/// 收集一批值里出现过的所有值表行，同一个值只出一行。
///
/// 返回值按哈希排序，保证同一批次的输出是确定的（幂等重放写出的 SQL 逐字相同）。
pub(crate) fn value_table_rows(table: &str, prefix: &str, values: &[Cbor]) -> Vec<Cbor> {
    let mut seen: BTreeMap<String, Cbor> = BTreeMap::new();
    for v in values {
        seen.entry(value_hash(v))
            .or_insert_with(|| value_row(table, prefix, v));
    }
    seen.into_values().collect()
}

pub(super) fn record(table: &str, key: Cbor) -> Cbor {
    Cbor::Tag(
        8,
        Box::new(Cbor::Array(vec![Cbor::Text(table.into()), key])),
    )
}

pub(super) fn object(fields: impl IntoIterator<Item = (String, Cbor)>) -> Cbor {
    Cbor::Map(
        fields
            .into_iter()
            .map(|(k, v)| (Cbor::Text(k), v))
            .collect(),
    )
}

fn vector(v: Option<&Cbor>, size: usize) -> bool {
    matches!(v, Some(Cbor::Array(a)) if a.len() == size && a.iter().all(|n|
        matches!(n, Cbor::Int(_)) || matches!(n, Cbor::Float(x) if x.is_finite())))
}

pub(super) fn model_patch(table: &str, row: &Cbor) -> Result<Supplements, &'static str> {
    let id = field(row, "id")
        .filter(|v| record_table(v) == Some(table))
        .ok_or("模型记录不属于所选表")?;
    let bounds = field(row, "aabb_d").ok_or("模型缺少世界盒")?;
    let transform = field(row, "world_trans_d").ok_or("模型缺少世界变换")?;
    if !vector(field(bounds, "mins"), 3)
        || !vector(field(bounds, "maxs"), 3)
        || !vector(field(transform, "translation"), 3)
        || !vector(field(transform, "scale"), 3)
        || !vector(field(transform, "rotation"), 4)
    {
        return Err("模型的世界盒或世界变换格式错误");
    }
    if field(row, "in").and_then(record_table) != Some("pe") {
        return Err("模型缺少 pe 端点");
    }
    let inst_out = match (table, field(row, "out").filter(|v| !is_none(v))) {
        ("tubi_relate", Some(id)) if record_table(id) == Some("inst_geo") => None,
        ("inst_relate", Some(id)) if record_table(id) == Some("inst_info") => Some(id.clone()),
        ("inst_relate", None) => {
            let key = record_key(id).ok_or("实例缺少记录键")?;
            Some(record("inst_info", key.clone()))
        }
        _ => return Err("模型的 out 端点类型错误"),
    };
    Ok(Supplements {
        inst_out,
        aabb_ref: Some(value_ref(AABB_TABLE, AABB_KEY_PREFIX, bounds)),
        world_trans_ref: Some(value_ref(TRANS_TABLE, TRANS_KEY_PREFIX, transform)),
    })
}

// 点号是十进制字符串，按对象键的字典序会把 10 排到 2 前面。
pub(super) fn point_set(source: &Cbor) -> Result<Option<Cbor>, &'static str> {
    let Some(value) = field(source, "ptset").filter(|v| !is_none(v)) else {
        return Ok(None);
    };
    let Cbor::Map(entries) = value else {
        return Err("目录点集格式错误");
    };
    let mut points = BTreeMap::new();
    for (name, point) in entries {
        let Cbor::Text(name) = name else {
            return Err("目录点号无效");
        };
        let n = name.parse::<u32>().map_err(|_| "目录点号无效")?;
        let pt = field(point, "pt").ok_or("缺少目录点坐标")?;
        if !vector(Some(pt), 3) || points.insert(n, pt.clone()).is_some() {
            return Err("目录点坐标无效或点号重复");
        }
    }
    if points.is_empty() {
        return Ok(None);
    }
    let data = object([("pt".into(), Cbor::Array(points.into_values().collect()))]);
    Ok(Some(object([
        ("d".into(), data),
        ("legacy_export".into(), Cbor::Bool(true)),
    ])))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surreal_cbor::parse_literal as parse;

    fn row(text: &str) -> Cbor {
        parse(text).expect("夹具能解析")
    }

    #[test]
    fn point_set_uses_numeric_order() {
        let src = row("{ptset:{'10':{pt:[4,5,6]},'2':{pt:[1,2,3]}}}");
        let p = point_set(&src).unwrap().unwrap();
        assert_eq!(field(&p, "d"), Some(&row("{pt:[[1,2,3],[4,5,6]]}")));
    }

    #[test]
    fn invalid_points_are_not_written() {
        assert!(point_set(&row("{ptset:{'1':{pt:[1,2]}}}")).is_err());
        assert!(point_set(&row("{ptset:{'1':{pt:[1,2,3]},'01':{pt:[1,2,3]}}}")).is_err());
    }

    #[test]
    fn missing_or_empty_point_set_has_no_projection() {
        for input in ["{}", "{ptset:NONE}", "{ptset:{}}"] {
            assert_eq!(point_set(&row(input)), Ok(None));
        }
    }

    #[test]
    fn 记录链接的表名和键都能读出来() {
        let v = row("pe:⟨8000_20⟩");
        assert_eq!(record_table(&v), Some("pe"));
        assert_eq!(record_key(&v), Some(&Cbor::Text("8000_20".into())));
    }

    #[test]
    fn 空值两种写法都算空() {
        assert!(is_none(&row("NONE")));
        assert!(is_none(&Cbor::Null));
        assert!(!is_none(&Cbor::Int(0)));
    }

    #[test]
    fn model_patch_rejects_foreign_ids() {
        let src = row("{id:pe:8000_20, in:pe:8000_20}");
        assert_eq!(
            model_patch("inst_relate", &src).unwrap_err(),
            "模型记录不属于所选表"
        );
    }

    #[test]
    fn 同一个值永远算出同一个键_不同的值键不同() {
        let a = row(r#"{ mins: [0, 0, 0], maxs: [1, 1, 1] }"#);
        let mut b = a.clone();
        if let Cbor::Map(entries) = &mut b {
            entries.reverse();
        }
        let c = row(r#"{ mins: [0, 0, 0], maxs: [2, 1, 1] }"#);
        assert_eq!(value_hash(&a), value_hash(&b));
        assert_ne!(value_hash(&a), value_hash(&c));
    }

    #[test]
    fn instance_and_tube_share_world_values_but_not_endpoints() {
        let mut patches = Vec::new();
        for (table, fields) in [
            ("inst_relate", "id:inst_relate:8000_20, booled_id:'mesh'"),
            (
                "tubi_relate",
                "id:tubi_relate:[pe:8000_20,0], out:inst_geo:mesh",
            ),
        ] {
            let source = row(&format!(
                "{{ {fields}, in:pe:8000_20, aabb_d:{{mins:[0,0,0],maxs:[1,2,3]}},
                 world_trans_d:{{translation:[0,0,0],rotation:[0,0,0,1],scale:[1,1,1]}} }}"
            ));
            let supplement = model_patch(table, &source).unwrap();
            patches.push(object(supplement.apply(Vec::new(), table)));
        }
        assert_eq!(field(&patches[0], "out"), Some(&row("inst_info:8000_20")));
        assert_eq!(field(&patches[1], "out"), None);
        for (name, table) in [("aabb", "aabb"), ("world_trans", "trans")] {
            assert_eq!(field(&patches[0], name).and_then(record_table), Some(table));
            assert_eq!(field(&patches[0], name), field(&patches[1], name));
        }
    }

    #[test]
    fn 值表键带前缀_不会撞新系统的_mesh_id() {
        let v = row(r#"{ mins: [0, 0, 0], maxs: [1, 1, 1] }"#);
        let id = value_ref(AABB_TABLE, AABB_KEY_PREFIX, &v);
        assert_eq!(record_table(&id), Some("aabb"));
        let key = record_key(&id).expect("有键");
        let Cbor::Text(key) = key else {
            panic!("键是字符串")
        };
        assert!(key.starts_with(AABB_KEY_PREFIX), "{key}");
        assert!(!key.starts_with("e3d_baked_v2_"), "不能撞 mesh id：{key}");
    }

    #[test]
    fn 值表行带_d_字段_旧读侧解引用拿得到() {
        let v = row(r#"{ mins: [0, 0, 0], maxs: [1, 1, 1] }"#);
        let r = value_row(AABB_TABLE, AABB_KEY_PREFIX, &v);
        assert!(field(&r, "d").is_some(), "旧读侧读 .d");
        assert_eq!(record_table(field(&r, "id").expect("有 id")), Some("aabb"));
    }

    #[test]
    fn 同一批值表行去重_且顺序确定() {
        let a = row(r#"{ mins: [0, 0, 0] }"#);
        let b = row(r#"{ mins: [1, 1, 1] }"#);
        let rows = value_table_rows(
            AABB_TABLE,
            AABB_KEY_PREFIX,
            &[a.clone(), b.clone(), a.clone()],
        );
        assert_eq!(rows.len(), 2, "同一个值只出一行");
        let again = value_table_rows(AABB_TABLE, AABB_KEY_PREFIX, &[b.clone(), a.clone()]);
        assert_eq!(rows, again, "顺序不随输入变");
    }

    #[test]
    fn 补值会覆盖同名的旧字段() {
        let sup = Supplements {
            inst_out: Some(row("inst_info:⟨1_1⟩")),
            ..Default::default()
        };
        let fields = vec![("out".to_string(), row("inst_info:⟨9_9⟩"))];
        let out = sup.apply(fields, "inst_relate");
        assert_eq!(out.len(), 1, "同名只留一份");
        assert_eq!(record_key(&out[0].1), Some(&Cbor::Text("1_1".into())));
    }

    #[test]
    fn 补值只给对应的表() {
        let sup = Supplements {
            inst_out: Some(row("inst_info:⟨1_1⟩")),
            ..Default::default()
        };
        let out = sup.apply(Vec::new(), "inst_info");
        assert!(out.is_empty(), "inst_info 不该收到 inst_relate 的补值");
    }

    #[test]
    fn 渲染的对象带_id_且跳过重复的_id_字段() {
        let id = row(r#"{ id: pe:⟨8000_20⟩ }"#);
        let fields = vec![
            ("id".to_string(), row(r#"{ id: pe:⟨9_9⟩ }"#)),
            ("name".to_string(), Cbor::Text("A".into())),
        ];
        let text = render_object(&field(&id, "id").expect("有 id"), &fields);
        assert!(text.starts_with("{ id: pe:"), "{text}");
        assert_eq!(text.matches("id:").count(), 1, "id 只写一次：{text}");
        assert!(text.contains(r#"name: "A""#), "{text}");
    }

    #[test]
    fn 渲染空值写成_none_不写成_null() {
        let id = row("pe:⟨1_1⟩");
        let text = render_object(&id, &[("x".to_string(), row("NONE"))]);
        assert!(text.contains("x: NONE"), "{text}");
    }
}
