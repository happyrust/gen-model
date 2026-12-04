//! 规则校验数据就绪度自检（GitHub #513 M3-1，`GET /api/v1/rule-check/readiness-audit`）。
//!
//! 将空间树状态、双水位（`applied_sesno` / `model_sesno`）与 `dbnum_write_state`、
//! 隐式管身缺库分支、网格目录可用性、区域命名后缀命中率、房间语义与关键 UDA 覆盖率
//! 收敛为四态结论（`passed` / `degraded` / `uncheckable` / `failed`），让前端与运维在
//! 跑全量规则前就看见「为什么跑不全 / 哪些引擎被降级」，不再静默返回空数组。

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use aios_core::room::room::GLOBAL_AABB_TREE;
use aios_core::{RefU64, SUL_DB};
use chrono::Utc;
use parry3d::bounding_volume::Aabb;
use parry3d::math::Point;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::data_interface::dbnum_state::DbnumState;
use crate::data_interface::write_state::{self, STATUS_WRITING};
use crate::fast_model::spatial_query::ElementAttributes;
use crate::fast_model::spatial_state::{self, SpatialTreeState};
use crate::fast_model::spatial_tube_index;

use super::{ScopeNamingConfig, WORLD_EXTENT, load_scope_naming_config_with_warning, room};

/// 命名与 UDA 抽样上限：避免超大项目单次预检扫完整棵树导致 HTTP 超时。
const AUDIT_SAMPLE_LIMIT: usize = 2_000;
/// 网格目录文件探测上限：只确认资产存在与数量级，不把磁盘目录遍历拖成慢查询。
const MESH_FILE_SCAN_CAP: usize = 1_000;

/// 规则校验数据就绪四态结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStatus {
    /// 前置数据完整，可执行全量规则校验。
    Passed,
    /// 可执行校验，但存在部分覆盖缺失或滞后（如水位落后、缺网格、部分命名/UDA 未命中）。
    Degraded,
    /// 关键前置条件缺失（如空间树未就绪、存在写库中的 dbnum、无已注册设计库），不建议直接评判。
    Uncheckable,
    /// 探针执行失败或水位不变量损坏（如 `model_sesno > applied_sesno`）。
    Failed,
}

impl ReadinessStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Degraded => "degraded",
            Self::Uncheckable => "uncheckable",
            Self::Failed => "failed",
        }
    }

    pub fn worst(self, other: Self) -> Self {
        if other > self { other } else { self }
    }
}

/// 单个 `dbnum` 的双水位与写入状态快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DbnumWatermarkSnapshot {
    pub dbnum: u32,
    pub owner_project: String,
    pub db_type: String,
    pub initialized: bool,
    pub applied_sesno: i32,
    pub model_sesno: i32,
    pub file_latest_sesno: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_status: Option<String>,
}

impl DbnumWatermarkSnapshot {
    pub fn is_design_db(&self) -> bool {
        self.db_type.is_empty() || self.db_type.eq_ignore_ascii_case("DESI")
    }

    pub fn is_writing(&self) -> bool {
        self.write_status.as_deref() == Some(STATUS_WRITING)
    }

    pub fn has_invalid_watermark(&self) -> bool {
        self.model_sesno > self.applied_sesno
    }

    pub fn has_model_debt(&self) -> bool {
        self.is_design_db() && self.initialized && self.applied_sesno > self.model_sesno
    }
}

/// 单项就绪检查结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadinessCheckItem {
    pub category: String,
    pub code: String,
    pub status: ReadinessStatus,
    pub summary: String,
    pub affected_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

/// 区域命名配置命中统计。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamingAuditInput {
    pub sampled_elements: usize,
    pub unique_sites: usize,
    pub unique_zones: usize,
    pub instrument_site_matches: usize,
    pub instrument_tubing_zone_matches: usize,
    pub instrument_device_zone_matches: usize,
    pub electrical_site_matches: usize,
    pub small_box_zone_matches: usize,
    pub scope_config_warning: Option<String>,
}

/// 关键 UDA / 属性覆盖抽样统计。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UdaAuditInput {
    pub sampled_elements: usize,
    pub firezone_present: usize,
    pub yksx_present: usize,
    pub insu_present: usize,
    pub temp_or_press_present: usize,
}

/// 纯领域判定输入（供单测直接构造，无需连真实库或文件系统）。
#[derive(Debug, Clone)]
pub struct ReadinessInput {
    pub spatial_tree_state: SpatialTreeState,
    pub spatial_tree_entry_count: usize,
    pub dbnums: Vec<DbnumWatermarkSnapshot>,
    pub tube_branch_count: usize,
    pub tube_missing_db_count: usize,
    pub mesh_dir_exists: bool,
    pub mesh_file_count: usize,
    pub mesh_scan_capped: bool,
    pub naming: NamingAuditInput,
    pub udas: UdaAuditInput,
    pub room_count: usize,
    pub room_warnings: Vec<String>,
    pub direct_tree_available: bool,
    /// `true` 表示当前处于 `StoreMode::Mem`（`DataFace::ReadThrough`），不维护持久 `dbnum_watermark`。
    pub read_through: bool,
    pub probe_errors: Vec<String>,
}

