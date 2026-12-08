use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use e3d_attlib::{AttrDict, AttrSemantics, db1_dehash};

const TEMPLATE_DIR_ENV: &str = "AIOS_E3D_TEMPLATE_DIR";
const SCHEMA_ROOT_ENV: &str = "AIOS_E3D_SCHEMA_ROOT";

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

static ATTR_SEMANTICS: OnceLock<HashMap<String, AttrSemantics>> = OnceLock::new();
static ATTR_TYPES: OnceLock<HashMap<String, AttrSemanticType>> = OnceLock::new();

fn resolve_attlib_path() -> PathBuf {
    let template_dir = std::env::var_os(TEMPLATE_DIR_ENV);
    let schema_root = std::env::var_os(SCHEMA_ROOT_ENV);
    let exe_path = std::env::current_exe().ok();
    resolve_attlib_path_from(
        template_dir.as_deref(),
        schema_root.as_deref(),
        exe_path.as_deref(),
        &e3d_io::bundled_schema_root(),
    )
    .unwrap_or_else(|attempted| {
        let probed = attempted
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        panic!("failed to locate attlib.dat; probed: {probed}");
    })
}

fn resolve_attlib_path_from(
    template_dir: Option<&OsStr>,
    schema_root: Option<&OsStr>,
    exe_path: Option<&Path>,
    bundled_root: &Path,
) -> Result<PathBuf, Vec<PathBuf>> {
    let mut attempted = Vec::new();
    let mut check = |candidate: PathBuf| -> Option<PathBuf> {
        if candidate.is_file() {
            Some(candidate)
        } else {
            attempted.push(candidate);
            None
        }
    };

    if let Some(dir) = template_dir.filter(|v| !v.is_empty()) {
        let dir = PathBuf::from(dir);
        if let Some(hit) = check(dir.join("attlib.dat")) {
            return Ok(hit);
        }
        if let Some(sibling) = dir.parent().map(|parent| parent.join("binaries").join("attlib.dat"))
            && let Some(hit) = check(sibling)
        {
            return Ok(hit);
        }
    }

    let mut roots = Vec::new();
    if let Some(root) = schema_root.filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(root));
    }
    if let Some(bin_dir) = exe_path.and_then(|exe| exe.parent()) {
        roots.push(bin_dir.join("schema"));
        if let Some(site_dir) = bin_dir.parent() {
            roots.push(site_dir.join("schema"));
        }
    }
    roots.push(bundled_root.to_path_buf());

    for root in &roots {
        for candidate in [
            root.join("binaries").join("attlib.dat"),
            root.join("attlib.dat"),
            attlib_in_version(root, "e3d31"),
            attlib_in_version(root, "e3d210"),
        ] {
            if let Some(hit) = check(candidate) {
                return Ok(hit);
            }
        }
    }

    Err(attempted)
}

fn attlib_in_version(root: &Path, version: &str) -> PathBuf {
    root.join(version).join("binaries").join("attlib.dat")
}

fn lookup_in_map<T: Copy>(map: &'static HashMap<String, T>, name: &str) -> Option<T> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.bytes().all(|b| !b.is_ascii_lowercase()) {
        map.get(trimmed).copied()
    } else {
        map.get(&trimmed.to_ascii_uppercase()).copied()
    }
}

pub fn all_attr_semantics() -> &'static HashMap<String, AttrSemantics> {
    ATTR_SEMANTICS.get_or_init(|| {
        let path = resolve_attlib_path();
        let dict = AttrDict::parse_file(&path)
            .unwrap_or_else(|err| panic!("failed to load attlib.dat from {}: {err}", path.display()));
        dict.all_semantics()
            .into_iter()
            .filter_map(|(hash, sem)| db1_dehash(hash).map(|name| (name, sem)))
            .collect()
    })
}

pub fn lookup_attr_semantics(name: &str) -> Option<AttrSemantics> {
    lookup_in_map(all_attr_semantics(), name)
}

pub fn all_attr_types() -> &'static HashMap<String, AttrSemanticType> {
    ATTR_TYPES.get_or_init(|| {
        all_attr_semantics()
            .iter()
            .filter_map(|(name, sem)| {
                AttrSemanticType::from_semantics(*sem).map(|ty| (name.clone(), ty))
            })
            .collect()
    })
}

pub fn lookup_attr_type(name: &str) -> Option<AttrSemanticType> {
    lookup_in_map(all_attr_types(), name)
}

