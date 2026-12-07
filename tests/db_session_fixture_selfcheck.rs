//! 阶段一验收（docs/plans/2026-08-12-db8000-session-snapshot-fixture-test-plan.md §1）：
//! 通用切割模块对既有 issue-019 夹具做重放自检。
//! 验收标准原文：「对现存 issue-019 zip 里的 final 文件运行新工具，能切出
//! 「任意历史可从最终文件精确还原」对真实 db8000 会话链成立。
//! 离线、零外部依赖，与 CI 现跑的 `db8000_two_delete_fixture` 用同一份夹具：
//! `cargo test --test db_session_fixture_selfcheck -- --nocapture`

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

// 合成录制单与夹具根，与阶段三回归（db8000_session_pairs）共用一份。
#[path = "common/issue019_recording.rs"]
#[allow(dead_code)]
mod issue019_recording;

use aios_database::data_interface::db_file_header::snapshot_presence;
use issue019_recording::{issue019_fixture_root as fixture_root, issue019_recording};
use std::fs;
use std::path::Path;

#[test]
fn generic_cutter_replays_issue019_snapshots_byte_for_byte() {
    let fixture = issue019::verify_and_extract(&fixture_root()).expect("verify issue-019 fixture");
    let final_path = fixture.path_for_role("parent_deleted").expect("final snapshot path");
    let final_bytes = fs::read(&final_path).expect("read final snapshot");
    let chain = session_cut::session_chain(&final_bytes).expect("walk session chain");
    assert_eq!(chain.latest_sesno, fixture.manifest.window.end_sesno, "final 头指针必须指向窗口末会话");
    let temp = tempfile::tempdir().expect("tempdir");
    let mut probes_checked = 0usize;
    for spec in &fixture.manifest.snapshots {
        let cut = chain.cut_for(spec.sesno).expect("台账 sesno 必须在会话链里");
        let out = temp.path().join(format!("sesno-{:03}", spec.sesno));
        session_cut::write_snapshot(&final_bytes, cut, &out).expect("cut snapshot");

        // 存在性探针沿用 issue-019 manifest 里逐快照声明的元素终态（e3d-io 活索引）。
        let refnos: Vec<_> = spec
            .elements
            .iter()
            .map(|element| format::parse_refno(&element.refno).expect("manifest refno"))
            .collect();
        let found = snapshot_presence(&out, &refnos).expect("open cut snapshot");
        assert_eq!(found.sesno, spec.sesno, "sesno {} 的切割快照打开后必须坐在自己的会话上", spec.sesno);
        for element in &spec.elements {
            let refno = format::parse_refno(&element.refno).expect("manifest refno");
            assert_eq!(
                found.contains(&refno),
                element.present,
                "sesno {} 上 {}（{}）的存在性与台账不符",
                spec.sesno,
                element.refno,
                element.noun
            );
            probes_checked += 1;
        }
        assert_eq!(fs::metadata(&out).expect("stat cut").len(), spec.bytes, "sesno {} 现切大小必须与台账一致", spec.sesno);
        assert_eq!(
            archive_util::sha256_file(&out).expect("hash cut"),
            spec.sha256,
            "sesno {} 现切 SHA256 必须与 issue-019 台账一致——历史还原对账失败",
            spec.sesno
        );
    }
    assert!(probes_checked >= 9, "存在性探针只跑了 {probes_checked} 条");
}

/// db8000 会话链，pack 的每一步（切最终文件、切台账、验证闸、打包、复验）
#[test]
fn pack_builds_a_verifiable_fixture_matching_the_recorded_ledger() {
    let fixture = issue019::verify_and_extract(&fixture_root()).expect("verify issue-019 fixture");
    let source = fixture.path_for_role("parent_deleted").expect("final snapshot path");
    let work = tempfile::tempdir().expect("tempdir");
    let recording = work.path().join("recording.json");
    fs::write(&recording, issue019_recording()).expect("write recording");
    let out = work.path().join("issue-019-repacked");
    let report = pipeline::pack(Some(&source), &recording, &out, Some(8000), false)
        .expect("pack must produce a fixture that passes verification");
    assert_eq!(report.dbnum, 8000);
    assert_eq!(report.final_sesno, 26);
    assert_eq!(report.cases, 2);
    assert_eq!(report.ledger_len, 3, "台账应为 sesno 24/25/26");
    assert_eq!(report.probes_checked, 4, "四条存在性探针必须都跑过");
    assert!(out.join("manifest.json").is_file());
    assert!(out.join("SHA256SUMS").is_file());
    assert!(out.join("db8000-sesno24-26.zip").is_file());
    assert!(!out.join("cuts").exists(), "历史切割不得入库");
    assert!(!out.join("final").exists(), "最终文件明文不得入库（只在 zip 里）");
    let manifest = read_manifest(&out);
    for spec in &manifest.session_snapshots {
        let recorded = fixture
            .manifest
            .snapshots
            .iter()
            .find(|snapshot| snapshot.sesno == spec.sesno)
            .unwrap_or_else(|| panic!("issue-019 台账里没有 sesno {}", spec.sesno));
        assert_eq!(spec.sha256, recorded.sha256, "sesno {} 的台账散列与 issue-019 独立录制的不符", spec.sesno);
        assert_eq!(spec.bytes, recorded.bytes, "sesno {} 大小不符", spec.sesno);
    }

    let mut tampered = manifest;
    let victim = &mut tampered.session_snapshots[0];
    victim.sha256 = flip_last_hex(&victim.sha256);
    fs::write(out.join("manifest.json"), serde_json::to_vec_pretty(&tampered).expect("serialize tampered manifest"))
    .expect("write tampered manifest");
    let error = pipeline::verify_fixture(&out).expect_err("篡改台账后复验必须失败");
    assert!(error.to_string().contains("历史还原对账失败"), "失败原因应指向现切对账: {error:#}");
}

