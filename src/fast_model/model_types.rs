use aios_core::pdms_types::TOTAL_NEG_NOUN_NAMES;
use glam::DMat4;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Grid,
    DraftingAid,
    Terrain,
    Node,
    Centreline,
}

impl LineKind {
    pub const ALL: [Self; 5] = [
        Self::Grid,
        Self::DraftingAid,
        Self::Terrain,
        Self::Node,
        Self::Centreline,
    ];

    pub fn from_noun(noun: &str) -> Self {
        match noun.trim().to_ascii_uppercase().as_str() {
            "REFGLN" | "REFGAR" => Self::Grid,
            "AIDLIN" | "AIDCIR" | "AIDARC" => Self::DraftingAid,
            "TRNCUR" => Self::Terrain,
            "SNOD" | "RNODE" | "CNODE" => Self::Node,
            _ => Self::Centreline,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::DraftingAid => "drafting_aid",
            Self::Terrain => "terrain",
            Self::Node => "node",
            Self::Centreline => "centreline",
        }
    }

    pub const fn code(self) -> u8 {
        match self {
            Self::Grid => 0,
            Self::DraftingAid => 1,
            Self::Terrain => 2,
            Self::Node => 3,
            Self::Centreline => 4,
        }
    }

    pub const fn from_code(code: u8) -> Option<Self> {
        match code {
            0 => Some(Self::Grid),
            1 => Some(Self::DraftingAid),
            2 => Some(Self::Terrain),
            3 => Some(Self::Node),
            4 => Some(Self::Centreline),
            _ => None,
        }
    }

    pub fn from_str_name(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "grid" => Some(Self::Grid),
            "drafting_aid" => Some(Self::DraftingAid),
            "terrain" => Some(Self::Terrain),
            "node" => Some(Self::Node),
            "centreline" => Some(Self::Centreline),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistMedium {
    RocksDb,
    Mem,
}

impl PersistMedium {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RocksDb => "rocksdb",
            Self::Mem => "mem",
        }
    }

    pub fn is_durable(self) -> bool {
        matches!(self, Self::RocksDb)
    }
}

pub fn is_negative_noun(noun: &str) -> bool {
    TOTAL_NEG_NOUN_NAMES
        .iter()
        .any(|name| name.eq_ignore_ascii_case(noun.trim()))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFileTarget {
    pub dbnum: u32,
    pub db_type: String,
    pub file: String,
    pub session: u32,
    pub digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelTarget {
    pub project: String,
    pub design: ModelFileTarget,
    pub catalogue: Vec<ModelFileTarget>,
    pub template_attlib_digest: String,
    pub generator_fingerprint: String,
    pub tessellation_profile: String,
}

impl ModelFileTarget {
    pub fn session_tracked(&self) -> bool {
        self.session != 0
    }
}

impl ModelTarget {
    pub fn catalogue_sessions(&self) -> impl Iterator<Item = (u32, u32)> + '_ {
        self.catalogue
            .iter()
            .filter(|file| file.session_tracked())
            .map(|file| (file.dbnum, file.session))
    }
}

pub(crate) fn f32_value(value: f32) -> Value {
    json!(value.to_string().parse::<f64>().unwrap_or(value as f64))
}

pub(crate) fn f32_values<const N: usize>(values: [f32; N]) -> Value {
    Value::Array(values.into_iter().map(f32_value).collect())
}

pub(crate) fn persisted_transform(matrix: DMat4) -> bevy_transform::components::Transform {
    let (scale, rotation, translation) = matrix.to_scale_rotation_translation();
    bevy_transform::components::Transform {
        translation: translation.as_vec3(),
        rotation: rotation.as_quat(),
        scale: scale.as_vec3(),
    }
}

pub(crate) fn transform_value(matrix: DMat4) -> Value {
    let transform = persisted_transform(matrix);
    json!({
        "translation": f32_values(transform.translation.to_array()),
        "rotation": f32_values(transform.rotation.to_array()),
        "scale": f32_values(transform.scale.to_array())
    })
}
