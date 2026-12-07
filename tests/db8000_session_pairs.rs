//! 阶段三：`aios-session-fixture-v1` 夹具的离线回归
//! （docs/plans/2026-08-12-db8000-session-snapshot-fixture-test-plan.md §3）。
//! 七类性质断言，**数据驱动**——对 manifest 里的每个案例跑，不硬编码任何 sesno
//! 或 refno。夹具来源两条：
//! 1. 环境变量 `AIOS_SESSION_FIXTURE` 指向现成夹具目录（阶段二录出真实
//!    db8000 会话链后走这条）；
//! 与当年独立录制的逐字节相等，所以它是**真实 db8000 会话链**上的真数据，只是
//! 案例集小。真实录制到货后，把环境变量一指，同一批断言原样复用——不改测试代码
//! **覆盖面的诚实说明**：issue-019 的两个案例都是无 restore 腿的删除，所以净变化
//! 只覆盖到 `deleted`。`cancelled`（add+restore）与 `modified`（data/transform）
//! `cargo test --locked --test db8000_session_pairs --no-default-features --features ws,gen_model,manifold,project_hd -- --nocapture`

#[path = "../tools/aios-probes/src/bin/db8000_two_delete_fixture/archive.rs"]
#[allow(dead_code)]
mod issue019;

#[path = "../tools/aios-probes/src/bin/db_session_fixture/format.rs"]
#[allow(dead_code)]
mod format;

#[path = "../tools/aios-probes/src/bin/db_session_fixture/archive_util.rs"]
#[allow(dead_code)]
mod archive_util;

#[path = "../tools/aios-probes/src/bin/db_session_fixture/session_cut.rs"]
#[allow(dead_code)]
mod session_cut;

#[path = "../tools/aios-probes/src/bin/db_session_fixture/pipeline.rs"]
#[allow(dead_code)]
mod pipeline;

#[path = "common/issue019_recording.rs"]
#[allow(dead_code)]
mod issue019_recording;

use aios_core::RefnoEnum;
use aios_core::pdms_types::RefU64;
use aios_database::data_interface::db_file_header::DbFileHeader;
use aios_database::data_interface::direct_store::DirectSchema;
use aios_database::data_interface::e3d_collector::{open_pinned_set, read_ele_data};
use aios_database::data_interface::ele_data::EleData;
use aios_database::data_interface::ele_ops::{EleOperationData, EleOperationDetail};
use aios_database::data_interface::increment_pipeline::IncrementPipeline;
use aios_database::data_interface::manual_update::{NetOp, merge_net_changes};
use format::{CaseSpec, SessionFixtureManifest};
// 性质 h / i（old-pdms-io 的会话索引差分 / 净窗口收集器当参照臂）2026-09-04 随 old-pdms-io 一起删了。
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use tempfile::TempDir;

const NOISY_ATTRS: &[&str] = &[];

/// 环境变量：指向现成的 `aios-session-fixture-v1` 夹具目录。
const FIXTURE_ENV: &str = "AIOS_SESSION_FIXTURE";

/// 环境变量：把合成夹具落在指定目录而不是临时目录。
/// CI 用它把 `manifest.json` / `SHA256SUMS` 留在工作区，失败时当 artifact 传出来
const KEEP_ENV: &str = "AIOS_SESSION_FIXTURE_KEEP";

struct SessionPairsFixture {
    root: PathBuf,
    manifest: SessionFixtureManifest,
    final_path: PathBuf,
    final_bytes: Vec<u8>,
    chain: session_cut::SessionChain,
    scratch: TempDir,
    cut_lock: Mutex<()>,
    /// 合成夹具时持有它的临时目录（外部夹具时为 None）。
    _packed: Option<TempDir>,
    _issue019: Option<issue019::ExtractedFixture>,
}

