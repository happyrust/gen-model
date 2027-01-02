//! ADR-053 Q4：把 e3d-io 直读出来的元素属性转成生成链消费的 `NamedAttrMap`。
//! **形状与值的权威是 e3d-io 从物理描述符和库记录读出的
//! `DescriptorValue`。** `attr_types` 语义表只是兼容投影提示：对得上时保留生成链
//! 已消费的 `Vec3Type` / `WordType` / 引用变体；对不上时保留文件的完整
//! 自然值并记入 [`DirectAttrs::view_divergence`]，由 E3D TTY 对拍裁决。
//! P0（`docs/plans/direct-mode-model-generation.md`）定下的四类残差，本模块的处置：
//!    （0 → 空串）。这里照做，用 `e3d_attlib::db1_dehash` / `lookup_system_name`——
//! 2. **DB 读损耗键**（TYPEX/UNIPAR 等）：direct 有值、DB 读侧落空串。保留 direct 原值，

use std::collections::BTreeMap;

use aios_core::types::NamedAttrValue;
use aios_core::{NamedAttrMap, RefU64, RefnoEnum};
use e3d_io::record::descriptor::{AttributeExtractionStatus, DescriptorValue, ElementExtraction, ExtractedAttribute};
use e3d_io::refno::RefNo;
use glam::Vec3;

use crate::attr_types::{self, AttrSemanticType};

/// 一次转换的产物：属性表，加上「没能进表的东西」。
#[derive(Debug, Clone, Default)]
pub struct DirectAttrs {
    pub map: NamedAttrMap,
    /// 应用 schema 不认识的键。普通属性仍按 e3d-io 自然值进 `map`；
    /// `:UDA` 由上层的专用 UDA 通道落表。
    pub outside_schema: Vec<String>,
    /// 文件说这个属性是 E3D 的逻辑 `unset`——它与 0 / 空串 / Nulref 都不是一回事。
    /// 不编一个默认值塞进去；DB 行在这些键上放的是什么，由对拍量出来再定。
    pub unset: Vec<String>,
    /// e3d-io 给出了非 `Unset` 值，但当前 `NamedAttrValue` 仍无法表达的形状。
    /// 已解码的标量和数组都能按自然值表达，所以该列表正常应为空。
    pub shape_conflicts: Vec<ShapeConflict>,
    /// schema 声明与文件形状对不上，但**DB 读侧拿同一份声明也读不出来**的键。
    /// 与上面一类分开，因为它们不是同一种风险：两侧同样读不出，就谈不上 direct 读错。
    /// 两种来源：
    /// 两种都按文件原样交出去——direct 是超集，超集无害；抹成空串或只留一个引用，
    pub view_divergence: Vec<ShapeConflict>,
    /// 描述符在场但没解出值，且原因不是「本就没有值」。
    pub undecoded: Vec<Undecoded>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeConflict {
    pub name: String,
    /// 文件里的形状，如 `RealArray[2]`。
    pub found: String,
    /// schema 声明的类型，如 `Vec3Type`。
    pub declared: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undecoded {
    pub name: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirectAttrError {
    /// noun 哈希反不出名字时直接拒绝，物理上无法确定类型身份。
    UnnamedNoun { refno: String, noun_hash: u32, },
}

impl std::fmt::Display for DirectAttrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnnamedNoun { refno, noun_hash } => write!(
                f,
                "元素 {refno} 的 noun 哈希 {noun_hash:#x} 反不出名字，无法确定类型身份"
            ),
        }
    }
}

impl std::error::Error for DirectAttrError {}

/// `ElementExtraction` → `NamedAttrMap`，按 `attr_types` 语义表投影定形，形状冲突时保留物理自然值。
pub fn to_named_attmap(extraction: &ElementExtraction, dictionary: &e3d_attlib::AttlibData) -> Result<DirectAttrs, DirectAttrError> {
    let refno = refu64(extraction.refno);
    let noun = extraction
        .noun_name
        .as_deref()
        .ok_or_else(|| DirectAttrError::UnnamedNoun {
            refno: refno.to_string(),
            noun_hash: extraction.noun_hash,
        })?;

    let mut out = DirectAttrs::default();
    let mut map: BTreeMap<String, NamedAttrValue> = BTreeMap::new();

    // 元素身份三键，与 DB 读侧的特判同序同形。
    map.insert("REFNO".to_string(), NamedAttrValue::RefU64Type(refno));
    map.insert("OWNER".to_string(), NamedAttrValue::RefU64Type(refu64(extraction.owner)));
    map.insert("TYPE".to_string(), NamedAttrValue::StringType(noun.to_string()));

    for attribute in &extraction.attributes {
        convert_one(attribute, dictionary, &|name| attr_types::lookup_attr_type(dictionary, name), &mut map, &mut out);
    }

    out.map = NamedAttrMap { map };
    Ok(out)
}

