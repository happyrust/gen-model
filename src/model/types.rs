use aios_core::pdms_types::TOTAL_NEG_NOUN_NAMES;
use anyhow::Context;
use e3d_io::refno::RefNo;
use e3d_model::elmodl::GeometryId;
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

/// 任务持有的目录证据，按根记录实际输入。空 map 表示该根没有目录依赖；
/// 缺少整条记录则没有证明，不能拿请求的版本代替。
#[derive(Clone, Debug, Default)]
pub(crate) struct CatalogueEvidence {
    by_root: std::collections::BTreeMap<String, std::collections::BTreeMap<u32, u32>>,
}

impl CatalogueEvidence {
    pub(crate) fn record(&mut self, root: String, target: &ModelTarget) {
        let mut versions = std::collections::BTreeMap::new();
        for (db, session) in target.catalogue_sessions() {
            versions.entry(db).and_modify(|v: &mut u32| *v = (*v).min(session)).or_insert(session);
        }
        self.by_root.insert(root, versions);
    }

    pub(crate) fn extend(&mut self, other: Self) {
        self.by_root.extend(other.by_root);
    }

    pub(crate) fn contains(&self, root: &str) -> bool {
        self.by_root.contains_key(root)
    }

    pub(crate) fn observations<'a>(
        &self,
        generated: impl IntoIterator<Item = &'a str>,
    ) -> Option<std::collections::BTreeMap<u32, u32>> {
        let mut versions = std::collections::BTreeMap::new();
        for key in generated {
            for (&db, &session) in self.by_root.get(key)? {
                versions.entry(db).and_modify(|v: &mut u32| *v = (*v).min(session)).or_insert(session);
            }
        }
        Some(versions)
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

pub fn parse_refno(value: &str) -> anyhow::Result<RefNo> {
    let normalized = value.trim().trim_start_matches('=').replace('_', "/");
    let (word0, word1) = normalized
        .split_once('/')
        .with_context(|| format!("invalid refno {value}"))?;
    Ok(RefNo::new(word0.parse()?, word1.parse()?))
}

pub(crate) fn geometry_source_refno(id: &GeometryId) -> anyhow::Result<RefNo> {
    match id {
        GeometryId::Element { refno } => parse_refno(refno),
        GeometryId::ImpliedTube {
            container_refno, ..
        } => parse_refno(container_refno),
    }
}

/// 一轮粗网格落盘的账。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Lod1Bake {
    /// 新写（含盘上内容不符而重写的）。
    pub written: usize,
    /// 盘上已有、逐位相同。
    pub reused: usize,
    /// 盘上有 `.none` 标记（此前求过、省不够），这次没求。
    pub known_skipped: usize,
    /// 这次求了、没省够（或 L0 本来就小、粗网格空）——不落盘，留 `.none` 标记。
    pub skipped: usize,
    /// L0 里要粗网格的件在粗精度快照里找不到（粗容差下 CSG 失败 / 被丢 / 变成了标准图元）。
    pub unmatched: usize,
    /// 求值或写盘失败。
    pub failed: usize,
}

impl Lod1Bake {
    pub fn absorb(&mut self, other: Lod1Bake) {
        self.written += other.written;
        self.reused += other.reused;
        self.known_skipped += other.known_skipped;
        self.skipped += other.skipped;
        self.unmatched += other.unmatched;
        self.failed += other.failed;
    }

    /// 这一轮有没有值得在 info 级点名的事（稳态下全是 reused / known_skipped，只配 debug）。
    pub fn is_noteworthy(&self) -> bool { self.written + self.skipped + self.unmatched + self.failed > 0 }
}

impl std::fmt::Display for Lod1Bake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "written={} reused={} known_skipped={} skipped={} unmatched={} failed={}",
            self.written,
            self.reused,
            self.known_skipped,
            self.skipped,
            self.unmatched,
            self.failed
        )
    }
}