impl SessionPairsFixture {
    fn load() -> Self {
        let (root, packed, extracted) = match std::env::var_os(FIXTURE_ENV) {
            Some(path) => (PathBuf::from(path), None, None),
            None => {
                let extracted =
                    issue019::verify_and_extract(&issue019_recording::issue019_fixture_root())
                        .expect("verify issue-019 fixture");
                let source = extracted.path_for_role("parent_deleted").expect("issue-019 final snapshot");
                let work = tempfile::Builder::new().prefix("aios-session-pairs-fixture-").tempdir().expect("tempdir");
                let recording = work.path().join("recording.json");
                fs::write(&recording, issue019_recording::issue019_recording()).expect("write synthesized recording");
                let (out, keeper) = match std::env::var_os(KEEP_ENV) {
                    Some(dir) => (PathBuf::from(dir), None),
                    None => (work.path().join("issue-019-as-session-fixture"), Some(work)),
                };
                pipeline::pack(Some(&source), &recording, &out, Some(8000), true)
                    .expect("pack a verifiable fixture from the issue-019 final");
                (out, keeper, Some(extracted))
            }
        };
        let manifest: SessionFixtureManifest = serde_json::from_slice(
            &fs::read(root.join("manifest.json")).expect("read manifest.json"),
        )
        .expect("parse manifest.json");
        let scratch = tempfile::Builder::new().prefix("aios-session-pairs-cuts-").tempdir().expect("tempdir");
        let final_path = scratch.path().join("final_db");
        archive_util::extract_single_declared_file(
            &root.join(&manifest.archive.path),
            &manifest.final_snapshot.path,
            manifest.final_snapshot.bytes,
            &manifest.final_snapshot.sha256,
            &final_path,
        )
        .expect("extract the declared final snapshot");
        let final_bytes = fs::read(&final_path).expect("read final snapshot");
        let chain = session_cut::session_chain(&final_bytes).expect("walk session chain");
        Self {
            root,
            manifest,
            final_path,
            final_bytes,
            chain,
            scratch,
            cut_lock: Mutex::new(()),
            _packed: packed,
            _issue019: extracted,
        }
    }

    fn cut(&self, sesno: u32) -> PathBuf {
        let _guard = self.cut_lock.lock().expect("session cut lock poisoned");
        let path = self.scratch.path().join(format!("sesno-{sesno:03}"));
        if !path.exists() {
            session_cut::write_snapshot(
                &self.final_bytes,
                self.chain
                    .cut_for(sesno)
                    .unwrap_or_else(|error| panic!("会话链里没有 sesno={sesno}: {error:#}")),
                &path,
            )
            .unwrap_or_else(|error| panic!("切 sesno={sesno} 失败: {error:#}"));
        }
        path
    }

    fn collect_from(&self, path: &Path, start: u32, end: u32) -> Window {
        IncrementPipeline::collect_window(path, start as i32..=end as i32)
            .unwrap_or_else(|error| panic!("净窗口采集 {start}..={end} 失败: {error:#}"))
            .range_eles
    }

    fn collect(&self, start: u32, end: u32) -> Window { self.collect_from(&self.final_path, start, end) }

    fn cases(&self) -> &[CaseSpec] { &self.manifest.cases }
}

type Window = BTreeMap<u32, Vec<EleOperationData>>;

fn fixture() -> &'static SessionPairsFixture {
    static FIXTURE: OnceLock<SessionPairsFixture> = OnceLock::new();
    FIXTURE.get_or_init(SessionPairsFixture::load)
}

struct CaseWindow {
    id: String,
    before: u32,
    apply: u32,
    end: u32,
}

fn case_window(case: &CaseSpec) -> CaseWindow {
    CaseWindow {
        id: case.id.clone(),
        before: case.apply_sesno - 1,
        apply: case.apply_sesno,
        end: case.restore_sesno.unwrap_or(case.apply_sesno),
    }
}

