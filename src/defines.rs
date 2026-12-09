use aios_core::AttrMap;
use aios_core::RefU64Vec;
use aios_core::cache::mgr::{BytesTrait, CacheMgr};
use aios_core::pdms_data::*;
use aios_core::pdms_types::*;
use serde::{Deserialize, Serialize};
use std::ops::{Deref, DerefMut};
use std::sync::LazyLock;

pub static PDMS_ATT_MAP_CACHE: LazyLock<CacheMgr<NamedAttrMap>> =
    LazyLock::new(|| CacheMgr::new("ATTR_MAP_CACHE", false));
pub static PDMS_ANCESTOR_CACHE: LazyLock<CacheMgr<RefU64Vec>> =
    LazyLock::new(|| CacheMgr::new("ANCESTOR_CACHE", false));
pub static CACHED_PLIN_MAP: LazyLock<CacheMgr<RString>> =
    LazyLock::new(|| CacheMgr::new("PLIN_CACHE", false));
pub static CACHED_SCOM_INFO_MAP: LazyLock<CacheMgr<ScomInfo>> =
    LazyLock::new(|| CacheMgr::new("SCOM_INFO_CACHE", true));

#[derive(Serialize, Deserialize, Clone, Default, Eq, Hash, PartialEq)]
pub struct RString(pub String);

impl Deref for RString {
    type Target = String;

    fn deref(&self) -> &Self::Target { &self.0 }
}

impl DerefMut for RString {
    fn deref_mut(&mut self) -> &mut Self::Target { &mut self.0 }
}

impl AsRef<str> for RString {
    fn as_ref(&self) -> &str { self.0.as_ref() }
}

impl BytesTrait for RString {}

impl From<String> for RString {
    fn from(value: String) -> Self { Self(value) }
}

// impl Into<sled::IVec> for RString {
//     fn into(self) -> sled::IVec {
//         bincode::serialize(&self).unwrap().into()
//     fn into(self) -> sled::IVec {
//         bincode::serialize(self).unwrap().into()
//     fn from(d: sled::IVec) -> Self {