/// `GET /api/v1/rule-check/readiness-audit` 响应体。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadinessAuditReport {
    pub status: ReadinessStatus,
    pub checked_at: String,
    pub spatial_tree_state: String,
    pub spatial_tree_entry_count: usize,
    pub watermarks: Vec<DbnumWatermarkSnapshot>,
    pub engine_readiness: BTreeMap<String, ReadinessStatus>,
    pub checks: Vec<ReadinessCheckItem>,
    pub warnings: Vec<String>,
}

/// 纯函数：由采集快照计算整体与分引擎就绪四态结论（默认不放行在途写库）。
pub fn evaluate_readiness(input: &ReadinessInput) -> ReadinessAuditReport {
    evaluate_readiness_with_options(input, false)
}

/// 纯函数：支持 `allow_while_writing` 时将写入中的水位阻断降级为 `Degraded` 而非 `Uncheckable`。
pub fn evaluate_readiness_with_options(
    input: &ReadinessInput,
    allow_while_writing: bool,
) -> ReadinessAuditReport {
    let mut checks = Vec::new();
    let mut warnings = Vec::new();

    // 1. 探针自身错误（Failed）
    if !input.probe_errors.is_empty() {
        for err in &input.probe_errors {
            warnings.push(err.clone());
        }
        checks.push(ReadinessCheckItem {
            category: "probe".to_string(),
            code: "probe_error".to_string(),
            status: ReadinessStatus::Failed,
            summary: format!("{} 项就绪探针执行失败", input.probe_errors.len()),
            affected_count: input.probe_errors.len(),
            remediation: Some("检查 SurrealDB 连接与服务日志后重试就绪自检".to_string()),
            details: Some(json!({ "errors": input.probe_errors })),
        });
    }

    // 2. 空间树状态（与 SpatialTreeState::is_ready() 消费门禁严格对齐，DegradedReuse 为 Uncheckable）
    let spatial_check_status = match input.spatial_tree_state {
        SpatialTreeState::Ready => ReadinessStatus::Passed,
        SpatialTreeState::ReadyEmpty => ReadinessStatus::Degraded,
        SpatialTreeState::Uninitialized
        | SpatialTreeState::Loading
        | SpatialTreeState::ReplayRequired
        | SpatialTreeState::Rebuilding
        | SpatialTreeState::DegradedReuse
        | SpatialTreeState::DegradedBlocked => ReadinessStatus::Uncheckable,
    };
    checks.push(ReadinessCheckItem {
        category: "spatial_tree".to_string(),
        code: "spatial_tree_state".to_string(),
        status: spatial_check_status,
        summary: format!(
            "空间树状态 {}，当前条目数 {}",
            input.spatial_tree_state.as_str(),
            input.spatial_tree_entry_count
        ),
        affected_count: if spatial_check_status == ReadinessStatus::Passed {
            0
        } else {
            1
        },
        remediation: match spatial_check_status {
            ReadinessStatus::Passed => None,
            ReadinessStatus::Degraded => {
                Some("若刚初始化项目或处于降级复用，确认模型生成完成并刷新空间树".to_string())
            }
            _ => Some("等待空间树装载/重建完成后再执行规则校验".to_string()),
        },
        details: Some(json!({
            "state": input.spatial_tree_state.as_str(),
            "entry_count": input.spatial_tree_entry_count,
        })),
    });

    // 3. 直读属性树可用性
    let direct_tree_status = if input.direct_tree_available {
        ReadinessStatus::Passed
    } else {
        ReadinessStatus::Uncheckable
    };
    checks.push(ReadinessCheckItem {
        category: "direct_tree".to_string(),
        code: "direct_tree_provider".to_string(),
        status: direct_tree_status,
        summary: if input.direct_tree_available {
            "E3D 直读属性面可用".to_string()
        } else {
            "E3D 直读属性面不可用，无法解析 SITE/ZONE 范围、隔热层与 UDA".to_string()
        },
        affected_count: usize::from(!input.direct_tree_available),
        remediation: if input.direct_tree_available {
            None
        } else {
            Some("确认项目 DB 文件路径与 MDB 配置正确".to_string())
        },
        details: None,
    });

    // 4. dbnum 双水位与 write_state 门禁（仅对 DESI 设计库判定未初始化与模型欠账，忽略 CATA/DICT/SYST）
    let invalid_watermarks: Vec<u32> = input
        .dbnums
        .iter()
        .filter(|w| w.has_invalid_watermark())
        .map(|w| w.dbnum)
        .collect();
    let writing_dbnums: Vec<u32> = input
        .dbnums
        .iter()
        .filter(|w| w.is_writing())
        .map(|w| w.dbnum)
        .collect();
    let uninitialized_dbnums: Vec<u32> = input
        .dbnums
        .iter()
        .filter(|w| w.is_design_db() && !w.initialized)
        .map(|w| w.dbnum)
        .collect();
    let debt_dbnums: Vec<u32> = input
        .dbnums
        .iter()
        .filter(|w| w.has_model_debt())
        .map(|w| w.dbnum)
        .collect();

    if !writing_dbnums.is_empty() && allow_while_writing {
        warnings.push(format!(
            "allow_while_writing=true 已放行在途写库（writing_dbnums={:?}），结果标记为 degraded",
            writing_dbnums
        ));
    }

    let watermark_status = if !invalid_watermarks.is_empty() {
        ReadinessStatus::Failed
    } else if input.dbnums.is_empty() {
        if input.read_through {
            ReadinessStatus::Degraded
        } else {
            ReadinessStatus::Uncheckable
        }
    } else if !writing_dbnums.is_empty() {
        if allow_while_writing {
            ReadinessStatus::Degraded
        } else {
            ReadinessStatus::Uncheckable
        }
    } else if !uninitialized_dbnums.is_empty() || !debt_dbnums.is_empty() {
        ReadinessStatus::Degraded
    } else {
        ReadinessStatus::Passed
    };
    let watermark_summary = if !invalid_watermarks.is_empty() {
        format!(
            "发现 {} 个 dbnum 水位异常（model_sesno > applied_sesno）",
            invalid_watermarks.len()
        )
    } else if input.dbnums.is_empty() {
        if input.read_through {
            "当前为只读直通/内存模式（read-through），无持久 dbnum 水位行".to_string()
        } else {
            "未发现已注册的 dbnum 水位行".to_string()
        }
    } else if !writing_dbnums.is_empty() {
        format!(
            "有 {} 个 dbnum 正处于写入中（dbnum_write_state = writing）",
            writing_dbnums.len()
        )
    } else if !debt_dbnums.is_empty() || !uninitialized_dbnums.is_empty() {
        format!(
            "共 {} 个 dbnum，其中 {} 个设计库模型水位落后、{} 个设计库未初始化",
            input.dbnums.len(),
            debt_dbnums.len(),
            uninitialized_dbnums.len()
        )
    } else {
        format!("{} 个 dbnum 双水位对齐且无在途写库", input.dbnums.len())
    };
    checks.push(ReadinessCheckItem {
        category: "watermarks".to_string(),
        code: "dbnum_watermarks_and_write_state".to_string(),
        status: watermark_status,
        summary: watermark_summary,
        affected_count: invalid_watermarks.len()
            + writing_dbnums.len()
            + uninitialized_dbnums.len()
            + debt_dbnums.len(),
        remediation: match watermark_status {
            ReadinessStatus::Passed => None,
            ReadinessStatus::Degraded => {
                Some("等待增量模型生成追平 model_sesno 后再做正式验收".to_string())
            }
            ReadinessStatus::Uncheckable => {
                Some("等待在途写库完成（status != writing）或先初始化项目 dbnum".to_string())
            }
            ReadinessStatus::Failed => {
                Some("先修复 dbnum_watermark 水位不变量（model_sesno 不可大于 applied_sesno）".to_string())
            }
        },
        details: Some(json!({
            "total_dbnums": input.dbnums.len(),
            "writing_dbnums": writing_dbnums,
            "invalid_watermarks": invalid_watermarks,
            "debt_dbnums": debt_dbnums,
            "uninitialized_dbnums": uninitialized_dbnums,
        })),
    });

    // 5. BRAN 隐式管身缺库分支
    let bran_status = if input.tube_branch_count == 0 {
        ReadinessStatus::Degraded
    } else if input.tube_missing_db_count > 0 {
        ReadinessStatus::Degraded
    } else {
        ReadinessStatus::Passed
    };
    checks.push(ReadinessCheckItem {
        category: "bran_topology".to_string(),
        code: "missing_db_branches".to_string(),
        status: bran_status,
        summary: if input.tube_branch_count == 0 {
            "隐式管身索引为空，BRAN 拓扑规则无待检支管".to_string()
        } else if input.tube_missing_db_count > 0 {
            format!(
                "共 {} 根隐式管身 BRAN，其中 {} 根所属 DB 不在当前 MDB/注册表",
                input.tube_branch_count, input.tube_missing_db_count
            )
        } else {
            format!("{} 根隐式管身 BRAN 均已匹配到已注册 DB", input.tube_branch_count)
        },
        affected_count: input.tube_missing_db_count,
        remediation: if input.tube_missing_db_count > 0 {
            Some("补齐缺失的 E3D DB 文件到当前 MDB 路由表后重跑 BRAN 校验".to_string())
        } else {
            None
        },
        details: Some(json!({
            "tube_branch_count": input.tube_branch_count,
            "missing_db_count": input.tube_missing_db_count,
        })),
    });

    // 6. 网格目录与精算就绪度
    let mesh_status = if !input.mesh_dir_exists || input.mesh_file_count == 0 {
        ReadinessStatus::Degraded
    } else {
        ReadinessStatus::Passed
    };
    checks.push(ReadinessCheckItem {
        category: "meshes".to_string(),
        code: "precise_mesh_assets".to_string(),
        status: mesh_status,
        summary: if !input.mesh_dir_exists {
            "网格目录不存在，precise=1 将退回 AABB 盒距口径".to_string()
        } else if input.mesh_file_count == 0 {
            "网格目录内未发现 .mesh 文件，precise=1 将退回 AABB 盒距口径".to_string()
        } else if input.mesh_scan_capped {
            format!("网格目录可用，检测到至少 {} 个 .mesh 文件", input.mesh_file_count)
        } else {
            format!("网格目录可用，检测到 {} 个 .mesh 文件", input.mesh_file_count)
        },
        affected_count: usize::from(!input.mesh_dir_exists || input.mesh_file_count == 0),
        remediation: if mesh_status != ReadinessStatus::Passed {
            Some("确认 PLANT_MESH_DIR 或模型生成网格输出目录已挂载并生成 .mesh 文件".to_string())
        } else {
            None
        },
        details: Some(json!({
            "mesh_dir_exists": input.mesh_dir_exists,
            "mesh_file_count": input.mesh_file_count,
            "scan_capped": input.mesh_scan_capped,
        })),
    });

    // 7. 区域命名后缀命中检查
    if let Some(warn) = &input.naming.scope_config_warning {
        warnings.push(warn.clone());
    }
    let mut unmatched_naming_buckets = Vec::new();
    if input.naming.sampled_elements > 0 {
        if input.naming.instrument_site_matches == 0 {
            unmatched_naming_buckets.push("instrument_site_keywords");
        }
        if input.naming.instrument_tubing_zone_matches == 0 {
            unmatched_naming_buckets.push("instrument_tubing_zone_keywords");
        }
        if input.naming.electrical_site_matches == 0 {
            unmatched_naming_buckets.push("electrical_site_keywords");
        }
    }
    let naming_status = if input.naming.scope_config_warning.is_some()
        || !unmatched_naming_buckets.is_empty()
    {
        ReadinessStatus::Degraded
    } else {
        ReadinessStatus::Passed
    };
    checks.push(ReadinessCheckItem {
        category: "naming".to_string(),
        code: "unmatched_naming_suffixes".to_string(),
        status: naming_status,
        summary: if input.naming.sampled_elements == 0 {
            "无抽样元素，跳过区域命名关键字统计".to_string()
        } else if unmatched_naming_buckets.is_empty() && input.naming.scope_config_warning.is_none()
        {
            format!(
                "抽样 {} 个元素（{} 个 SITE / {} 个 ZONE），关键专业命名规则均有命中",
                input.naming.sampled_elements,
                input.naming.unique_sites,
                input.naming.unique_zones
            )
        } else {
            format!(
                "抽样 {} 个元素，{} 组专业命名关键字零命中：{}",
                input.naming.sampled_elements,
                unmatched_naming_buckets.len(),
                unmatched_naming_buckets.join(", ")
            )
        },
        affected_count: unmatched_naming_buckets.len(),
        remediation: if naming_status != ReadinessStatus::Passed {
            Some("核对 rule_check.toml 的 [scope_naming] 关键字与本项目 SITE/ZONE 命名规范".to_string())
        } else {
            None
        },
        details: Some(json!({
            "sampled_elements": input.naming.sampled_elements,
            "unique_sites": input.naming.unique_sites,
            "unique_zones": input.naming.unique_zones,
            "instrument_site_matches": input.naming.instrument_site_matches,
            "instrument_tubing_zone_matches": input.naming.instrument_tubing_zone_matches,
            "instrument_device_zone_matches": input.naming.instrument_device_zone_matches,
            "electrical_site_matches": input.naming.electrical_site_matches,
            "small_box_zone_matches": input.naming.small_box_zone_matches,
            "unmatched_buckets": unmatched_naming_buckets,
        })),
    });

    // 8. 房间语义与关键 UDA
    for warn in &input.room_warnings {
        warnings.push(warn.clone());
    }
    let room_status = if input.room_count == 0 || !input.room_warnings.is_empty() {
        ReadinessStatus::Degraded
    } else {
        ReadinessStatus::Passed
    };
    checks.push(ReadinessCheckItem {
        category: "rooms".to_string(),
        code: "room_semantics".to_string(),
        status: room_status,
        summary: if input.room_count == 0 {
            "未加载到房间块，房间语义规则结果将为空".to_string()
        } else if !input.room_warnings.is_empty() {
            format!(
                "加载到 {} 个房间块，伴随 {} 条房间语义告警",
                input.room_count,
                input.room_warnings.len()
            )
        } else {
            format!("加载到 {} 个房间块，无告警", input.room_count)
        },
        affected_count: if input.room_count == 0 {
            1
        } else {
            input.room_warnings.len()
        },
        remediation: if room_status != ReadinessStatus::Passed {
            Some("先执行房间归属重建（POST /api/v1/rooms/rebuild）或排查房间块面板告警".to_string())
        } else {
            None
        },
        details: Some(json!({
            "room_count": input.room_count,
            "room_warnings": input.room_warnings,
        })),
    });

    let mut missing_udas = Vec::new();
    if input.udas.sampled_elements > 0 {
        if input.udas.firezone_present == 0 {
            missing_udas.push(":Firezone");
        }
        if input.udas.yksx_present == 0 {
            missing_udas.push(":YKSX/YKSX");
        }
        if input.udas.insu_present == 0 {
            missing_udas.push("INSU");
        }
    }
    let uda_status = if !missing_udas.is_empty() {
        ReadinessStatus::Degraded
    } else {
        ReadinessStatus::Passed
    };
    checks.push(ReadinessCheckItem {
        category: "udas".to_string(),
        code: "missing_udas".to_string(),
        status: uda_status,
        summary: if input.udas.sampled_elements == 0 {
            "无抽样元素，跳过 UDA 覆盖检查".to_string()
        } else if missing_udas.is_empty() {
            format!("抽样 {} 个元素，核心 UDA 均有数据", input.udas.sampled_elements)
        } else {
            format!(
                "抽样 {} 个元素，未发现以下关键属性/UDA：{}",
                input.udas.sampled_elements,
                missing_udas.join(", ")
            )
        },
        affected_count: missing_udas.len(),
        remediation: if !missing_udas.is_empty() {
            Some("核对项目属性字典及 UDA 导出（火灾分区、取压根阀、保温属性）".to_string())
        } else {
            None
        },
        details: Some(json!({
            "sampled_elements": input.udas.sampled_elements,
            "firezone_present": input.udas.firezone_present,
            "yksx_present": input.udas.yksx_present,
            "insu_present": input.udas.insu_present,
            "temp_or_press_present": input.udas.temp_or_press_present,
            "missing_udas": missing_udas,
        })),
    });

    // 分引擎就绪度聚合
    let mut engine_readiness = BTreeMap::new();
    let probe_status = if input.probe_errors.is_empty() {
        ReadinessStatus::Passed
    } else {
        ReadinessStatus::Failed
    };
    let spatial_engine = probe_status
        .worst(spatial_check_status)
        .worst(direct_tree_status)
        .worst(watermark_status)
        .worst(mesh_status);
    let bran_engine = probe_status
        .worst(direct_tree_status)
        .worst(watermark_status)
        .worst(bran_status);
    let rooms_engine = probe_status
        .worst(spatial_check_status)
        .worst(direct_tree_status)
        .worst(watermark_status)
        .worst(room_status);
    let attrs_engine = probe_status
        .worst(spatial_check_status)
        .worst(direct_tree_status)
        .worst(watermark_status)
        .worst(naming_status)
        .worst(uda_status);

    engine_readiness.insert("spatial".to_string(), spatial_engine);
    engine_readiness.insert("bran".to_string(), bran_engine);
    engine_readiness.insert("rooms".to_string(), rooms_engine);
    engine_readiness.insert("attrs".to_string(), attrs_engine);

    let overall = checks
        .iter()
        .fold(ReadinessStatus::Passed, |acc, item| acc.worst(item.status));

    ReadinessAuditReport {
        status: overall,
        checked_at: Utc::now().to_rfc3339(),
        spatial_tree_state: input.spatial_tree_state.as_str().to_string(),
        spatial_tree_entry_count: input.spatial_tree_entry_count,
        watermarks: input.dbnums.clone(),
        engine_readiness,
        checks,
        warnings,
    }
}