fn operation_signatures(window: &Window) -> Vec<String> {
    let mut signatures: Vec<String> = window
        .iter()
        .flat_map(|(sesno, operations)| {
            operations.iter().map(move |operation| {
                let detail = match &operation.detail {
                    EleOperationDetail::Add(element) => format!("Add:{}", element.noun),
                    EleOperationDetail::Deleted => "Deleted".to_owned(),
                    EleOperationDetail::Modified(modified) => format!(
                        "Modified:{}:children={}",
                        modified.noun,
                        modified.children_changed.is_some()
                    ),
                    EleOperationDetail::None => "None".to_owned(),
                };
                format!("{sesno}:{}:{detail}", operation.refno)
            })
        })
        .collect();
    signatures.sort_unstable();
    signatures
}

fn pdms_str(refno: RefU64) -> String { RefnoEnum::from(refno).to_pdms_str() }

fn normalize(text: &str) -> String {
    pdms_str(
        format::parse_refno(text).unwrap_or_else(|error| panic!("非法 refno {text}: {error:#}")),
    )
}

#[derive(Debug, PartialEq, Eq)]
struct ElementView {
    noun: u32,
    name: String,
    owner: String,
    children: Vec<String>,
    attrs: BTreeMap<String, String>,
}

/// 输入是数据面自己的 `EleData`（e3d-io 底座 `e3d_collector::read_ele_data` 读出来的那份，
fn element_view(ele: &EleData) -> ElementView {
    let attrs = match serde_json::to_value(ele.att_map()).expect("att_map to json") {
        serde_json::Value::Object(map) => map
            .into_iter()
            .filter(|(key, _)| !NOISY_ATTRS.contains(&key.as_str()))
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

#[derive(Debug, PartialEq, Eq)]
enum FileChange {
    Absent,
    Added,
    Deleted,
    Modified,
    Unchanged,
}

fn read_views(snapshot: &Path, refnos: &[RefU64]) -> BTreeMap<String, ElementView> {
    if refnos.is_empty() {
        return BTreeMap::new();
    }
    let schema = DirectSchema::open_from_env().expect("open the e3d template schema");
    let header = DbFileHeader::read(snapshot)
        .unwrap_or_else(|error| panic!("打开 {}: {error:#}", snapshot.display()));
    let set = open_pinned_set(&schema, snapshot, &header.db_type, header.latest_sesno())
        .unwrap_or_else(|error| panic!("钉住 {}: {error:#}", snapshot.display()));
    refnos
        .iter()
        .filter_map(|refno| {
            read_ele_data(&set, *refno)
                .unwrap_or_else(|error| {
                    panic!("读 {} 于 {}: {error:#}", pdms_str(*refno), snapshot.display())
                })
                .map(|ele| (pdms_str(*refno), element_view(&ele)))
        })
        .collect()
}

fn classify(
    before: &BTreeMap<String, ElementView>,
    after: &BTreeMap<String, ElementView>,
    refno: &str,
) -> FileChange {
    match (before.get(refno), after.get(refno)) {
        (None, None) => FileChange::Absent,
        (None, Some(_)) => FileChange::Added,
        (Some(_), None) => FileChange::Deleted,
        (Some(old), Some(new)) => {
            if old == new {
                FileChange::Unchanged
            } else {
                FileChange::Modified
            }
        }
    }
}

fn acceptable_for(net: NetOp) -> Vec<FileChange> {
    match net {
        NetOp::Added => vec![FileChange::Added],
        NetOp::Deleted => vec![FileChange::Deleted],
        NetOp::Modified => vec![FileChange::Modified],
        NetOp::Cancelled => vec![FileChange::Absent, FileChange::Unchanged],
    }
}

#[test]
fn archive_and_history_ledger_verify() {
    let fixture = fixture();
    let report = pipeline::verify_fixture(&fixture.root)
        .unwrap_or_else(|error| panic!("夹具复验失败: {error:#}"));
    assert_eq!(report.dbnum, fixture.manifest.dbnum);
    assert_eq!(report.final_sesno, fixture.manifest.final_snapshot.sesno);
    assert_eq!(report.cases, fixture.manifest.cases.len());
    assert_eq!(report.ledger_len, fixture.manifest.session_snapshots.len(), "台账条数应与 manifest 一致");
    assert!(report.probes_checked > 0, "复验必须真的跑过存在性探针");
}

#[test]
fn fixture_declares_usable_cases() {
    let fixture = fixture();
    assert!(!fixture.cases().is_empty(), "夹具 {} 没有任何案例", fixture.root.display());
    for case in fixture.cases() {
        let window = case_window(case);
        for sesno in [window.before, window.apply, window.end] {
            assert!(fixture.chain.contains(sesno), "案例 {} 需要的 sesno={sesno} 不在最终文件的会话链里", window.id);
        }
    }
}

#[test]
fn window_slices_stay_inside_their_declared_sessions() {
    let fixture = fixture();
    for case in fixture.cases() {
        let window = case_window(case);
        let collected = fixture.collect(window.apply, window.end);
        assert!(!collected.is_empty(), "案例 {} 的窗口 {}..={} 一条变更都没采到——窗口声明与录制对不上", window.id, window.apply, window.end);
        for (sesno, operations) in &collected {
            assert!((window.apply..=window.end).contains(sesno), "案例 {} 采到了窗口外的会话 {sesno}", window.id);
            assert!(
                operations.iter().all(|operation| operation.sesno == *sesno),
                "案例 {} 的 sesno={sesno} 分区里混进了别的会话: {operations:?}",
                window.id
            );
        }
    }
}

/// （有人跑了 MERGE/PURGE），这条最先红。
#[test]
fn history_from_final_matches_point_in_time_snapshots() {
    let fixture = fixture();
    let mut compared = 0usize;
    for case in fixture.cases() {
        let window = case_window(case);
        for sesno in window.apply..=window.end {
            let from_final = fixture.collect(sesno, sesno);
            let cut = fixture.cut(sesno);
            let from_cut = fixture.collect_from(&cut, sesno, sesno);
            assert_eq!(
                operation_signatures(&from_final),
                operation_signatures(&from_cut),
                "案例 {} 的会话 {sesno}：最终文件与时点快照采集结果不一致",
                window.id
            );
            compared += 1;
        }
    }
    assert!(compared > 0, "没有比较过任何时点");
}

#[test]
fn every_net_window_has_one_terminal_operation_per_refno() {
    let fixture = fixture();
    let mut windows = fixture.cases().iter().map(case_window).collect::<Vec<_>>();
    if let Some(min_apply) = windows.iter().map(|window| window.apply).min() {
        windows.push(CaseWindow {
            id: "whole-chain".into(),
            before: min_apply - 1,
            apply: min_apply,
            end: fixture.manifest.final_snapshot.sesno,
        });
    }
    for window in windows {
        let collected = fixture.collect(window.apply, window.end);
        let mut refnos = BTreeSet::new();
        for (sesno, operations) in &collected {
            assert_eq!(*sesno, window.end, "案例 {}：终态操作必须统一挂到窗口右端", window.id);
            for operation in operations {
                assert!(refnos.insert(operation.refno), "案例 {}：{} 在净窗口里出现多个终态操作", window.id, operation.refno);
            }
        }
        assert_eq!(operation_signatures(&collected).len(), refnos.len(), "案例 {}：每个 refno 必须恰好一个终态", window.id);
    }
}

#[test]
fn net_folding_matches_the_declared_expectations() {
    let fixture = fixture();
    let mut asserted = 0usize;
    for case in fixture.cases() {
        let Some(expected) = case.expected.as_ref().filter(|e| !e.net_window.is_empty()) else {
            continue;
        };
        let window = case_window(case);
        let folded: BTreeMap<String, NetOp> =
            merge_net_changes(&fixture.collect(window.apply, window.end))
                .into_iter()
                .map(|change| (change.refno, change.net))
                .collect();
        for expectation in &expected.net_window {
            let refno = normalize(&expectation.refno);
            let actual = folded.get(&refno).unwrap_or_else(|| {
                panic!("案例 {} 声明 {refno} 的净变化为 {}，但折叠结果里根本没有它：{folded:?}", window.id, expectation.net)
            });
            let actual_text = serde_json::to_value(actual)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_else(|| format!("{actual:?}"));
            assert_eq!(actual_text, expectation.net, "案例 {} 的 {refno} 净变化与台账不符", window.id);
            asserted += 1;
        }
    }
    assert!(asserted > 0, "夹具里没有任何 expected.net_window——净折叠这条断言空转了");
}

#[test]
fn snapshot_diff_corroborates_the_net_result() {
    let fixture = fixture();
    let mut checked = 0usize;
    for case in fixture.cases() {
        let window = case_window(case);
        let folded = merge_net_changes(&fixture.collect(window.apply, window.end));
        let mut wanted: BTreeSet<String> = folded.iter().map(|change| change.refno.clone()).collect();
        for element in &case.elements {
            wanted.insert(normalize(&element.refno));
        }
        let refnos: Vec<RefU64> = wanted
            .iter()
            .map(|text| format::parse_refno(text).expect("normalized refno"))
            .collect();
        let before = read_views(&fixture.cut(window.before), &refnos);
        let after = read_views(&fixture.cut(window.end), &refnos);
        for change in &folded {
            let observed = classify(&before, &after, &change.refno);
            let acceptable = acceptable_for(change.net);
            assert!(
                acceptable.contains(&observed),
                "案例 {}：{} 的净变化是 {:?}，但 sesno {}→{} 的文件差分是 {observed:?}\
                 （可接受：{acceptable:?}）",
                window.id,
                change.refno,
                change.net,
                window.before,
                window.end
            );
            checked += 1;
        }
    }

    assert!(checked > 0, "差分 oracle 一个 refno 都没核对到");
}

#[test]
fn frozen_snapshot_accepts_same_file_growth_and_rejects_same_sesno_replacement() {
    let fixture = fixture();
    let work = tempfile::Builder::new().prefix("snapshot-generation-").tempdir().expect("snapshot tempdir");
    use aios_database::data_interface::e3d_collector::collect_net_window;
    use aios_database::data_interface::frozen_source::FrozenSource;
    let append_path = work.path().join("append-db");
    fs::copy(fixture.cut(25), &append_path).expect("seed sesno 25");
    let append_token = FrozenSource::capture(&append_path).expect("freeze sesno 25");
    assert_eq!(append_token.target_sesno(), 25);
    fs::write(&append_path, fs::read(fixture.cut(26)).expect("read sesno 26")).expect("advance same file to sesno 26");
    let reopened = append_token.reopen_verified().expect("same file generation may grow");
    assert_eq!(reopened.target_sesno(), 25, "verified reopen must preserve the frozen target instead of adopting latest");
    collect_net_window(&reopened, 25..=25, reopened.db_type()).expect("collect the frozen target after same-file growth");
    let replace_path = work.path().join("replace-db");
    let replacement = work.path().join("replacement-db");
    fs::copy(fixture.cut(25), &replace_path).expect("seed original sesno 25");
    fs::copy(fixture.cut(25), &replacement).expect("seed replacement with same sesno");
    let replace_token = FrozenSource::capture(&replace_path).expect("freeze original");
    fs::remove_file(&replace_path).expect("unlink original path");
    fs::rename(&replacement, &replace_path).expect("install same-sesno replacement");
    let error = replace_token.reopen_verified().err().expect("same sesno replacement must fail stable identity verification");
    assert!(error.to_string().contains("文件身份"), "{error:#}");
}