fn convert_one(
    attribute: &ExtractedAttribute,
    dictionary: &e3d_attlib::AttlibData,
    declared_type: &dyn Fn(&str) -> Option<AttrSemanticType>,
    map: &mut BTreeMap<String, NamedAttrValue>,
    out: &mut DirectAttrs,
) {
    let name = attribute.name.as_str();
    // 身份三键由上面写死，描述符里再来一份就以上面为准（同一事实两处来源，取权威那处）。
    if matches!(name, "REFNO" | "OWNER" | "TYPE" | "SESNO") {
        return;
    }

    let Some(value) = attribute.value.as_ref() else {
        if let Some(reason) = undecoded_reason(&attribute.status) {
            out.undecoded.push(Undecoded { name: name.to_string(), reason, });
        }
        return;
    };

    if matches!(value, DescriptorValue::Unset) {
        out.unset.push(name.to_string());
        return;
    }

    let declared = attribute
        .semantics
        .and_then(AttrSemanticType::from_semantics)
        .or_else(|| declared_type(name));

    let Some(declared) = declared else {
        if !name.starts_with(':')
            && let Some(natural) = natural(value)
        {
            map.insert(name.to_string(), natural);
        }
        out.outside_schema.push(name.to_string());
        return;
    };

    // 目录几何可以在数字位置上放一条公式，公式压过槽位（`BLTP.Bdiameter` 槽里是
    if attribute.status == AttributeExtractionStatus::DecodedExplicit
        && let DescriptorValue::Text(text) = value
    {
        map.insert(name.to_string(), NamedAttrValue::StringType(normalize_text(text)));
        return;
    }

    let semantics = attribute
        .semantics
        .or_else(|| attr_types::lookup_attr_semantics(dictionary, name));

    if declared == AttrSemanticType::String
        && semantics.is_some_and(|s| s.is_word_like() && !s.is_angle())
        && let DescriptorValue::Int(i) = value
    {
        map.insert(
            name.to_string(),
            NamedAttrValue::StringType(word_text(*i as u32, None)),
        );
        return;
    }

    if let Some(named) = coerce(value, declared) {
        map.insert(name.to_string(), named);
        return;
    }

    let conflict = ShapeConflict {
        name: name.to_string(),
        found: shape_of(value),
        declared: declared.as_str().to_string(),
    };

    // 空引用、全零字：文件在说「这里什么都没有」。DB 行上它们是空串或干脆没这个键，
    if is_nothing(value) {
        out.unset.push(name.to_string());
        return;
    }

    // e3d-io 的物理描述符与库记录是读侧权威；应用 schema 只是兼容投影提示。
    // 投影失败时保留文件里的完整自然值，把分歧交给 TTY 对拍，不截断数组、
    if let Some(natural) = natural(value) {
        map.insert(name.to_string(), natural);
        out.view_divergence.push(conflict);
        return;
    }

    out.shape_conflicts.push(conflict);
}

/// 文件在说「这里什么都没有」。
fn is_nothing(value: &DescriptorValue) -> bool {
    use DescriptorValue as D;
    match value {
        D::Unset => true,
        D::RefNo(r) => is_null_ref(r),
        D::RefNoArray(v) => v.iter().all(is_null_ref),
        D::RawWords(v) => v.iter().all(|w| *w == 0),
        D::WordArray(v) => v.iter().all(|w| *w == 0),
        D::IntArray(v) => v.is_empty(),
        D::RealArray(v) => v.is_empty(),
        D::Text(s) => normalize_text(s).is_empty(),
        _ => false,
    }
}

/// 空引用（`0/0`）：槽位没写过，不是「指向 0 号元素」。
fn is_null_ref(refno: &RefNo) -> bool { refno.word0 == 0 && refno.word1 == 0 }

/// 文件自己的形状，不问 schema——给 UDA 用（schema 表里没有 UDA，它们只能按文件形状走）。
pub fn natural_value(value: &DescriptorValue) -> Option<NamedAttrValue> { natural(value) }