/// 读取全部已注册 `dbnum` 的双水位并与 `dbnum_write_state` 对齐拼装快照。
pub async fn snapshot_dbnum_watermarks() -> anyhow::Result<Vec<DbnumWatermarkSnapshot>> {
    let (states, write_states) = tokio::try_join!(
        DbnumState::list_registered(),
        write_state::load_all(),
    )?;
    let write_map: BTreeMap<u32, String> = write_states
        .into_iter()
        .map(|ws| (ws.dbnum, ws.status))
        .collect();
    let mut rows: Vec<DbnumWatermarkSnapshot> = states
        .into_iter()
        .map(|s| DbnumWatermarkSnapshot {
            dbnum: s.dbnum,
            owner_project: s.owner_project,
            db_type: s.db_type,
            initialized: s.initialized,
            applied_sesno: s.applied_sesno,
            model_sesno: s.model_sesno,
            file_latest_sesno: s.file_latest_sesno,
            write_status: write_map.get(&s.dbnum).cloned(),
        })
        .collect();
    rows.sort_by_key(|r| r.dbnum);
    Ok(rows)
}

fn contains_any_keyword(text: &str, keywords: &[String]) -> bool {
    let upper = text.to_ascii_uppercase();
    keywords.iter().any(|kw| {
        let trimmed = kw.trim();
        !trimmed.is_empty() && upper.contains(&trimmed.to_ascii_uppercase())
    })
}

