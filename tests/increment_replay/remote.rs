//! Opt-in two-host acceptance. Only the remote temporary copy is cut. Files are
//! verified before the local watcher sees a complete, in-place session update.
use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::os::unix::fs::MetadataExt;
use std::process::Command;
use std::time::Instant;

struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn hash(path: &Path) -> String {
    let mut input = fs::File::open(path).unwrap();
    let mut digest = Sha256::new();
    std::io::copy(&mut input, &mut digest).unwrap();
    hex::encode(digest.finalize())
}

fn snapshot(
    env: &Env,
    source: &Path,
    db: u32,
    seq: u32,
    first: bool,
    evidence: &Path,
    pinned: &mut BTreeMap<u32, String>,
) -> Value {
    let stage = tempfile::tempdir_in(evidence).unwrap();
    let bytes = stage.path().join("input");
    let mut cmd = Command::new(super::harness::python_exe());
    cmd.arg("-B")
        .arg(repo().join("scripts/replay/remote_ams.py"))
        .arg("--tool")
        .arg(&env.fixture_exe)
        .arg("--out")
        .arg(&bytes)
        .arg("--db")
        .arg(db.to_string())
        .arg("--session")
        .arg(seq.to_string());
    if let Some(expected) = pinned.get(&db) {
        cmd.arg("--expected").arg(expected);
    }
    let result = cmd
        .env_remove("AIOS_REPLAY_TICKET_FILE")
        .env_remove("PLANT_SITE_TICKET_SECRET")
        .output()
        .expect("启动远程取样工具");
    assert!(
        result.status.success(),
        "远端取样失败 db={db} seq={seq}，检查 SSH、项目、会话链及终稿漂移：{}",
        String::from_utf8_lossy(&result.stderr)
            .lines()
            .last()
            .unwrap_or("no error detail")
    );
    let meta: Value =
        serde_json::from_slice(&fs::read(bytes.join(format!("{db}.json"))).unwrap()).unwrap();
    let incoming = bytes.join(format!("ams{db}_0001"));
    assert_eq!(meta["dbnum"], db);
    assert_eq!(meta["target"], seq);
    let head = meta["source_sha256"].as_str().unwrap();
    assert_eq!(
        pinned.entry(db).or_insert_with(|| head.to_owned()).as_str(),
        head
    );
    assert_eq!(meta["sha256"], hash(&incoming));
    let before = if first {
        None
    } else {
        Some(aios_e3d_record::db_file_header::latest_sesno(source).unwrap())
    };
    if let Some(old) = before {
        assert!(old < seq, "不允许覆盖同版或倒退");
    }
    let old_inode = before.map(|_| fs::metadata(source).unwrap().ino());
    let report = run_fixture_tool(
        &env.fixture_exe,
        &[
            if first { "replay-init" } else { "replay-step" }.into(),
            "--source".into(),
            incoming.display().to_string(),
            "--to".into(),
            seq.to_string(),
            if first { "--out" } else { "--work" }.into(),
            source.display().to_string(),
        ],
    );
    assert_eq!(report["header_sesno_after"], seq);
    assert_eq!(report["from_sesno"], json!(before));
    if let Some(inode) = old_inode {
        assert_eq!(fs::metadata(source).unwrap().ino(), inode, "工作文件被替换");
    }
    assert_eq!(meta["sha256"], hash(source), "Mac 上位文件与服务器快照不符");
    eprintln!(
        "[remote] db={db} seq={seq} bytes={} transfer_s={}",
        meta["bytes"], meta["transfer_s"]
    );
    meta
}

