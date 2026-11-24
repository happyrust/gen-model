//! 断库故障注入的纯状态机（T609）。
//!
//! 真正发信号的是 [`crate::harness::Service`]：它只对自己 `Command` 拉起来的那个 `Child` 调 `kill`，
//! 并且先核对句柄上的 PID 仍是启动时保存的那一个。这里不碰进程，只规定「什么时候允许停、什么时候允许起、
//! 起的时候数据目录和端口不许换」。按进程名去找 surreal 不在这套规则里。

use std::fmt;

use serde_json::Value;

use crate::case::{Case, Step, db_link_fault_error, unknown_keys};
use crate::harness::repo;

/// 本次回放拥有的那一台 surreal。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurrealClaim {
    pub pid: u32,
    pub data_dir: String,
    pub port: u16,
    pub running: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SurrealSignalError {
    /// 句柄上已经没有 PID（进程不在了，或者根本没记下来）。不许改去按名字搜索。
    MissingPid,
    /// 句柄上的 PID 和启动时保存的不是同一个。不许对这个 PID 发信号。
    ForeignPid { claimed: u32, actual: u32 },
    AlreadyStopped { pid: u32 },
    StillRunning { pid: u32 },
    RefusedZeroPid,
}

impl fmt::Display for SurrealSignalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingPid => write!(
                formatter,
                "本次 surreal 子进程没有 PID，拒绝按进程名去找别的 surreal"
            ),
            Self::ForeignPid { claimed, actual } => write!(
                formatter,
                "句柄上的 PID {actual} 不是本次启动保存的 {claimed}，拒绝发信号"
            ),
            Self::AlreadyStopped { pid } => {
                write!(formatter, "本次 surreal pid={pid} 已经停过，拒绝再停一次")
            }
            Self::StillRunning { pid } => write!(
                formatter,
                "本次 surreal pid={pid} 还在跑，不能再起一台占同一端口"
            ),
            Self::RefusedZeroPid => {
                write!(formatter, "新 surreal 的 PID 是 0，拒绝把它当成拉起成功")
            }
        }
    }
}

/// 核对「要停的就是这次保存的那一台」，通过则得到一台已标记停掉、目录和端口都不变的声明。
/// 不匹配就返回错误，调用方不得发信号。
pub fn stop_surreal_claim(
    claim: &SurrealClaim,
    actual_pid: Option<u32>,
) -> Result<SurrealClaim, SurrealSignalError> {
    let actual = actual_pid.ok_or(SurrealSignalError::MissingPid)?;
    if actual != claim.pid {
        return Err(SurrealSignalError::ForeignPid {
            claimed: claim.pid,
            actual,
        });
    }
    if !claim.running {
        return Err(SurrealSignalError::AlreadyStopped { pid: claim.pid });
    }
    Ok(SurrealClaim {
        running: false,
        ..claim.clone()
    })
}

/// 在已经停掉的那一台之上换一个新 PID。数据目录和端口原样保留。
pub fn restart_surreal_claim(
    stopped: &SurrealClaim,
    new_pid: u32,
) -> Result<SurrealClaim, SurrealSignalError> {
    if stopped.running {
        return Err(SurrealSignalError::StillRunning { pid: stopped.pid });
    }
    if new_pid == 0 {
        return Err(SurrealSignalError::RefusedZeroPid);
    }
    Ok(SurrealClaim {
        pid: new_pid,
        data_dir: stopped.data_dir.clone(),
        port: stopped.port,
        running: true,
    })
}

fn owned() -> SurrealClaim {
    SurrealClaim {
        pid: 4242,
        data_dir: r"D:\run\store".into(),
        port: 18222,
        running: true,
    }
}

#[test]
fn a_foreign_pid_is_refused_and_the_claim_stays_running() {
    let claim = owned();
    let error = stop_surreal_claim(&claim, Some(9999)).unwrap_err();
    assert_eq!(
        error,
        SurrealSignalError::ForeignPid {
            claimed: 4242,
            actual: 9999
        }
    );
    assert!(claim.running, "拒绝发信号时声明本身不变");
    assert_eq!(
        stop_surreal_claim(&claim, None).unwrap_err(),
        SurrealSignalError::MissingPid
    );
}