fn stride_sample_refnos(all: Vec<RefU64>, limit: usize) -> Vec<RefU64> {
    if all.len() <= limit || limit == 0 {
        return all;
    }
    let total = all.len();
    (0..limit).map(|i| all[(i * total) / limit]).collect()
}

fn scan_mesh_dir(dir: &Path) -> (bool, usize, bool) {
    if !dir.is_dir() {
        return (false, 0, false);
    }
    let mut count = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("mesh"))
            {
                count += 1;
                if count >= MESH_FILE_SCAN_CAP {
                    return (true, count, true);
                }
            }
        }
    }
    (true, count, false)
}

fn sample_naming_and_udas(
    refnos: &[RefU64],
    attrs: &dyn ElementAttributes,
    cfg: &ScopeNamingConfig,
    scope_config_warning: Option<String>,
) -> (NamingAuditInput, UdaAuditInput) {
    let mut seen_sites: HashSet<RefU64> = HashSet::new();
    let mut seen_zones: HashSet<RefU64> = HashSet::new();
    let mut naming = NamingAuditInput {
        sampled_elements: refnos.len(),
        scope_config_warning,
        ..Default::default()
    };
    let mut udas = UdaAuditInput {
        sampled_elements: refnos.len(),
        ..Default::default()
    };

    for &refno in refnos {
        if let Some((site_ref, site_name)) = attrs.ancestor_of_noun(refno, "SITE")
            && seen_sites.insert(site_ref)
        {
            if contains_any_keyword(&site_name, &cfg.instrument_site_keywords) {
                naming.instrument_site_matches += 1;
            }
            if contains_any_keyword(&site_name, &cfg.electrical_site_keywords) {
                naming.electrical_site_matches += 1;
            }
        }
        if let Some((zone_ref, zone_name)) = attrs.ancestor_of_noun(refno, "ZONE")
            && seen_zones.insert(zone_ref)
        {
            if contains_any_keyword(&zone_name, &cfg.instrument_tubing_zone_keywords) {
                naming.instrument_tubing_zone_matches += 1;
            }
            if contains_any_keyword(&zone_name, &cfg.instrument_device_zone_keywords) {
                naming.instrument_device_zone_matches += 1;
            }
            if contains_any_keyword(&zone_name, &cfg.small_box_zone_keywords) {
                naming.small_box_zone_matches += 1;
            }
        }

        if attrs
            .attr_string_of(refno, ":Firezone")
            .or_else(|| attrs.attr_string_of(refno, "Firezone"))
            .is_some_and(|v| !v.trim().is_empty())
        {
            udas.firezone_present += 1;
        }
        if attrs
            .attr_string_of(refno, ":YKSX")
            .or_else(|| attrs.attr_string_of(refno, "YKSX"))
            .is_some_and(|v| !v.trim().is_empty())
        {
            udas.yksx_present += 1;
        }
        if attrs
            .attr_string_of(refno, "INSU")
            .is_some_and(|v| !v.trim().is_empty())
        {
            udas.insu_present += 1;
        }
        if attrs
            .attr_string_of(refno, "TEMP")
            .or_else(|| attrs.attr_string_of(refno, "PRESS"))
            .is_some_and(|v| !v.trim().is_empty())
        {
            udas.temp_or_press_present += 1;
        }
    }

    naming.unique_sites = seen_sites.len();
    naming.unique_zones = seen_zones.len();
    (naming, udas)
}

