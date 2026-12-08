//! 生成与整库入口的房间就绪闸门及进度文本格式化。

use crate::fast_model::room_resident as resident;
use crate::fast_model::room_resident::{
    PANEL_GENERATE_PHASE, RESIDENT_MODEL_UPDATING, ResidentProgress,
};

/// 生成前的常驻房间模型门：在开工前拦截尚未就绪或正处于重建中的请求，返回可重试冲突文案。
pub fn require_room_resident_ready() -> Result<(), String> {
    let room_membership = crate::options::room_membership();
    let calculator = if room_membership {
        resident::current_for_calculation()
            .map(|_| ())
            .map_err(|error| error.to_string())
    } else {
        Ok(())
    };
    room_generation_door(
        room_membership,
        resident::rebuild_in_progress(),
        &resident::progress(),
        calculator,
    )
}

/// 整库生成异步入口的房间门：只拦截正在进行的「重新初始化房间模型」。
pub fn require_no_room_reinit_in_progress() -> Result<(), String> {
    room_generation_door(
        crate::options::room_membership(),
        resident::rebuild_in_progress(),
        &resident::progress(),
        Ok(()),
    )
}

/// 房间生成准入闸纯函数判定。
pub fn room_generation_door(
    room_membership: bool,
    reinit_active: bool,
    progress: &ResidentProgress,
    calculator: Result<(), String>,
) -> Result<(), String> {
    if !room_membership {
        return Ok(());
    }
    if reinit_active {
        return Err(format!(
            "{RESIDENT_MODEL_UPDATING}: 房间模型正在重新初始化（{}），做完之前不接生成任务，请稍后重试",
            room_progress_text(progress)
        ));
    }
    if progress.edge_recompute_in_flight {
        return Err(format!(
            "{RESIDENT_MODEL_UPDATING}: 房间关系正在逐库重算（{}），算完之前不接生成任务，请稍后重试",
            room_progress_text(progress)
        ));
    }
    calculator
}

/// 将常驻房间模型进度帧格式化为面向调用方的阶段文案。
pub fn room_progress_text(progress: &ResidentProgress) -> String {
    let counted = match progress.phase.as_str() {
        "source-snapshot" => Some((progress.files_done, progress.files_total, "个设计库文件")),
        PANEL_GENERATE_PHASE => Some((progress.panels_done, progress.panels_total, "块面板")),
        "mesh-warm" => Some((progress.meshes_done, progress.meshes_total, "个网格")),
        "edge-recompute" => Some((progress.dbnums_done, progress.dbnums_total, "个库")),
        _ => None,
    };
    let phase = if progress.phase.is_empty() {
        "未知"
    } else {
        progress.phase.as_str()
    };
    match counted {
        Some((done, total, unit)) => format!("阶段 {phase}，已完成 {done}/{total} {unit}"),
        None => format!("阶段 {phase}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn door_enforces_membership_reinit_flight_and_calculator() {
        let idle = ResidentProgress::default();
        assert_eq!(room_generation_door(true, false, &idle, Ok(())), Ok(()));
        assert_eq!(
            room_generation_door(false, true, &idle, Err("blocked".into())),
            Ok(())
        );
        let recompute = ResidentProgress {
            phase: "edge-recompute".into(),
            dbnums_done: 2,
            dbnums_total: 5,
            edge_recompute_in_flight: true,
            ..ResidentProgress::default()
        };
        let err = room_generation_door(true, false, &recompute, Ok(())).unwrap_err();
        assert!(err.starts_with(RESIDENT_MODEL_UPDATING), "{err}");
        assert!(err.contains("2/5 个库"), "{err}");

        let reinit_err = room_generation_door(true, true, &recompute, Ok(())).unwrap_err();
        assert!(reinit_err.contains("重新初始化"), "{reinit_err}");
    }

    #[test]
    fn progress_text_formats_counted_and_uncounted_phases() {
        let p = ResidentProgress {
            phase: "panel-generate".into(),
            panels_done: 3,
            panels_total: 9,
            ..ResidentProgress::default()
        };
        assert_eq!(
            room_progress_text(&p),
            "阶段 panel-generate，已完成 3/9 块面板"
        );
        assert_eq!(
            room_progress_text(&ResidentProgress::default()),
            "阶段 未知"
        );
    }
}