fn open(env: &Env, dir: &Path) -> Service {
    fs::create_dir(dir).unwrap();
    let http = free_port();
    let mut rpc = free_port();
    while http == rpc {
        rpc = free_port();
    }
    let config = dir.join("DbOption.toml");
    let project = super::case::ProjectSpec {
        name: "AvevaMarineSample".into(),
        code: 1516,
        mdb: "ALL".into(),
        catalogue_project_priority: vec![
            "AvevaMarineSample".into(),
            "AvevaCatalogue".into(),
            "ZDJ".into(),
        ],
    };
    derive_config(
        &env.base_config,
        &config,
        &env.project_root,
        http,
        rpc,
        &[1112, 7998],
        Some(&project),
        &BTreeMap::new(),
    );
    let mut count = 0;
    let text = fs::read_to_string(&config)
        .unwrap()
        .lines()
        .map(|l| {
            if l.split('=').next().unwrap_or("").trim() == "e3d_version" {
                count += 1;
                "e3d_version = \"e3d210\""
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(count, 1);
    assert!(
        text.lines().any(|line| {
            let Some((key, value)) = line.split_once('=') else {
                return false;
            };
            key.trim() == "model_regen_execution_group"
                && value.split('#').next().unwrap().trim() == "16"
        }),
        "双库用例必须用默认的 16 根分组"
    );
    fs::write(&config, text).unwrap();
    let mut service = Service::start(env, dir, http, rpc, &BTreeMap::new());
    service.wait_for_health("远端回放", "服务未就绪");
    service
}

fn synced(svc: &mut Service, db: u32, seq: u32, prior: &BTreeSet<String>) -> Value {
    let start = Instant::now();
    let timeout = Duration::from_secs(1200);
    svc.wait_in_sync(db, seq, timeout, "remote");
    let task = svc
        .wait_terminal_task_for_intent(
            db,
            seq,
            Some("apply_window"),
            Duration::from_secs(120),
            "remote",
        )
        .expect("缺少写入后的增量任务");
    assert_eq!(task["state"], "succeeded");
    assert_eq!(task["start_sesno"], seq, "期望逐次保存窗口");
    assert_eq!(task["end_sesno"], seq);
    assert!(
        !prior.contains(task["task_id"].as_str().unwrap()),
        "旧回执不能证明新窗口成功"
    );
    let status = svc.dbnum_row(db).unwrap();
    for field in ["file_latest_sesno", "applied_sesno", "model_sesno"] {
        assert_eq!(status[field], seq, "db={db} {field}");
    }
    let units = task["result"]["units"].as_array().expect("缺少单元回执");
    let expected = match (db, seq) {
        (1112, 721) => 2,
        (7998, 204 | 205) => 1,
        (7998, 206) => 0,
        _ => panic!("非预期回放窗口"),
    };
    assert_eq!(units.len(), expected);
    if db == 7998 && expected == 1 {
        assert_eq!(units[0]["root_refno"], EQUIPMENT);
    }
    json!({"dbnum":db,"target":seq,"state":task["state"],"task_id":task["task_id"],
        "from":task["start_sesno"],"units":units.len(),"file":status["file_latest_sesno"],
        "applied":status["applied_sesno"],"model":status["model_sesno"],"wait_ms":start.elapsed().as_millis()})
}

const EQUIPMENT: &str = "24382/1135";
const PANEL: &str = "17496/161404";
const SAMPLES: [&str; 5] = [
    "17496/161390",
    PANEL,
    "17496/54994",
    "17496/54793",
    EQUIPMENT,
];

fn verify_box(svc: &Service, seq: u32) {
    let items = svc
        .records_items(EQUIPMENT)
        .map(|p| p.1)
        .unwrap_or_default();
    if seq == 203 || seq == 206 {
        assert!(items.is_empty());
        assert_eq!(svc.store_rows_under(EQUIPMENT), 0);
        assert!(svc.store_room_edges_under(EQUIPMENT).is_empty());
        if seq == 206 {
            assert!(svc.previous_member_residue(EQUIPMENT).is_empty());
        }
        return;
    }
    assert_eq!(items.len(), 1);
    let row = &items[0];
    assert_eq!(row["refno"], "24382_1136");
    assert_eq!(row["generic"], "BOX");
    let (scale, pos) = match seq {
        204 => ([1000., 800., 600.], [1000., 2000., 500.]),
        205 => ([1500., 800., 600.], [2500., 3000., 800.]),
        _ => panic!("unexpected session"),
    };
    assert_eq!(row["insts"][0]["transform"]["scale"], json!(scale));
    assert_eq!(row["world_trans"]["translation"], json!(pos));
    assert_eq!(svc.store_rows_under(EQUIPMENT), 1);
}

struct State {
    rooms: RoomTables,
    members: Vec<Value>,
    records: BTreeMap<String, Vec<Value>>,
    views: Vec<Value>,
}

fn collect(service: &mut Service) -> State {
    service.wait_startup_settled(Duration::from_secs(600), "remote");
    service.wait_rooms_settled(Duration::from_secs(600), "remote");
    for (db, seq) in [(1112, 721), (7998, 206)] {
        service.wait_in_sync(db, seq, Duration::from_secs(60), "remote");
    }
    verify_box(service, 206);
    let records: BTreeMap<_, _> = SAMPLES
        .into_iter()
        .map(|root| {
            (
                root.to_string(),
                service.records_items(root).map(|v| v.1).unwrap_or_default(),
            )
        })
        .collect();
    assert!(!records[PANEL].is_empty());
    let mut members = service.store_rows("SELECT VALUE record::id(in) FROM inst_relate;");
    members.sort_by_cached_key(Value::to_string);
    assert!(!members.is_empty());
    let rooms = service.room_tables();
    assert!(
        rooms
            .get("room_relate")
            .is_some_and(|edges| !edges.is_empty())
    );
    let mut views = Vec::new();
    for (db, a, b) in [(1112u32, 720u32, 721u32), (7998, 203, 206)] {
        for view in ["saves", "net"] {
            let data = service
                .get(&format!(
                    "increment-view?dbnum={db}&view={view}&a={a}&b={b}&limit=200"
                ))
                .unwrap();
            assert_eq!(data["a"], a);
            assert_eq!(data["b"], b);
            assert_eq!(data["dbnum"], db);
            assert!(data["next_cursor"].is_null());
            if view == "saves" {
                assert_eq!(data["saves"]["checked"], b - a);
                assert_eq!(data["saves"]["total"], b - a);
                assert!(!data["items"].as_array().unwrap().is_empty());
            }
            views.push(json!({"items":data["items"],"saves":data["saves"]}));
        }
    }
    State {
        rooms,
        members,
        records,
        views,
    }
}

#[test]
#[ignore = "需要只读 SSH 源、专用影子工程和本机 RocksDB"]
fn ams_dual_site() {
    let env = environment().expect("独立影子工程和本机可执行文件");
    assert!(env.project_root.join(".increment-shadow").is_file());
    assert_eq!(env.project_root.canonicalize().unwrap(), env.project_root);
    let output =
        PathBuf::from(std::env::var_os("AIOS_REPLAY_EVIDENCE").expect("指定新的仓库外证据目录"));
    for key in ["AIOS_REPLAY_SSH_HOST", "AIOS_REPLAY_REMOTE_CONFIG"] {
        assert!(
            std::env::var(key).is_ok_and(|v| !v.is_empty()),
            "需要设置 {key}"
        );
    }
    let _lock = tempfile::Builder::new()
        .prefix("remote-lock-")
        .tempfile_in(&env.project_root)
        .unwrap()
        .persist_noclobber(env.project_root.join(".increment-acceptance.lock"))
        .expect("影子工程正在验收");
    let _release = Lock(env.project_root.join(".increment-acceptance.lock"));
    assert!(output.is_absolute() && !output.exists());
    let parent = output.parent().unwrap().canonicalize().unwrap();
    assert!(!parent.starts_with(repo()) && !parent.starts_with(&env.project_root));
    fs::create_dir(&output).unwrap();
    let dir = output.canonicalize().unwrap();
    assert!(!dir.starts_with(repo()) && !dir.starts_with(&env.project_root));
    let stage = tempfile::tempdir_in(&dir).unwrap();
    let mut guards = Vec::new();
    let mut pinned = BTreeMap::new();
    let mut paths = BTreeMap::new();
    let mut transfers = Vec::new();
    let mut steps = Vec::new();
    let mut originals = BTreeMap::new();
    for (db, seq) in [(1112, 720), (7998, 203)] {
        let rel = format!("AvevaMarineSample/ams000/ams{db}_0001");
        let path = env.project_root.join(&rel);
        assert_eq!(path.canonicalize().unwrap(), path);
        assert_eq!(fs::metadata(&path).unwrap().nlink(), 1);
        originals.insert(path.clone(), hash(&path));
        guards.push(ShadowFileRestoreGuard::guard(&env.project_root, &rel));
        assert!(!path.exists());
        transfers.push(snapshot(
            &env,
            &path,
            db,
            seq,
            true,
            stage.path(),
            &mut pinned,
        ));
        paths.insert(db, path);
    }
    let mut live = open(&env, &stage.path().join("ingest"));
    for (db, seq) in [(1112, 720), (7998, 203)] {
        live.wait_in_sync(db, seq, Duration::from_secs(1200), "remote init");
    }
    live.wait_startup_settled(Duration::from_secs(600), "remote init");
    verify_box(&live, 203);
    assert!(live.records_items(PANEL).is_none_or(|v| v.1.is_empty()));
    for batch in [
        &[(1112, 721), (7998, 204)][..],
        &[(7998, 205)][..],
        &[(7998, 206)][..],
    ] {
        let mut pending = Vec::new();
        for &(db, seq) in batch {
            if seq == 206 {
                live.remember_deletion_members(&[EQUIPMENT.to_owned()]);
            }
            let before = live.task_ids(db);
            transfers.push(snapshot(
                &env,
                &paths[&db],
                db,
                seq,
                false,
                stage.path(),
                &mut pinned,
            ));
            pending.push((db, seq, before, Instant::now()));
        }
        for (db, seq, before, written) in pending {
            let mut row = synced(&mut live, db, seq, &before);
            row["observed_after_write_ms"] = json!(written.elapsed().as_millis());
            if db == 7998 {
                verify_box(&live, seq);
            }
            if db == 1112 {
                assert!(!live.records_items(PANEL).unwrap().1.is_empty());
            }
            steps.push(row);
            fs::write(
                dir.join("progress.json"),
                serde_json::to_vec_pretty(&json!({"steps":steps,"transfers":transfers})).unwrap(),
            )
            .unwrap();
        }
    }
    let state = collect(&mut live);
    drop(live);
    let mut fresh = open(&env, &stage.path().join("fresh"));
    for (db, seq) in [(1112, 721), (7998, 206)] {
        fresh.wait_in_sync(db, seq, Duration::from_secs(1200), "remote fresh");
    }
    let reference = collect(&mut fresh);
    drop(fresh);
    assert!(
        state.members == reference.members,
        "模型成员多重集与新库不符"
    );
    assert!(
        state.views == reference.views,
        "增量和重新初始化的历史查询不同"
    );
    let diff = room_tables_differ(&state.rooms, &reference.rooms, ROOM_TABLE_TOLERANCE);
    if !diff.is_empty() {
        panic!("房间关系不一致：{diff:?}");
    }
    for (k, v) in &state.records {
        assert_eq!(records_differ(v, &reference.records[k], 1e-6), None, "{k}");
    }
    drop(guards);
    for (path, h) in originals {
        assert_eq!(hash(&path), h);
    }
    let rooms: BTreeMap<_, _> = state.rooms.iter().map(|(k, v)| (k, v.len())).collect();
    let counts: BTreeMap<_, _> = state.records.iter().map(|(k, v)| (k, v.len())).collect();
    let receipt = json!({
        "passed": true, "restored": true, "group_override": false,
        "members": state.members.len(), "rooms": rooms, "sample_records": counts,
        "members_equal": true, "rooms_equal": true, "geometry_equal": true, "views_equal": true,
        "deleted_root_cleared": true, "model_regen_execution_group": 16,
        "views": state.views.len(), "steps": steps, "transfers": transfers
    });
    fs::write(
        dir.join("result.json"),
        serde_json::to_vec_pretty(&receipt).unwrap(),
    )
    .unwrap();
}