/// 生产采集入口（`GET /api/v1/rule-check/readiness-audit`）。
pub async fn collect_readiness_audit(
    attrs: Option<Arc<dyn ElementAttributes>>,
    meshes_dir: &Path,
) -> ReadinessAuditReport {
    collect_readiness_audit_with_options(attrs, meshes_dir, false).await
}

/// 生产采集入口（支持 `allow_while_writing` 选项供 CheckRun 编排器复用）。
pub async fn collect_readiness_audit_with_options(
    attrs: Option<Arc<dyn ElementAttributes>>,
    meshes_dir: &Path,
    allow_while_writing: bool,
) -> ReadinessAuditReport {
    let mut probe_errors = Vec::new();
    let read_through = crate::options::data_face().is_read_through();

    // 1. 双水位 + 写入状态
    let dbnums = match snapshot_dbnum_watermarks().await {
        Ok(rows) => rows,
        Err(err) => {
            probe_errors.push(format!("读取 dbnum 水位/写入状态失败: {err:#}"));
            Vec::new()
        }
    };
    let registered_dbnums: HashSet<u32> = dbnums.iter().map(|d| d.dbnum).collect();

    // 2. 空间树状态与等步长均匀抽样（避开 R-tree 局部角落偏差，锁内快速提取后立即放锁）
    let (tree_state, entry_count, sample_refnos) = {
        let tree = GLOBAL_AABB_TREE.read().await;
        let state = spatial_state::current_state();
        if state.is_ready() {
            let probe = Aabb::new(
                Point::new(-WORLD_EXTENT, -WORLD_EXTENT, -WORLD_EXTENT),
                Point::new(WORLD_EXTENT, WORLD_EXTENT, WORLD_EXTENT),
            );
            let all_refnos: Vec<RefU64> = tree
                .locate_intersecting_bounds(&probe)
                .map(|entry| entry.refno)
                .collect();
            let total = all_refnos.len();
            let sampled = stride_sample_refnos(all_refnos, AUDIT_SAMPLE_LIMIT);
            (state, total, sampled)
        } else {
            (state, 0, Vec::new())
        }
    };

    // 3. 隐式管身索引与缺库统计
    let tube_branches: Vec<RefU64> = match spatial_tube_index::read_from(&SUL_DB).await {
        Ok(map) => map.into_keys().collect(),
        Err(err) => {
            probe_errors.push(format!("读取隐式管身索引失败: {err:#}"));
            Vec::new()
        }
    };
    let tube_branch_count = tube_branches.len();

    // 4. 房间语义探针
    let (room_count, room_warnings) = match room::load().await {
        Ok(sem) => (sem.blocks.len(), sem.warnings),
        Err(err) => {
            probe_errors.push(format!("加载房间语义失败: {err:#}"));
            (0, Vec::new())
        }
    };

    // 5. 网格目录 + 同步直读抽样（移出 async runtime worker）
    let meshes_path = meshes_dir.to_path_buf();
    let direct_tree_available = attrs.is_some();
    let (mesh_dir_exists, mesh_file_count, mesh_scan_capped, tube_missing_db_count, naming, udas) =
        tokio::task::spawn_blocking(move || {
            let (exists, count, capped) = scan_mesh_dir(&meshes_path);
            let (scope_cfg, scope_warn) = load_scope_naming_config_with_warning();
            let (missing_db, naming, udas) = if let Some(attrs) = attrs {
                let missing = tube_branches
                    .iter()
                    .filter(|&&branch| {
                        attrs
                            .dbnum_of(branch)
                            .is_none_or(|db| !registered_dbnums.contains(&db))
                    })
                    .count();
                let (naming, udas) =
                    sample_naming_and_udas(&sample_refnos, attrs.as_ref(), &scope_cfg, scope_warn);
                (missing, naming, udas)
            } else {
                (
                    0,
                    NamingAuditInput {
                        scope_config_warning: scope_warn,
                        ..Default::default()
                    },
                    UdaAuditInput::default(),
                )
            };
            (exists, count, capped, missing_db, naming, udas)
        })
        .await
        .unwrap_or_else(|join| {
            probe_errors.push(format!("就绪自检阻塞采样异常结束: {join}"));
            (
                false,
                0,
                false,
                0,
                NamingAuditInput::default(),
                UdaAuditInput::default(),
            )
        });

    let input = ReadinessInput {
        spatial_tree_state: tree_state,
        spatial_tree_entry_count: entry_count,
        dbnums,
        tube_branch_count,
        tube_missing_db_count,
        mesh_dir_exists,
        mesh_file_count,
        mesh_scan_capped,
        naming,
        udas,
        room_count,
        room_warnings,
        direct_tree_available,
        read_through,
        probe_errors,
    };
    evaluate_readiness_with_options(&input, allow_while_writing)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn healthy_input() -> ReadinessInput {
        ReadinessInput {
            spatial_tree_state: SpatialTreeState::Ready,
            spatial_tree_entry_count: 1500,
            dbnums: vec![DbnumWatermarkSnapshot {
                dbnum: 7997,
                owner_project: "AMS".to_string(),
                db_type: "DESI".to_string(),
                initialized: true,
                applied_sesno: 42,
                model_sesno: 42,
                file_latest_sesno: 42,
                write_status: Some("finished".to_string()),
            }],
            tube_branch_count: 120,
            tube_missing_db_count: 0,
            mesh_dir_exists: true,
            mesh_file_count: 500,
            mesh_scan_capped: false,
            naming: NamingAuditInput {
                sampled_elements: 200,
                unique_sites: 5,
                unique_zones: 20,
                instrument_site_matches: 1,
                instrument_tubing_zone_matches: 2,
                instrument_device_zone_matches: 1,
                electrical_site_matches: 1,
                small_box_zone_matches: 1,
                scope_config_warning: None,
            },
            udas: UdaAuditInput {
                sampled_elements: 200,
                firezone_present: 10,
                yksx_present: 4,
                insu_present: 12,
                temp_or_press_present: 8,
            },
            room_count: 14,
            room_warnings: Vec::new(),
            direct_tree_available: true,
            read_through: false,
            probe_errors: Vec::new(),
        }
    }

    #[test]
    fn healthy_snapshot_reports_passed_across_all_engines() {
        let report = evaluate_readiness(&healthy_input());
        assert_eq!(report.status, ReadinessStatus::Passed);
        for engine in ["spatial", "bran", "rooms", "attrs"] {
            assert_eq!(
                report.engine_readiness.get(engine),
                Some(&ReadinessStatus::Passed),
                "engine {engine} should be passed"
            );
        }
    }

    #[test]
    fn writing_dbnum_and_uninitialized_tree_mark_uncheckable() {
        let mut input = healthy_input();
        input.dbnums[0].write_status = Some(STATUS_WRITING.to_string());
        let report = evaluate_readiness(&input);
        assert_eq!(report.status, ReadinessStatus::Uncheckable);
        assert_eq!(
            report.engine_readiness.get("spatial"),
            Some(&ReadinessStatus::Uncheckable)
        );
        assert_eq!(
            report.engine_readiness.get("bran"),
            Some(&ReadinessStatus::Uncheckable)
        );

        let mut tree_input = healthy_input();
        tree_input.spatial_tree_state = SpatialTreeState::Rebuilding;
        let tree_report = evaluate_readiness(&tree_input);
        assert_eq!(tree_report.status, ReadinessStatus::Uncheckable);
        assert_eq!(
            tree_report.engine_readiness.get("spatial"),
            Some(&ReadinessStatus::Uncheckable)
        );
        // BRAN 拓扑校验不依赖空间树，仍为 Passed
        assert_eq!(
            tree_report.engine_readiness.get("bran"),
            Some(&ReadinessStatus::Passed)
        );
    }

    #[test]
    fn missing_meshes_model_debt_and_missing_udas_degrade_specific_engines() {
        let mut input = healthy_input();
        input.mesh_dir_exists = false;
        input.mesh_file_count = 0;
        input.tube_missing_db_count = 3;
        input.udas.firezone_present = 0;
        input.dbnums[0].model_sesno = 40; // lags behind applied_sesno=42

        let report = evaluate_readiness(&input);
        assert_eq!(report.status, ReadinessStatus::Degraded);
        assert_eq!(
            report.engine_readiness.get("spatial"),
            Some(&ReadinessStatus::Degraded)
        );
        assert_eq!(
            report.engine_readiness.get("bran"),
            Some(&ReadinessStatus::Degraded)
        );
        assert_eq!(
            report.engine_readiness.get("attrs"),
            Some(&ReadinessStatus::Degraded)
        );
        assert!(report.checks.iter().any(|c| c.code == "missing_db_branches" && c.affected_count == 3));
        assert!(report.checks.iter().any(|c| c.code == "missing_udas" && c.status == ReadinessStatus::Degraded));
    }

    #[test]
    fn invalid_watermark_invariant_marks_failed() {
        let mut input = healthy_input();
        input.dbnums[0].model_sesno = 50; // > applied_sesno=42
        let report = evaluate_readiness(&input);
        assert_eq!(report.status, ReadinessStatus::Failed);
        assert!(
            report
                .checks
                .iter()
                .any(|c| c.code == "dbnum_watermarks_and_write_state"
                    && c.status == ReadinessStatus::Failed)
        );
    }

    #[test]
    fn non_desi_databases_do_not_trigger_model_debt_or_uninitialized() {
        let mut input = healthy_input();
        input.dbnums.push(DbnumWatermarkSnapshot {
            dbnum: 7100,
            owner_project: "AMS".to_string(),
            db_type: "DICT".to_string(),
            initialized: true,
            applied_sesno: 15,
            model_sesno: 0,
            file_latest_sesno: 15,
            write_status: Some("finished".to_string()),
        });
        input.dbnums.push(DbnumWatermarkSnapshot {
            dbnum: 7200,
            owner_project: "AMS".to_string(),
            db_type: "CATA".to_string(),
            initialized: false,
            applied_sesno: 0,
            model_sesno: 0,
            file_latest_sesno: 5,
            write_status: None,
        });
        let report = evaluate_readiness(&input);
        assert_eq!(report.status, ReadinessStatus::Passed);
    }

    #[test]
    fn degraded_reuse_is_uncheckable_and_read_through_empty_dbnums_is_degraded() {
        let mut reuse = healthy_input();
        reuse.spatial_tree_state = SpatialTreeState::DegradedReuse;
        let reuse_report = evaluate_readiness(&reuse);
        assert_eq!(
            reuse_report.engine_readiness.get("spatial"),
            Some(&ReadinessStatus::Uncheckable)
        );
        assert_eq!(
            reuse_report.engine_readiness.get("rooms"),
            Some(&ReadinessStatus::Uncheckable)
        );
        assert_eq!(
            reuse_report.engine_readiness.get("attrs"),
            Some(&ReadinessStatus::Uncheckable)
        );

        let mut rt = healthy_input();
        rt.dbnums.clear();
        rt.read_through = true;
        let rt_report = evaluate_readiness(&rt);
        assert_eq!(rt_report.status, ReadinessStatus::Degraded);
        assert_eq!(
            rt_report.engine_readiness.get("spatial"),
            Some(&ReadinessStatus::Degraded)
        );
    }

    #[test]
    fn allow_while_writing_downgrades_writing_penalty_from_uncheckable_to_degraded() {
        let mut input = healthy_input();
        input.dbnums[0].write_status = Some(STATUS_WRITING.to_string());
        let strict = evaluate_readiness_with_options(&input, false);
        assert_eq!(strict.status, ReadinessStatus::Uncheckable);

        let allowed = evaluate_readiness_with_options(&input, true);
        assert_eq!(allowed.status, ReadinessStatus::Degraded);
        assert_eq!(
            allowed.engine_readiness.get("spatial"),
            Some(&ReadinessStatus::Degraded)
        );
    }
}
