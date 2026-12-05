//! MERGE CHANGES 把水位所在会话并掉之后，滑到最近留存会话的那一窗，够不够把库带到终点。
//!
//! 对应审核文档 `docs/2026-11-25_increment-update-working-tree-audit.md` 的 N1。
//!
//! 数据是真 E3D 并过会话的 ams7741（`tests/fixtures/sessions/ams7741-merge-chain`）：
//! 留存会话 1、2、76..91，3..75 被并进 76。
//!
//! 场景：库已经真实应用到 76..90 里的某个留存会话，水位却记在被并掉的 75 上。这时生产走
//! 数据窗 76..=91，基锚滑到 2，拿到的是会话 2 与 91 两端的净差分，而库里是那个中间会话的
//! 状态。窗口没碰到、中间会话与 91 状态又不同的元素，就是留在库里的旧数据。
//!
//! 2026-11-25 实测：ams7741 测不到 N1。从会话 2 到 91 的净差分碰到了库里全部 20 个元素，没有
//! 「窗口没碰到」的元素，所以每个中间会话都留下 0 个。这不是 N1 不存在的证据，只说明这条链
//! 没有抵消形状的改动。探针留成报告型用例，换一条带抵消改动的 MERGE 链时用它量。
//!
//! 全程只读文件，不起服务、不连库。跑法：
//! `cargo test --locked --test merge_window_midpoint -- --nocapture`
//! 探针：`cargo test --locked --test merge_window_midpoint -- --ignored --nocapture`

#[path = "../tools/aios-probes/src/bin/db_session_fixture/format.rs"]
#[allow(dead_code)]
mod format;

#[path = "../tools/aios-probes/src/bin/db_session_fixture/archive_util.rs"]
#[allow(dead_code)]
mod archive_util;

use aios_core::RefnoEnum;
use aios_core::pdms_types::RefU64;
use aios_database::data_interface::db_file_header::session_chain;
use aios_database::data_interface::e3d_collector::{
    resolve_window_anchors, retained_sesno_at_or_before,
};
use aios_database::data_interface::ele_data::EleData;
use aios_database::data_interface::ele_ops::{EleOperationData, EleOperationDetail};
use aios_database::data_interface::increment_pipeline::IncrementPipeline;
use format::SessionFixtureManifest;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// 夹具目录，相对仓根。
const FIXTURE_DIR: &str = "tests/fixtures/sessions/ams7741-merge-chain";
/// 水位：被 MERGE 并掉的会话，不在链上。
const MERGED_WATERMARK: u32 = 75;
/// 窗口右端，也是夹具终稿的最新会话。
const TARGET: u32 = 91;

type Window = BTreeMap<u32, Vec<EleOperationData>>;
type State = BTreeMap<String, ElementView>;

/// 解出夹具终稿。临时目录要活到测试结束，所以一起交出去。
fn extract_final() -> (TempDir, PathBuf) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(FIXTURE_DIR);
    let manifest: SessionFixtureManifest =
        serde_json::from_slice(&fs::read(root.join("manifest.json")).expect("read manifest.json"))
            .expect("parse manifest.json");
    assert_eq!(
        manifest.final_snapshot.sesno, TARGET,
        "夹具终稿应当停在会话 {TARGET}"
    );
    let scratch = tempfile::Builder::new()
        .prefix("aios-merge-midpoint-")
        .tempdir()
        .expect("tempdir");
    let final_path = scratch.path().join("final_db");
    archive_util::extract_single_declared_file(
        &root.join(&manifest.archive.path),
        &manifest.final_snapshot.path,
        manifest.final_snapshot.bytes,
        &manifest.final_snapshot.sha256,
        &final_path,
    )
    .expect("extract the declared final snapshot");
    (scratch, final_path)
}

fn collect(path: &Path, start: u32, end: u32) -> Window {
    IncrementPipeline::collect_window(path, start as i32..=end as i32)
        .unwrap_or_else(|error| panic!("净窗口采集 {start}..={end} 失败: {error:#}"))
        .range_eles
}

fn pdms_str(refno: RefU64) -> String {
    RefnoEnum::from(refno).to_pdms_str()
}

/// 一个元素在某个会话上的可比较视图，口径同 `db8000_session_pairs` 的差分 oracle。
#[derive(Debug, PartialEq, Eq)]
struct ElementView {
    noun: u32,
    name: String,
    owner: String,
    children: Vec<String>,
    attrs: BTreeMap<String, String>,
}

fn element_view(ele: &EleData) -> ElementView {
    let attrs = match serde_json::to_value(ele.att_map()).expect("att_map to json") {
        serde_json::Value::Object(map) => map
            .into_iter()
            .map(|(key, value)| (key, value.to_string()))
            .collect(),
        other => BTreeMap::from([("<non-object>".to_owned(), other.to_string())]),
    };
    ElementView {
        noun: ele.noun,
        name: ele.name.clone(),
        owner: pdms_str(ele.owner),
        children: ele.children.0.iter().copied().map(pdms_str).collect(),
        attrs,
    }
}

/// 某个会话的完整状态。窗口从第一个会话起收时没有基会话，整棵索引都按新增报。
fn state_at(path: &Path, sesno: u32) -> State {
    collect(path, 1, sesno)
        .into_values()
        .flatten()
        .map(|operation| match &operation.detail {
            EleOperationDetail::Add(element) => {
                (pdms_str(operation.refno), element_view(element))
            }
            _ => panic!(
                "会话 {sesno} 的全量窗口里出现了非新增操作: {}",
                pdms_str(operation.refno)
            ),
        })
        .collect()
}