#[test]
fn inspect_reports_the_whole_session_chain() {
    let fixture = issue019::verify_and_extract(&fixture_root()).expect("verify issue-019 fixture");
    let final_path = fixture.path_for_role("parent_deleted").expect("final snapshot path");
    let report = pipeline::inspect(&final_path).expect("inspect final snapshot");
    assert_eq!(report.latest_sesno, 26);
    for sesno in [24, 25, 26] {
        assert!(report.sesnos.contains(&sesno), "会话链应含 sesno {sesno}: {:?}", report.sesnos);
    }
    assert!(
        report.sesnos.windows(2).all(|pair| pair[0] < pair[1]),
        "sesno 必须升序，录制脚本按相邻差判进度: {:?}",
        report.sesnos
    );
    let baseline = fixture.path_for_role("baseline").expect("baseline path");
    assert_eq!(pipeline::inspect(&baseline).expect("inspect baseline").latest_sesno, 24);
}

/// 给 `scripts/e3d/db8000_recording_cases.json` 的案例编号，`plan_cases` 必须接受。
#[test]
fn recording_manifest_survives_the_sesno_assignment_it_will_get() {
    let repo = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(repo.join("scripts/e3d/db8000_recording_cases.json")).expect("read db8000_recording_cases.json"),
    )
    .expect("parse recording case manifest");
    let cases = manifest["cases"].as_array().expect("cases array");
    assert!(!cases.is_empty(), "清单里没有案例");

    // 与 Record-Db8000SessionChain.ps1 同一套分配：每条腿推进一个会话。
    let baseline = 210u32;
    let mut next = baseline;
    let mut planned = Vec::new();
    for case in cases {
        let id = case["id"].as_str().expect("案例缺 id").to_owned();
        for key in ["apply_macro", "restore_macro"] {
            if let Some(path) = case[key].as_str() {
                assert!(repo.join(path).is_file(), "案例 {id} 的 {key} 指向不存在的宏: {path}");
            }
        }
        next += 1;
        let apply_sesno = next;
        let restore_sesno = case["restore_macro"].as_str().map(|_| {
            next += 1;
            next
        });
        let declared: std::collections::BTreeSet<&str> = case["elements"]
            .as_array()
            .expect("elements array")
            .iter()
            .map(|element| element["name"].as_str().expect("元素缺 name"))
            .collect();
        assert!(!declared.is_empty(), "案例 {id} 没有声明任何元素");
        let mut expected = Vec::new();
        for net in case["expected_net"].as_array().into_iter().flatten() {
            let element = net["element"].as_str().expect("expected_net 缺 element");
            assert!(declared.contains(element), "案例 {id} 的 expected_net 指向未声明的元素 {element}（声明的是 {declared:?}）");
            expected.push(format::NetExpectation {
                refno: "24384/1".to_owned(), // 占位：真值录制时回读
                net: net["net"].as_str().expect("expected_net 缺 net").to_owned(),
            });
        }
        planned.push(format::CaseSpec {
            id,
            apply_sesno,
            restore_sesno,
            refs: Default::default(),
            elements: case["elements"]
                .as_array()
                .expect("elements array")
                .iter()
                .map(|element| format::CaseElementState {
                    refno: "24384/1".to_owned(), // 同上，占位
                    noun: element["noun"].as_str().expect("元素缺 noun").to_owned(),
                    before_apply: element["before_apply"].as_bool().expect("缺 before_apply"),
                    after_apply: element["after_apply"].as_bool().expect("缺 after_apply"),
                    after_restore: element["after_restore"].as_bool(),
                })
                .collect(),
            expected: (!expected.is_empty()).then(|| format::CaseExpected {
                net_window: expected,
            }),
        });
    }

    let plan = format::plan_cases(baseline, &planned).expect("清单按录制时的 sesno 分配必须能推出合法执行计划");
    assert_eq!(plan.final_sesno, next, "推导出的 final 应当是最后一条腿的会话");
    assert!(plan.ledger.len() >= planned.len(), "台账 {:?} 比案例数还少", plan.ledger);
}

fn read_manifest(root: &Path) -> format::SessionFixtureManifest {
    serde_json::from_slice(&fs::read(root.join("manifest.json")).expect("read manifest"))
        .expect("parse manifest")
}

fn flip_last_hex(digest: &str) -> String {
    let (head, last) = digest.split_at(digest.len() - 1);
    let flipped = if last == "0" { "1" } else { "0" };
    format!("{head}{flipped}")
}