#[test]
fn restart_keeps_the_data_dir_and_port_and_takes_the_new_pid() {
    let running = owned();
    let stopped = stop_surreal_claim(&running, Some(running.pid)).unwrap();
    assert!(!stopped.running);
    assert_eq!(stopped.pid, running.pid);
    assert_eq!(
        stop_surreal_claim(&stopped, Some(stopped.pid)).unwrap_err(),
        SurrealSignalError::AlreadyStopped { pid: 4242 }
    );

    let restarted = restart_surreal_claim(&stopped, 5150).unwrap();
    assert!(restarted.running);
    assert_eq!(restarted.pid, 5150);
    assert_eq!(restarted.data_dir, running.data_dir);
    assert_eq!(restarted.port, running.port);
    assert_eq!(
        restart_surreal_claim(&running, 5150).unwrap_err(),
        SurrealSignalError::StillRunning { pid: 4242 }
    );
    assert_eq!(
        restart_surreal_claim(&stopped, 0).unwrap_err(),
        SurrealSignalError::RefusedZeroPid
    );
}

#[test]
fn the_harness_stops_surreal_only_through_the_saved_child() {
    let source = include_str!("harness.rs");
    let lowered = source.to_ascii_lowercase();
    assert!(
        !lowered.contains("taskkill"),
        "停库不得按映像名结束进程"
    );
    assert!(!source.contains("/IM"), "停库不得使用 taskkill /IM");
    assert!(source.contains("stop_surreal_claim"));
    assert!(source.contains("restart_surreal_claim"));
    assert!(source.contains("self.surreal.kill()"));
}

fn probe_case(step: Value) -> Case {
    serde_json::from_value(serde_json::json!({
        "name": "probe",
        "dbnum": 8000,
        "db_file": "AvevaMarineSample/ams000/ams8000_0001",
        "start": 725,
        "steps": [step]
    }))
    .expect("探针用例解得开")
}

fn fault_step() -> Value {
    serde_json::json!({
        "to": 727,
        "stop_surreal_on_log": "[测试钩] 窗口右端 727",
        "restart_surreal_after_ms": 20000,
        "task_state": "failed",
        "execute_then_in_sync": true,
        "db_not_wiped": {
            "tables": ["pe", "dbnum_watermark"],
            "watermarks": ["applied_sesno", "model_sesno"],
            "watermark_floor": 725
        }
    })
}

#[test]
fn a_db_link_step_roundtrips_and_a_typo_is_an_unknown_key() {
    let step = fault_step();
    let case = probe_case(step.clone());
    assert_eq!(db_link_fault_error(&case), Ok(()));
    let known = serde_json::to_value(&case).unwrap();
    let mut unknown = Vec::new();
    unknown_keys(&serde_json::json!({
        "name": "probe",
        "dbnum": 8000,
        "db_file": "AvevaMarineSample/ams000/ams8000_0001",
        "start": 725,
        "steps": [step]
    }), &known, "", &mut unknown);
    assert!(unknown.is_empty(), "合法断库键被当成不认识：{unknown:?}");

    let mut typo = fault_step();
    typo.as_object_mut().unwrap().remove("stop_surreal_on_log");
    typo["stop_surreal_on_logs"] = Value::String("[测试钩]".into());
    let case = probe_case(typo.clone());
    let known = serde_json::to_value(&case).unwrap();
    let mut unknown = Vec::new();
    unknown_keys(
        &serde_json::json!({
            "name": "probe",
            "dbnum": 8000,
            "db_file": "x",
            "start": 1,
            "steps": [typo]
        }),
        &known,
        "",
        &mut unknown,
    );
    assert!(
        unknown.iter().any(|key| key.contains("stop_surreal_on_logs")),
        "拼错的键没有报出来：{unknown:?}"
    );
}