pub fn is_reference_attr(name: &str) -> bool {
    lookup_attr_type(name).is_some_and(AttrSemanticType::is_reference)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attlib_attr_types_covers_core_semantics_and_references() {
        let all = all_attr_types();
        assert!(all.len() > 4_000, "attlib.dat 只解出 {} 条", all.len());

        assert_eq!(lookup_attr_type("POS"), Some(AttrSemanticType::Vec3));
        assert_eq!(lookup_attr_type(" pos "), Some(AttrSemanticType::Vec3));
        assert_eq!(lookup_attr_type("ORI"), Some(AttrSemanticType::Vec3));
        assert_eq!(lookup_attr_type("HDIR"), Some(AttrSemanticType::Vec3));
        assert_eq!(lookup_attr_type("DPOS"), Some(AttrSemanticType::DoubleArray));
        assert_eq!(lookup_attr_type("SIF"), Some(AttrSemanticType::DoubleArray));
        assert_eq!(lookup_attr_type("DESP"), Some(AttrSemanticType::DoubleArray));
        assert_eq!(lookup_attr_type("PARA"), Some(AttrSemanticType::DoubleArray));
        assert_eq!(lookup_attr_type("PURP"), Some(AttrSemanticType::Word));
        assert_eq!(lookup_attr_type("JUSL"), Some(AttrSemanticType::Word));
        assert_eq!(lookup_attr_type("DTYP"), Some(AttrSemanticType::Word));
        assert_eq!(lookup_attr_type("BITE"), Some(AttrSemanticType::WordArray));
        assert_eq!(lookup_attr_type("ALIGN"), Some(AttrSemanticType::String));
        assert_eq!(lookup_attr_type("PXBS"), Some(AttrSemanticType::Double));
        assert_eq!(lookup_attr_type("PXTS"), Some(AttrSemanticType::Double));
        assert_eq!(lookup_attr_type("CRFA"), Some(AttrSemanticType::ElementArray));
        assert_eq!(lookup_attr_type("RAWREF"), Some(AttrSemanticType::ElementArray));
        assert_eq!(lookup_attr_type("SPRE"), Some(AttrSemanticType::Element));
        assert_eq!(lookup_attr_type("CACHID"), Some(AttrSemanticType::Int));
        assert_eq!(lookup_attr_type("CRCY"), Some(AttrSemanticType::Int));
        assert_eq!(lookup_attr_type("CPSDAT"), Some(AttrSemanticType::IntArray));
        assert!(all.contains_key("SPAMAP"));

        for name in ["SPRE", "CATR", "OWNER", "DETR", "HREF", "TREF", "CRFA", "RAWREF"] {
            assert!(is_reference_attr(name), "{name} 应判定为引用属性");
        }
        for name in ["NAME", "DESC", "POS", "PURP", "CACHID"] {
            assert!(!is_reference_attr(name), "{name} 不应判定为引用属性");
        }
    }

    #[test]
    fn resolve_attlib_path_supports_site_parent_and_single_version_root() {
        let base = std::env::temp_dir().join(format!("aios-e3d-record-attlib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let site_attlib = base.join("site").join("schema").join("binaries").join("attlib.dat");
        std::fs::create_dir_all(site_attlib.parent().unwrap()).unwrap();
        std::fs::write(&site_attlib, b"test").unwrap();

        let exe = base.join("site").join("bin").join("app.exe");
        let empty = base.join("empty");
        let found_site = resolve_attlib_path_from(None, None, Some(&exe), &empty).unwrap();
        assert_eq!(found_site, site_attlib);

        let single_root = base.join("single");
        let single_attlib = single_root.join("binaries").join("attlib.dat");
        std::fs::create_dir_all(single_attlib.parent().unwrap()).unwrap();
        std::fs::write(&single_attlib, b"test").unwrap();
        let found_single = resolve_attlib_path_from(
            None,
            Some(single_root.as_os_str()),
            Some(&exe),
            &empty,
        )
        .unwrap();
        assert_eq!(found_single, single_attlib);

        let err = resolve_attlib_path_from(None, Some(empty.as_os_str()), None, &empty).unwrap_err();
        assert!(err.iter().any(|p| p == &empty.join("binaries").join("attlib.dat")));
        assert!(err.iter().any(|p| p == &empty.join("e3d31").join("binaries").join("attlib.dat")));

        let _ = std::fs::remove_dir_all(&base);
    }
}
