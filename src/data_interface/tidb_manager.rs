use aios_core::accel_tree::acceleration_tree::AccelerationTree;
use aios_core::cache::refno::*;
use aios_core::options::DbOption;
use aios_core::parsed_data::geo_params_data::CateGeoParam::*;
use aios_core::parsed_data::geo_params_data::PdmsGeoParam::*;
use aios_core::parsed_data::{CateAxisParam, CateGeomsInfo};
use aios_core::pdms_data::{GmParam, PlinParam, ScomInfo};
use aios_core::pdms_types::*;
use aios_core::prim_geo::spine::{Spine3D, SpineCurveType};
use aios_core::types::AttrVal::*;
use aios_core::{AttrMap, RefU64Vec};
use aios_core::{CataContext, SUL_DB, rs_surreal};

use crate::consts::*;
use crate::defines::*;
use aios_core::pe::SPdmsElement;
use bevy_transform::prelude::Transform;
use dashmap::mapref::one::Ref;
use futures::StreamExt;
use glam::Vec3;
use std::boxed::Box;
use std::collections::BTreeMap;
use std::collections::{HashMap, VecDeque};
use std::default::Default;
use std::fmt::{Debug, Formatter};
use std::sync::Arc;

#[derive(Clone)]
pub struct AiosDBManager {
    // `project_map`（每个项目一个 MySQL 连接池）2026-09-07 随 `feature = "sql"` 退役。
    pub projects: Vec<String>,

    pub needed_parse_files: Option<Vec<String>>,

    pub project_path: String, //整个项目的路径

    pub db_option: DbOption,

    /// 监控目录清单 + 文件名→全路径 + 文件头缓存（启动快照；摄入侧读 [`Self::watch_dirs`]）。
    pub watcher: Arc<crate::data_interface::db_file_registry::DbFileRegistry>,

    // `mqtt_client` 2026-11-23 随 feature `mqtt`（sync_publisher / mqtt_service）退役。

    ///所有元素的tree
    pub rtree: Option<AccelerationTree>,

    /// 增量控制面运行时宿主。
    pub increment: Arc<crate::data_interface::increment_host::IncrementHost>,
}

/// Implements the `Debug` trait for `AiosDBManager`.
impl Debug for AiosDBManager {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "db manager project is {}", &self.project_path)
    }
}