#[test]
fn the_db_link_switch_rejects_a_half_written_step() {
    let mut step = fault_step();
    step.as_object_mut().unwrap().remove("restart_surreal_after_ms");
    let error = db_link_fault_error(&probe_case(step)).unwrap_err();
    assert!(error.contains("成对"), "{error}");

    let mut step = fault_step();
    step["restart_surreal_after_ms"] = Value::from(0);
    let error = db_link_fault_error(&probe_case(step)).unwrap_err();
    assert!(error.contains("1..=180000"), "{error}");

    let mut step = fault_step();
    step["kill_on_log"] = Value::String("半截".into());
    let error = db_link_fault_error(&probe_case(step)).unwrap_err();
    assert!(error.contains("kill_on_log"), "{error}");

    let mut step = fault_step();
    step["db_not_wiped"]["tables"] = serde_json::json!(["pe; DROP"]);
    let error = db_link_fault_error(&probe_case(step)).unwrap_err();
    assert!(error.contains("标识符"), "{error}");
}

#[test]
fn the_registered_db_link_case_is_a_complete_chain() {
    let path = repo().join("tests/increment_replay/cases/ams8000-db-link-loss-recover.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!("读 {}：{error}", path.display())
    });
    let case: Case = serde_json::from_str(&text).expect("断库用例解得开");
    assert_eq!(db_link_fault_error(&case), Ok(()));
    let original: Value = serde_json::from_str(&text).unwrap();
    let known = serde_json::to_value(&case).unwrap();
    let mut unknown = Vec::new();
    unknown_keys(&original, &known, "", &mut unknown);
    assert!(unknown.is_empty(), "用例里有回放程序不认识的键：{unknown:?}");
    let step = case.init.as_ref().expect("断库挂在首次初始化上");
    assert!(
        case.steps.iter().all(|step| step.stop_surreal_on_log.is_none()),
        "增量步不再停库"
    );
    assert_eq!(
        step.stop_surreal_on_log.as_deref(),
        Some("dbnum=8000 初始化模型生成开始")
    );
    assert_eq!(step.restart_surreal_after_ms, Some(60_000));
    assert_eq!(step.task_state.as_deref(), Some("failed"));
    assert!(step.execute_then_in_sync);
    let guard = step.db_not_wiped.as_ref().expect("没清库断言");
    assert!(guard.tables.iter().any(|table| table == "pe"));
    assert!(guard.expect_writing, "初始化中途水位还没盖上，要看写入标记");
    assert!(guard.watermarks.is_empty());
}

#[test]
fn an_init_outage_may_watch_the_writing_marker_but_not_share_the_switch() {
    let case = probe_case_with_init(serde_json::json!({
        "to": 725,
        "stop_surreal_on_log": "dbnum=8000 初始化模型生成开始",
        "restart_surreal_after_ms": 60000,
        "task_state": "failed",
        "execute_then_in_sync": true,
        "db_not_wiped": { "tables": ["pe"], "expect_writing": true }
    }));
    assert_eq!(db_link_fault_error(&case), Ok(()));

    let mut bare = probe_case_with_init(serde_json::json!({
        "to": 725,
        "stop_surreal_on_log": "dbnum=8000 初始化模型生成开始",
        "restart_surreal_after_ms": 60000,
        "task_state": "failed",
        "execute_then_in_sync": true,
        "db_not_wiped": { "tables": ["pe"] }
    }));
    let error = db_link_fault_error(&bare).unwrap_err();
    assert!(error.contains("expect_writing"), "{error}");

    bare.init.as_mut().unwrap().db_not_wiped.as_mut().unwrap().expect_writing = true;
    bare.steps.push(
        serde_json::from_value(fault_step()).expect("断库步"),
    );
    let error = db_link_fault_error(&bare).unwrap_err();
    assert!(error.contains("不能两处都挂"), "{error}");
}

fn probe_case_with_init(init: Value) -> Case {
    serde_json::from_value(serde_json::json!({
        "name": "probe",
        "dbnum": 8000,
        "db_file": "AvevaMarineSample/ams000/ams8000_0001",
        "start": 725,
        "init": init,
        "steps": []
    }))
    .expect("探针用例解得开")
}
