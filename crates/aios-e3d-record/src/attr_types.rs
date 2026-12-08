use std::collections::HashMap;
use e3d_attlib::{AttlibData, AttrSemantics, db1_dehash, db1_hash};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttrSemanticType {
    Bool,
    BoolArray,
    Int,
    IntArray,
    Double,
    DoubleArray,
    String,
    StringArray,
    Word,
    WordArray,
    Vec3,
    Element,
    ElementArray,
}

impl AttrSemanticType {
    pub fn from_semantics(sem: AttrSemantics) -> Option<Self> {
        Some(match sem.logical_type {
            1 | 10 | 12 => {
                if sem.is_array() {
                    Self::IntArray
                } else {
                    Self::Int
                }
            }
            2 => {
                if sem.is_array() {
                    Self::DoubleArray
                } else {
                    Self::Double
                }
            }
            3 => {
                if sem.is_array() {
                    Self::BoolArray
                } else {
                    Self::Bool
                }
            }
            4 => {
                if sem.db_type == 1 && sem.is_angle() {
                    Self::Double
                } else {
                    Self::String
                }
            }
            5 => {
                if sem.is_array() {
                    Self::ElementArray
                } else {
                    Self::Element
                }
            }
            6 => {
                if sem.is_array() {
                    Self::WordArray
                } else {
                    Self::Word
                }
            }
            7 | 8 | 9 => {
                if sem.size == 3 {
                    Self::Vec3
                } else {
                    Self::DoubleArray
                }
            }
            11 => Self::StringArray,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bool => "BoolType",
            Self::BoolArray => "BoolArrayType",
            Self::Int => "IntegerType",
            Self::IntArray => "IntArrayType",
            Self::Double => "F32Type",
            Self::DoubleArray => "F32VecType",
            Self::String => "StringType",
            Self::StringArray => "StringArrayType",
            Self::Word => "WordType",
            Self::WordArray => "WordArrayType",
            Self::Vec3 => "Vec3Type",
            Self::Element => "ElementType",
            Self::ElementArray => "RefU64Array",
        }
    }

    pub fn is_reference(self) -> bool {
        matches!(self, Self::Element | Self::ElementArray)
    }
}

/// Look up a system attribute in the dictionary that decoded this project. The E3D
/// hash ignores nonletters; reject them here rather than aliasing e.g. STHOOK1 to STHOOK.
pub fn lookup_attr_semantics(dictionary: &AttlibData, name: &str) -> Option<AttrSemantics> {
    let name = name.trim();
    if name.is_empty() || name.len() > 6 || !name.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    dictionary.attr_semantics(db1_hash(name))
}

pub fn lookup_attr_type(dictionary: &AttlibData, name: &str) -> Option<AttrSemanticType> {
    lookup_attr_semantics(dictionary, name).and_then(AttrSemanticType::from_semantics)
}

pub fn is_reference_attr(dictionary: &AttlibData, name: &str) -> bool {
    lookup_attr_semantics(dictionary, name).is_some_and(|sem| sem.is_reference())
}

pub fn all_attr_types(dictionary: &AttlibData) -> HashMap<String, AttrSemanticType> {
    dictionary.all_attr_semantics().iter().filter_map(|(&hash, &sem)| {
        Some((db1_dehash(hash)?, AttrSemanticType::from_semantics(sem)?))
    }).collect()
}

#[cfg(test)]
pub(crate) fn fixture_dictionary() -> &'static AttlibData {
    static FIXTURE: std::sync::OnceLock<AttlibData> = std::sync::OnceLock::new();
    FIXTURE.get_or_init(|| {
        let pack = e3d_io::SchemaPack::open_version(e3d_io::bundled_schema_root(), "e3d31").unwrap();
        AttlibData::parse_file(pack.attlib().unwrap()).unwrap()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hooks_follow_the_dictionary_the_caller_opened_in_both_orders() {
        let open = |release: &str| {
            let pack = e3d_io::SchemaPack::open_version(e3d_io::bundled_schema_root(), release)
                .expect("fixture schema pack");
            e3d_attlib::AttlibData::parse_file(pack.attlib().unwrap()).unwrap()
        };
        for order in [["e3d210", "e3d31"], ["e3d31", "e3d210"]] {
            let first = open(order[0]);
            let second = open(order[1]);
            for (version, dictionary) in [(order[0], &first), (order[1], &second), (order[0], &first)] {
                for name in ["STHOOK", "ENHOOK"] {
                    assert_eq!(is_reference_attr(dictionary, name), version == "e3d210", "{version}: {name}");
                }
                assert!(!is_reference_attr(dictionary, "STHOOK1"), "do not hash away qualifiers");
            }
        }
    }

    #[test]
    fn attlib_attr_types_covers_core_semantics_and_references() {
        let all = all_attr_types(fixture_dictionary());
        assert!(all.len() > 4_000, "attlib.dat 只解出 {} 条", all.len());

        assert_eq!(lookup_attr_type(fixture_dictionary(), "POS"), Some(AttrSemanticType::Vec3));
        assert_eq!(lookup_attr_type(fixture_dictionary(), " pos "), Some(AttrSemanticType::Vec3));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "ORI"), Some(AttrSemanticType::Vec3));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "HDIR"), Some(AttrSemanticType::Vec3));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "DPOS"), Some(AttrSemanticType::DoubleArray));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "SIF"), Some(AttrSemanticType::DoubleArray));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "DESP"), Some(AttrSemanticType::DoubleArray));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "PARA"), Some(AttrSemanticType::DoubleArray));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "PURP"), Some(AttrSemanticType::Word));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "JUSL"), Some(AttrSemanticType::Word));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "DTYP"), Some(AttrSemanticType::Word));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "BITE"), Some(AttrSemanticType::WordArray));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "ALIGN"), Some(AttrSemanticType::String));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "PXBS"), Some(AttrSemanticType::Double));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "PXTS"), Some(AttrSemanticType::Double));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "CRFA"), Some(AttrSemanticType::ElementArray));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "RAWREF"), Some(AttrSemanticType::ElementArray));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "SPRE"), Some(AttrSemanticType::Element));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "CACHID"), Some(AttrSemanticType::Int));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "CRCY"), Some(AttrSemanticType::Int));
        assert_eq!(lookup_attr_type(fixture_dictionary(), "CPSDAT"), Some(AttrSemanticType::IntArray));
        assert!(all.contains_key("SPAMAP"));

        for name in ["SPRE", "CATR", "OWNER", "DETR", "HREF", "TREF", "CRFA", "RAWREF"] {
            assert!(is_reference_attr(fixture_dictionary(), name), "{name} 应判定为引用属性");
        }
        for name in ["NAME", "DESC", "POS", "PURP", "CACHID"] {
            assert!(!is_reference_attr(fixture_dictionary(), name), "{name} 不应判定为引用属性");
        }
    }

}