/// 链上夹在被并水位和终点之间的留存会话：库可能停在其中任何一个上。
fn midpoints(final_path: &Path) -> Vec<u32> {
    session_chain(final_path)
        .expect("session chain")
        .iter()
        .map(|stamp| stamp.sesno)
        .filter(|sesno| *sesno > MERGED_WATERMARK && *sesno < TARGET)
        .collect()
}

/// 两个视图哪几格不一样，只用来拼报告。
fn changed_fields(before: &ElementView, after: &ElementView) -> Vec<String> {
    let mut fields: Vec<String> = before
        .attrs
        .keys()
        .chain(after.attrs.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|name| before.attrs.get(*name) != after.attrs.get(*name))
        .cloned()
        .collect();
    if before.noun != after.noun {
        fields.push("<noun>".to_owned());
    }
    if before.name != after.name {
        fields.push("<name>".to_owned());
    }
    if before.owner != after.owner {
        fields.push("<owner>".to_owned());
    }
    if before.children != after.children {
        fields.push("<children>".to_owned());
    }
    fields
}

/// 把一窗应用到 `before` 之后，哪些元素和 `after` 对不上。
///
/// 窗口碰到的元素会按终点重写或删除，所以只看窗口没碰到的：它们在库里原样不动。
fn left_behind(before: &State, after: &State, window: &Window) -> Vec<String> {
    let touched: BTreeSet<String> = window
        .values()
        .flatten()
        .map(|operation| pdms_str(operation.refno))
        .collect();
    before
        .keys()
        .chain(after.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|key| !touched.contains(*key))
        .filter_map(|key| match (before.get(key), after.get(key)) {
            (Some(old), Some(new)) if old == new => None,
            (Some(old), Some(new)) => Some(format!(
                "{key}: 库里停在旧值，不同的格: {}",
                changed_fields(old, new).join(" / ")
            )),
            (Some(_), None) => Some(format!("{key}: 终点已经没有，库里还在")),
            (None, Some(_)) => Some(format!("{key}: 终点有，库里没有")),
            (None, None) => None,
        })
        .collect()
}

/// 链的形状：75 已经不在链上，数据窗和模型计划的基锚都会滑到 2。
#[test]
fn the_merged_watermark_slides_back_to_session_two() {
    let (_scratch, final_path) = extract_final();
    let chain = session_chain(&final_path).expect("session chain");
    assert!(
        chain.iter().all(|stamp| stamp.sesno != MERGED_WATERMARK),
        "会话 {MERGED_WATERMARK} 应当已经被并掉"
    );
    assert!(
        !midpoints(&final_path).is_empty(),
        "被并水位和终点之间应当有留存会话"
    );
    assert_eq!(retained_sesno_at_or_before(&chain, MERGED_WATERMARK), Some(2));
    assert_eq!(
        resolve_window_anchors(&chain, (MERGED_WATERMARK + 1) as i32, TARGET as i32)
            .expect("window anchors"),
        (Some(2), TARGET)
    );
}

/// 对照组：水位在链上时，不管库停在哪个中间会话，一窗都能把它带到 91。
///
/// 这条不过，说明下面那条的比法本身有问题，不能拿它当证据。
#[test]
fn a_window_from_a_retained_watermark_carries_the_library_to_the_target() {
    let (_scratch, final_path) = extract_final();
    let at_target = state_at(&final_path, TARGET);
    for midpoint in midpoints(&final_path) {
        let window = collect(&final_path, midpoint + 1, TARGET);
        let stale = left_behind(&state_at(&final_path, midpoint), &at_target, &window);
        assert!(
            stale.is_empty(),
            "水位 {midpoint} 在链上，{}..={TARGET} 这一窗应当把库带到终点: {stale:#?}",
            midpoint + 1
        );
    }
}

/// N1 的探针：水位落在被并区间里时，滑动后的窗口会不会留下旧数据。
///
/// 报告型用例，不做成败断言，逐个中间会话打印留下了什么。ams7741 上的结果见文件头。
#[test]
#[ignore = "报告型探针：cargo test --test merge_window_midpoint -- --ignored --nocapture"]
fn report_what_a_slid_window_leaves_behind() {
    let (_scratch, final_path) = extract_final();
    let at_target = state_at(&final_path, TARGET);
    // 生产在水位 75 上会走的那一窗：基锚滑到 2。
    let slid = collect(&final_path, MERGED_WATERMARK + 1, TARGET);
    let touched: usize = slid.values().map(Vec::len).sum();
    println!(
        "水位记在被并掉的 {MERGED_WATERMARK}，数据窗 {}..={TARGET} 滑到基锚 2，碰到 {touched} 个元素；终点 {} 个元素",
        MERGED_WATERMARK + 1,
        at_target.len()
    );

    for midpoint in midpoints(&final_path) {
        let at_midpoint = state_at(&final_path, midpoint);
        let stale = left_behind(&at_midpoint, &at_target, &slid);
        println!(
            "库在会话 {midpoint}（{} 个元素）：留下 {} 个对不上的元素",
            at_midpoint.len(),
            stale.len()
        );
        for line in &stale {
            println!("  {line}");
        }
    }
}