/// 文件自己的形状，不问 schema。UDA 与 schema 投影失败都走这里。
fn natural(value: &DescriptorValue) -> Option<NamedAttrValue> {
    use DescriptorValue as D;
    Some(match value {
        D::Bool(b) => NamedAttrValue::BoolType(*b),
        D::Int(i) => NamedAttrValue::IntegerType(*i),
        D::Real(f) => NamedAttrValue::F32Type(*f as f32),
        D::Text(s) => NamedAttrValue::StringType(normalize_text(s)),
        D::RefNo(r) => NamedAttrValue::RefU64Type(refu64(*r)),
        D::Word { raw, text } => NamedAttrValue::WordType(word_text(*raw, text.as_deref())),
        D::IntArray(v) => NamedAttrValue::IntArrayType(v.clone()),
        D::RawWords(v) => NamedAttrValue::IntArrayType(v.iter().map(|w| *w as i32).collect()),
        D::WordArray(v) => NamedAttrValue::IntArrayType(v.iter().map(|w| *w as i32).collect()),
        D::RealArray(v) => NamedAttrValue::F32VecType(v.iter().map(|x| *x as f32).collect()),
        D::BoolArray(v) => NamedAttrValue::BoolArrayType(v.clone()),
        D::TextList(v) => NamedAttrValue::StringArrayType(text_list(v)),
        D::RefNoArray(v) => {
            NamedAttrValue::RefU64Array(v.iter().map(|r| RefnoEnum::from(refu64(*r))).collect())
        }
        D::Unset => return None,
    })
}

/// 串列表（类型 19，e3d-io `TextList`）→ 字符串数组：逐项走与 `Text` 同一条归一化。
fn text_list(items: &[String]) -> Vec<String> { items.iter().map(|s| normalize_text(s)).collect() }

/// 没有值时，哪些状态算「本就没有值」，哪些算「该有却没解出来」。
pub fn undecoded_reason(status: &AttributeExtractionStatus) -> Option<String> {
    match status {
        AttributeExtractionStatus::NonImplicit | AttributeExtractionStatus::DefaultRequired => None,
        other => Some(format!("{other:?}")),
    }
}

fn coerce(value: &DescriptorValue, declared: AttrSemanticType) -> Option<NamedAttrValue> {
    use AttrSemanticType as T;
    use DescriptorValue as D;

    Some(match (declared, value) {
        (T::Int, D::Int(i)) => NamedAttrValue::IntegerType(*i),
        (T::Int, D::Bool(b)) => NamedAttrValue::IntegerType(*b as i32),
        (T::Int, D::Word { raw, .. }) => NamedAttrValue::IntegerType(*raw as i32),
        (T::Bool, D::Bool(b)) => NamedAttrValue::BoolType(*b),
        (T::Bool, D::Int(i)) => NamedAttrValue::BoolType(*i != 0),
        (T::Double, D::Real(f)) => NamedAttrValue::F32Type(*f as f32),
        (T::Double, D::Int(i)) => NamedAttrValue::F32Type(*i as f32),
        (T::String, D::Text(s)) => NamedAttrValue::StringType(normalize_text(s)),
        (T::String, D::Word { raw, text }) => {
            NamedAttrValue::StringType(word_text(*raw, text.as_deref()))
        }
        (T::Element, D::Text(s)) => NamedAttrValue::ElementType(normalize_text(s)),

        // 词属性：文件存哈希，生成链看字符串。0 是「未设」，反哈希不出来的留原样数字，
        (T::Word, D::Word { raw, text }) => {
            NamedAttrValue::WordType(word_text(*raw, text.as_deref()))
        }
        (T::Word, D::Int(i)) => NamedAttrValue::WordType(word_text(*i as u32, None)),
        (T::Word, D::Text(s)) => NamedAttrValue::WordType(normalize_text(s)),
        (T::Vec3, D::RealArray(v)) if v.len() == 3 => {
            NamedAttrValue::Vec3Type(Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32))
        }
        (T::DoubleArray, D::RealArray(v)) => {
            NamedAttrValue::F32VecType(v.iter().map(|x| *x as f32).collect())
        }
        (T::DoubleArray, D::IntArray(v)) => {
            NamedAttrValue::F32VecType(v.iter().map(|x| *x as f32).collect())
        }
        (T::IntArray, D::IntArray(v)) => NamedAttrValue::IntArrayType(v.clone()),
        (T::IntArray, D::RawWords(v)) => {
            NamedAttrValue::IntArrayType(v.iter().map(|w| *w as i32).collect())
        }
        (T::IntArray, D::WordArray(v)) => {
            NamedAttrValue::IntArrayType(v.iter().map(|w| *w as i32).collect())
        }
        (T::BoolArray, D::BoolArray(v)) => NamedAttrValue::BoolArrayType(v.clone()),
        (T::StringArray | T::WordArray, D::WordArray(v)) => {
            NamedAttrValue::StringArrayType(v.iter().map(|w| word_text(*w, None)).collect())
        }
        (T::StringArray | T::WordArray, D::IntArray(v)) => {
            NamedAttrValue::StringArrayType(v.iter().map(|w| word_text(*w as u32, None)).collect())
        }
        (T::StringArray, D::TextList(v)) => NamedAttrValue::StringArrayType(text_list(v)),
        (T::Element, D::RefNo(r)) => NamedAttrValue::RefU64Type(refu64(*r)),
        (T::ElementArray, D::RefNoArray(v)) if !v.iter().all(is_null_ref) => {
            NamedAttrValue::RefU64Array(v.iter().map(|r| RefnoEnum::from(refu64(*r))).collect())
        }
        _ => return None,
    })
}

/// 词哈希 → 词字符串。
/// Canonical persisted text of an E3D WORD, including zero and unknown codes.
pub fn word_text(raw: u32, decoded: Option<&str>) -> String {
    if let Some(text) = decoded {
        return normalize_text(text);
    }
    if raw == 0 {
        return String::new();
    }
    if let Some(name) = e3d_attlib::db1_dehash(raw) {
        return name;
    }
    if let Some(name) = e3d_attlib::lookup_system_name(raw) {
        return name.to_string();
    }
    raw.to_string()
}

/// 未设字段的零/遗留字节被 stringify 后，是一串没有任何可见 ASCII 的字符。
pub fn normalize_text(text: &str) -> String {
    let trimmed = text.trim_matches(|c: char| c == '\0' || c.is_whitespace());
    if trimmed.bytes().any(|b| (0x21..=0x7e).contains(&b)) {
        trimmed.to_string()
    } else {
        String::new()
    }
}

fn refu64(refno: RefNo) -> RefU64 { RefU64::from_two_nums(refno.word0, refno.word1) }

fn shape_of(value: &DescriptorValue) -> String {
    use DescriptorValue as D;
    match value {
        D::Unset => "Unset".to_string(),
        D::Bool(_) => "Bool".to_string(),
        D::Int(_) => "Int".to_string(),
        D::Real(_) => "Real".to_string(),
        D::Text(_) => "Text".to_string(),
        D::RefNo(_) => "RefNo".to_string(),
        D::Word { .. } => "Word".to_string(),
        D::IntArray(v) => format!("IntArray[{}]", v.len()),
        D::RealArray(v) => format!("RealArray[{}]", v.len()),
        D::RefNoArray(v) => format!("RefNoArray[{}]", v.len()),
        D::WordArray(v) => format!("WordArray[{}]", v.len()),
        D::BoolArray(v) => format!("BoolArray[{}]", v.len()),
        D::TextList(v) => format!("TextList[{}]", v.len()),
        D::RawWords(v) => format!("RawWords[{}]", v.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use e3d_io::record::template::{EncodedLocation, StorageDescriptor, StorageLayout};

    fn decoded(name: &str, value: DescriptorValue) -> ExtractedAttribute {
        ExtractedAttribute {
            hash: 0,
            name: name.to_string(),
            storage_type_code: 0,
            semantic_type_code: None,
            semantic_size: None,
            semantics: None,
            layout: StorageLayout::Compact,
            storage: StorageDescriptor { storage_words: 0, location: EncodedLocation { raw: 0 }, flags: 0, },
            status: AttributeExtractionStatus::Decoded,
            value: Some(value),
        }
    }

    fn convert(attribute: ExtractedAttribute, declared: AttrSemanticType) -> (BTreeMap<String, NamedAttrValue>, DirectAttrs) {
        let declared_type = move |_: &str| Some(declared);
        let mut map = BTreeMap::new();
        let mut out = DirectAttrs::default();
        convert_one(&attribute, attr_types::fixture_dictionary(), &declared_type, &mut map, &mut out);
        (map, out)
    }

    #[test]
    fn a_word_of_zero_is_the_empty_string_not_the_name_of_zero() {
        assert_eq!(word_text(0, None), "");
        assert_eq!(word_text(0, Some("")), "");
    }

    #[test]
    fn a_word_hash_reads_back_as_its_name() {
        let hash = e3d_attlib::db1_hash("TUBE");
        assert_eq!(word_text(hash, None), "TUBE");
    }

    #[test]
    fn a_word_that_dehashes_to_nothing_keeps_its_number() {
        assert_eq!(word_text(1, None), "1");
    }

    #[test]
    fn a_string_of_invisible_bytes_is_empty() {
        assert_eq!(normalize_text("\0"), "");
        assert_eq!(normalize_text("\0\t\u{1}"), "");
        assert_eq!(normalize_text("  BEND \0"), "BEND");
        assert_eq!(normalize_text("A B"), "A B");
    }

    #[test]
    fn a_refno_keeps_both_words_in_order() {
        let refno = refu64(RefNo::new(24_384, 18_447));
        assert_eq!(refno.get_0(), 24_384);
        assert_eq!(refno.get_1(), 18_447);
        assert_eq!(refno.to_string(), "24384_18447");
    }

    /// **形状对不上时返回 `None` 是这个模块的立场。** 一个只有两个数的 `RealArray`
    #[test]
    fn a_short_real_array_is_not_a_vec3() {
        let short = DescriptorValue::RealArray(vec![1.0, 2.0]);
        assert!(coerce(&short, AttrSemanticType::Vec3).is_none());
        let full = DescriptorValue::RealArray(vec![1.0, 2.0, 3.0]);
        assert_eq!(
            coerce(&full, AttrSemanticType::Vec3),
            Some(NamedAttrValue::Vec3Type(Vec3::new(1.0, 2.0, 3.0)))
        );
    }

    #[test]
    fn decoded_physical_value_wins_when_the_projection_schema_disagrees() {
        let (map, out) = convert(decoded("MAXMIN", DescriptorValue::RealArray(vec![45.0, 35.0])), AttrSemanticType::Double);
        assert_eq!(map.get("MAXMIN"), Some(&NamedAttrValue::F32VecType(vec![45.0, 35.0])));
        assert!(out.shape_conflicts.is_empty());
        assert_eq!(out.view_divergence.len(), 1);
    }

    #[test]
    fn a_reference_array_with_one_live_slot_keeps_array_under_scalar_schema() {
        let value = DescriptorValue::RefNoArray(vec![RefNo::new(0, 0), RefNo::new(7_333, 2_048), RefNo::new(0, 0)]);
        assert!(coerce(&value, AttrSemanticType::Element).is_none());
        let (map, out) = convert(decoded("SCALAR_REF", value), AttrSemanticType::Element);
        assert_eq!(
            map.get("SCALAR_REF"),
            Some(&NamedAttrValue::RefU64Array(vec![
                RefnoEnum::from(refu64(RefNo::new(0, 0))),
                RefnoEnum::from(refu64(RefNo::new(7_333, 2_048))),
                RefnoEnum::from(refu64(RefNo::new(0, 0))),
            ]))
        );
        assert!(out.shape_conflicts.is_empty());
        assert_eq!(out.view_divergence.len(), 1);
        assert_eq!(out.view_divergence[0].found, "RefNoArray[3]");
        assert_eq!(out.view_divergence[0].declared, "ElementType");
    }

    #[test]
    fn a_reference_array_with_no_live_slot_is_unset_not_a_zero_reference() {
        let value = DescriptorValue::RefNoArray(vec![RefNo::new(0, 0), RefNo::new(0, 0)]);
        let (map, out) = convert(decoded("SCALAR_REF", value), AttrSemanticType::Element);
        assert!(map.is_empty());
        assert_eq!(out.unset, vec!["SCALAR_REF".to_string()]);
        assert!(out.shape_conflicts.is_empty());
        assert!(out.view_divergence.is_empty());
    }

    /// 交自然数组、记一笔视图分歧——DB 读侧拿这份标量声明本来也读不出数组。
    #[test]
    fn a_reference_array_the_scalar_declaration_cannot_hold_is_handed_over_whole() {
        let value = DescriptorValue::RefNoArray(vec![RefNo::new(7_333, 1), RefNo::new(7_333, 2)]);
        assert!(coerce(&value, AttrSemanticType::Element).is_none());
        let (map, out) = convert(decoded("SCALAR_REF", value), AttrSemanticType::Element);
        assert_eq!(
            map.get("SCALAR_REF"),
            Some(&NamedAttrValue::RefU64Array(vec![
                RefnoEnum::from(refu64(RefNo::new(7_333, 1))),
                RefnoEnum::from(refu64(RefNo::new(7_333, 2))),
            ]))
        );
        assert!(out.shape_conflicts.is_empty());
        assert_eq!(out.view_divergence.len(), 1);
        assert_eq!(out.view_divergence[0].found, "RefNoArray[2]");
        assert_eq!(out.view_divergence[0].declared, "ElementType");
    }

    #[test]
    fn crfa_and_physical_attributes_round_trip_through_to_named_attmap() {
        let empty_crfa = extraction_for(
            RefNo::new(7_333, 10),
            RefNo::new(7_333, 1),
            "HROD",
            vec![decoded(
                "CRFA",
                DescriptorValue::RefNoArray(vec![RefNo::new(0, 0), RefNo::new(0, 0)]),
            )],
        );
        let converted_empty = to_named_attmap(&empty_crfa, attr_types::fixture_dictionary()).expect("empty CRFA converts");
        assert!(!converted_empty.map.map.contains_key("CRFA"));
        assert_eq!(converted_empty.unset, vec!["CRFA".to_string()]);
        assert!(converted_empty.view_divergence.is_empty());

        let populated = extraction_for(
            RefNo::new(7_333, 11),
            RefNo::new(7_333, 1),
            "HROD",
            vec![
                decoded(
                    "CRFA",
                    DescriptorValue::RefNoArray(vec![RefNo::new(0, 0), RefNo::new(7_333, 9)]),
                ),
                decoded("CRCY", DescriptorValue::Int(0)),
                decoded("CACHID", DescriptorValue::Int(1)),
            ],
        );
        let converted = to_named_attmap(&populated, attr_types::fixture_dictionary()).expect("HROD converts");
        assert_eq!(
            converted.map.get_val("CRFA"),
            Some(&NamedAttrValue::RefU64Array(vec![
                RefnoEnum::from(refu64(RefNo::new(0, 0))),
                RefnoEnum::from(refu64(RefNo::new(7_333, 9))),
            ]))
        );
        assert_eq!(converted.map.get_val("CRCY"), Some(&NamedAttrValue::IntegerType(0)));
        assert_eq!(converted.map.get_val("CACHID"), Some(&NamedAttrValue::IntegerType(1)));
        assert!(converted.view_divergence.is_empty());
        assert!(converted.outside_schema.is_empty());

        let null_scalar_rawref = extraction_for(
            RefNo::new(7_333, 12),
            RefNo::new(7_333, 1),
            "MANU",
            vec![decoded("RAWREF", DescriptorValue::RefNo(RefNo::new(0, 0)))],
        );
        let converted_null_scalar =
            to_named_attmap(&null_scalar_rawref, attr_types::fixture_dictionary()).expect("null scalar RAWREF converts");
        assert!(!converted_null_scalar.map.map.contains_key("RAWREF"));
        assert_eq!(converted_null_scalar.unset, vec!["RAWREF".to_string()]);
        assert!(converted_null_scalar.view_divergence.is_empty());

        let live_scalar_rawref = extraction_for(
            RefNo::new(7_333, 13),
            RefNo::new(7_333, 1),
            "MANU",
            vec![decoded("RAWREF", DescriptorValue::RefNo(RefNo::new(100, 1)))],
        );
        let converted_live_scalar =
            to_named_attmap(&live_scalar_rawref, attr_types::fixture_dictionary()).expect("live scalar RAWREF converts");
        assert_eq!(
            converted_live_scalar.map.get_val("RAWREF"),
            Some(&NamedAttrValue::RefU64Type(refu64(RefNo::new(100, 1))))
        );
        assert!(converted_live_scalar.unset.is_empty());
        assert_eq!(converted_live_scalar.view_divergence.len(), 1);
        assert_eq!(converted_live_scalar.view_divergence[0].found, "RefNo");
        assert_eq!(converted_live_scalar.view_divergence[0].declared, "RefU64Array");
    }

    #[test]
    fn a_word_declaration_over_raw_words_is_a_view_divergence_not_a_conflict() {
        let value = DescriptorValue::RawWords(vec![0x0102_0304, 0x0506_0708]);
        let (map, out) = convert(decoded("TYPEX", value), AttrSemanticType::Word);
        assert_eq!(
            map.get("TYPEX"),
            Some(&NamedAttrValue::IntArrayType(vec![0x0102_0304_u32 as i32, 0x0506_0708_u32 as i32,]))
        );
        assert!(out.shape_conflicts.is_empty());
        assert_eq!(out.view_divergence.len(), 1);
        assert_eq!(out.view_divergence[0].found, "RawWords[2]");
        assert_eq!(out.view_divergence[0].declared, "WordType");
    }

    #[test]
    fn an_array_declaration_still_keeps_every_slot() {
        let value = DescriptorValue::RefNoArray(vec![RefNo::new(0, 0), RefNo::new(7_333, 9)]);
        assert_eq!(
            coerce(&value, AttrSemanticType::ElementArray),
            Some(NamedAttrValue::RefU64Array(vec![
                RefnoEnum::from(refu64(RefNo::new(0, 0))),
                RefnoEnum::from(refu64(RefNo::new(7_333, 9))),
            ]))
        );
    }

    #[test]
    fn an_integer_under_a_word_schema_is_dehashed() {
        let hash = e3d_attlib::db1_hash("FLOW");
        assert_eq!(
            coerce(&DescriptorValue::Int(hash as i32), AttrSemanticType::Word),
            Some(NamedAttrValue::WordType("FLOW".to_string()))
        );
    }

    fn extraction_for(
        refno: RefNo,
        owner: RefNo,
        noun: &str,
        attributes: Vec<ExtractedAttribute>,
    ) -> ElementExtraction {
        let noun_hash = e3d_attlib::db1_hash(noun);
        let template = e3d_io::record::template::NounTemplate::new(noun_hash);
        let parsed = e3d_io::record::element::ParsedElement {
            impl_len_words: 11,
            refno,
            noun_hash,
            owner,
            prefix_offset: 0,
            implicit_data: Vec::new(),
            members: Vec::new(),
            explicit_attributes: Vec::new(),
            record_end: 0,
            total_size: 0,
            text_format: e3d_io::record::text::TextFormat::Utf8,
        };
        let attlib = e3d_attlib::AttlibData {
            attributes: Vec::new(),
            atgtix_entries: Vec::new(),
            name_map: Default::default(),
            noun_attr_map: Default::default(),
            noun_attr_entries: Vec::new(),
            attr_defs: Vec::new(),
            attr_def_map: Default::default(),
            attr_semantics: Default::default(),
            catalogue_value_lists: Vec::new(),
        };
        let mut extraction = e3d_io::engine::extract_parsed_element_with_descriptors(
            refno,
            &parsed,
            &attlib,
            &template,
        )
        .expect("extract synthetic element");
        extraction.attributes = attributes;
        extraction
    }

    #[test]
    fn zero_attribute_descriptor_noun_such_as_taba_converts_cleanly() {
        let extraction = extraction_for(RefNo::new(15_198, 3), RefNo::new(15_198, 1), "TABA", Vec::new());
        let converted = to_named_attmap(&extraction, attr_types::fixture_dictionary()).expect("zero-attr TABA should convert");
        assert_eq!(converted.map.get_type_str(), "TABA");
        assert_eq!(converted.map.get_refno(), Some(RefnoEnum::from(RefU64::from_two_nums(15_198, 3))));
        assert!(converted.shape_conflicts.is_empty());
    }

    #[test]
    fn e3d210_noun_with_known_and_unknown_attributes_converts_without_noun_table() {
        let extraction = extraction_for(
            RefNo::new(9001, 10),
            RefNo::new(9001, 1),
            "AUXFN",
            vec![
                decoded("POS", DescriptorValue::RealArray(vec![1.0, 2.0, 3.0])),
                decoded("NAME", DescriptorValue::Text("/AUXFN1".to_string())),
                decoded("ZMYUNKN", DescriptorValue::Int(42)),
            ],
        );
        let converted = to_named_attmap(&extraction, attr_types::fixture_dictionary()).expect("E3D 2.1 AUXFN should convert");
        assert_eq!(converted.map.get_vec3("POS"), Some(Vec3::new(1.0, 2.0, 3.0)));
        assert_eq!(converted.map.get_str("NAME"), Some("/AUXFN1"));
        assert_eq!(converted.map.get_val("ZMYUNKN"), Some(&NamedAttrValue::IntegerType(42)));
        assert_eq!(converted.outside_schema, vec!["ZMYUNKN".to_string()]);
    }

    #[test]
    fn semantic_categories_convert_faithfully_against_attlib() {
        let mut align_attr = decoded("ALIGN", DescriptorValue::Int(e3d_attlib::db1_hash("VERT") as i32));
        align_attr.semantics = attr_types::lookup_attr_semantics(attr_types::fixture_dictionary(), "ALIGN");
        let align_fallback_attr = decoded("ALIGN", DescriptorValue::Int(e3d_attlib::db1_hash("HORI") as i32));

        let extraction = extraction_for(
            RefNo::new(8001, 20),
            RefNo::new(8001, 1),
            "PIPE",
            vec![
                decoded("POS", DescriptorValue::RealArray(vec![1.0, 2.0, 3.0])),
                decoded("ORI", DescriptorValue::RealArray(vec![0.0, 90.0, 0.0])),
                decoded("HDIR", DescriptorValue::RealArray(vec![0.0, 0.0, 1.0])),
                decoded("SIF", DescriptorValue::RealArray(vec![1.0, 1.5, 2.0])),
                decoded("DPOS", DescriptorValue::RealArray(vec![10.0, 20.0])),
                decoded("ODFLT", DescriptorValue::RealArray(vec![1.0; 9])),
                decoded("PURP", DescriptorValue::Int(e3d_attlib::db1_hash("PIPE") as i32)),
                decoded("JUSL", DescriptorValue::Int(e3d_attlib::db1_hash("CENT") as i32)),
                decoded("DTYP", DescriptorValue::Word { raw: 0, text: Some("FLAN".to_string()) }),
                align_attr,
                decoded("PXBS", DescriptorValue::Real(11.5)),
                decoded("CACHID", DescriptorValue::Int(7)),
                decoded("CRCY", DescriptorValue::Int(2)),
                decoded("CRFA", DescriptorValue::RefNoArray(vec![RefNo::new(8001, 30)])),
            ],
        );
        let converted = to_named_attmap(&extraction, attr_types::fixture_dictionary()).expect("semantic categories should convert");
        assert_eq!(converted.map.get_vec3("POS"), Some(Vec3::new(1.0, 2.0, 3.0)));
        assert_eq!(converted.map.get_vec3("ORI"), Some(Vec3::new(0.0, 90.0, 0.0)));
        assert_eq!(converted.map.get_vec3("HDIR"), Some(Vec3::new(0.0, 0.0, 1.0)));
        assert_eq!(converted.map.get_val("SIF"), Some(&NamedAttrValue::F32VecType(vec![1.0, 1.5, 2.0])));
        assert_eq!(converted.map.get_val("DPOS"), Some(&NamedAttrValue::F32VecType(vec![10.0, 20.0])));
        assert_eq!(converted.map.get_val("ODFLT"), Some(&NamedAttrValue::F32VecType(vec![1.0; 9])));
        assert_eq!(converted.map.get_val("PURP"), Some(&NamedAttrValue::WordType("PIPE".to_string())));
        assert_eq!(converted.map.get_val("JUSL"), Some(&NamedAttrValue::WordType("CENT".to_string())));
        assert_eq!(converted.map.get_val("DTYP"), Some(&NamedAttrValue::WordType("FLAN".to_string())));
        assert_eq!(converted.map.get_str("ALIGN"), Some("VERT"));
        assert_eq!(converted.map.get_val("PXBS"), Some(&NamedAttrValue::F32Type(11.5)));
        assert_eq!(converted.map.get_val("CACHID"), Some(&NamedAttrValue::IntegerType(7)));
        assert_eq!(converted.map.get_val("CRCY"), Some(&NamedAttrValue::IntegerType(2)));
        assert_eq!(
            converted.map.get_val("CRFA"),
            Some(&NamedAttrValue::RefU64Array(vec![RefnoEnum::from(refu64(RefNo::new(8001, 30)))]))
        );
        assert!(converted.shape_conflicts.is_empty());
        assert!(converted.outside_schema.is_empty());
        assert_eq!(converted.view_divergence.len(), 1);
        assert_eq!(converted.view_divergence[0].name, "ODFLT");
        assert_eq!(converted.view_divergence[0].found, "RealArray[9]");
        assert_eq!(converted.view_divergence[0].declared, "Vec3Type");

        let fallback_ext = extraction_for(
            RefNo::new(8001, 21),
            RefNo::new(8001, 1),
            "PIPE",
            vec![align_fallback_attr, decoded("BDIA", DescriptorValue::Int(42))],
        );
        let converted_fallback = to_named_attmap(&fallback_ext, attr_types::fixture_dictionary()).expect("ALIGN fallback and BDIA should convert");
        assert_eq!(converted_fallback.map.get_str("ALIGN"), Some("HORI"));
        assert_eq!(converted_fallback.map.get_val("BDIA"), Some(&NamedAttrValue::IntegerType(42)));
        assert_eq!(converted_fallback.view_divergence.len(), 1);
        assert_eq!(converted_fallback.view_divergence[0].name, "BDIA");
        assert_eq!(converted_fallback.view_divergence[0].found, "Int");
        assert_eq!(converted_fallback.view_divergence[0].declared, "StringType");
    }
}
