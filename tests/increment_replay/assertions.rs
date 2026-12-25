use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::case::{Case, HealthExpect, OtherDbTaskExpect, Restart, Step};
use crate::harness::{RoomRow, RoomTables, Service, read_service_logs, repo};

fn room_nums(value: Option<&Value>) -> Option<BTreeSet<String>> {
    let items = value?.as_array()?;
    Some(
        items
            .iter()
            .filter_map(|item| item.get("room_num").and_then(Value::as_str))
            .map(str::to_string).collect(),
    )
}

pub fn record_identity(item: &Value) -> String {
    let refno = item.get("refno").map(Value::to_string).unwrap_or_default();
    let tube = item
        .get("tube")
        .filter(|tube| !tube.is_null())
        .map(Value::to_string).unwrap_or_default();
    if refno.is_empty() {
        item.to_string()
    } else {
        format!("{refno}|{tube}")
    }
}

const ROTATION_TOLERANCE_CAP: f64 = 1e-2;
const SCALE_TOLERANCE_CAP: f64 = 1e-2;

fn json_differs(a: &Value, b: &Value, tolerance: f64, path: &str) -> Option<String> {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            let (x, y) = (x.as_f64().unwrap_or(f64::NAN), y.as_f64().unwrap_or(f64::NAN));
            ((x - y).abs() > tolerance || x.is_nan() != y.is_nan())
                .then(|| format!("{path}: {x} vs {y}"))
        }
        (Value::Array(xs), Value::Array(ys)) => {
            if xs.len() != ys.len() {
                return Some(format!("{path}: 长度 {} vs {}", xs.len(), ys.len()));
            }
            xs.iter()
                .zip(ys)
                .enumerate()
                .find_map(|(i, (x, y))| json_differs(x, y, tolerance, &format!("{path}[{i}]")))
        }
        (Value::Object(xs), Value::Object(ys)) => {
            if xs.len() != ys.len() || xs.keys().any(|k| !ys.contains_key(k)) {
                return Some(format!("{path}: 键集 {:?} vs {:?}", xs.keys().collect::<Vec<_>>(), ys.keys().collect::<Vec<_>>()));
            }
            xs.iter().find_map(|(k, x)| {
                let path = format!("{path}.{k}");
                match (k.as_str(), quaternion(x), quaternion(&ys[k])) {
                    ("rotation", Some(p), Some(q)) => {
                        rotation_differs(p, q, tolerance.min(ROTATION_TOLERANCE_CAP), &path)
                    }
                    ("scale", _, _) => {
                        json_differs(x, &ys[k], tolerance.min(SCALE_TOLERANCE_CAP), &path)
                    }
                    _ => json_differs(x, &ys[k], tolerance, &path),
                }
            })
        }
        _ => (a != b).then(|| format!("{path}: {a} vs {b}")),
    }
}

/// 四个数的数组（`[x, y, z, w]`）读成四元数；不是就 `None`，照普通数组逐个比。
fn quaternion(value: &Value) -> Option<[f64; 4]> {
    let items = value.as_array().filter(|items| items.len() == 4)?;
    let mut q = [0.0; 4];
    for (slot, item) in q.iter_mut().zip(items) {
        *slot = item.as_f64()?;
    }
    Some(q)
}

fn rotation_differs(p: [f64; 4], q: [f64; 4], tolerance: f64, path: &str) -> Option<String> {
    let gap = |sign: f64| {
        p.iter()
            .zip(&q)
            .map(|(a, b)| (a - sign * b).abs())
            .fold(0.0, f64::max)
    };
    let worst = gap(1.0).min(gap(-1.0));
    (worst > tolerance).then(|| format!("{path}: {p:?} vs {q:?}（不分符号，分量最大差 {worst}）"))
}

pub(super) fn same_world_rotation(a: &Value, b: &Value) -> bool {
    match (quaternion(a), quaternion(b)) {
        (Some(left), Some(right)) => rotation_differs(left, right, 1e-6, "world_trans_d.rotation").is_none(),
        _ => false,
    }
}

#[test]
fn world_rotation_accepts_roundoff_and_sign_but_rejects_another_orientation() {
    let a = serde_json::json!([0.7372773, -0.6755902, -4.1367967e-17, 4.5145215e-17]);
    let b = serde_json::json!([-0.7372773, 0.6755902, 4.136797e-17, -4.5145215e-17]);
    assert!(same_world_rotation(&a, &b));
    assert!(!same_world_rotation(&a, &serde_json::json!([0, 0, 0, 1])));
    assert!(!same_world_rotation(&a, &Value::Null));
}

pub fn records_differ(before: &[Value], after: &[Value], tolerance: f64) -> Option<String> {
    if before.len() != after.len() {
        return Some(format!("行数 {} vs {}", before.len(), after.len()));
    }
    before.iter().zip(after).find_map(|(x, y)| {
        let (ix, iy) = (record_identity(x), record_identity(y));
        if ix != iy {
            return Some(format!("身份序列不同：{ix} vs {iy}"));
        }
        json_differs(x, y, tolerance, &format!("[{ix}]"))
    })
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        format!("{}…", text.chars().take(max).collect::<String>())
    }
}

/// 把窗口规划那一行（`window_root_plan::plan_totals_line`）拆成「键 → 数」；不是那一行回 `None`。
/// unread_attribute=… cache_stamp=…) unresolved=… cascades=… units regen=… remove=… derived=…`。
/// 任务回执里这一行前面还拼着根一级的账：`dbnum=N: window S→T roots_T=… roots_S=… touched=…
/// （2026-11-12 实测删一个 BOX 的那一窗：根一级 `regen=1`，件一级 `units regen=0 remove=1`），
pub fn parse_plan_totals(line: &str) -> Option<BTreeMap<String, u64>> {
    let candidates = line.find("candidates=")?;
    let start = line[..candidates].rfind("window ")?;
    let mut totals = BTreeMap::new();
    for token in line[start..].split_whitespace() {
        let token = token.trim_matches(|ch| matches!(ch, '(' | ')' | ':' | ','));
        let (key, value) = if let Some((key, value)) = token.split_once('=') {
            (key, value)
        } else if let Some(value) = token.strip_prefix('+') {
            ("added", value)
        } else if let Some(value) = token.strip_prefix('~') {
            ("modified", value)
        } else if let Some(value) = token.strip_prefix('-') {
            ("deleted", value)
        } else {
            continue;
        };
        if let Ok(number) = value.parse::<u64>() {
            totals.insert(key.to_string(), number);
        }
    }
    let head = &line[..start];
    if let Some(roots) = head.find("window ") {
        for token in head[roots..].split_whitespace() {
            let Some((key, value)) = token.split_once('=') else {
                continue;
            };
            let Ok(number) = value.parse::<u64>() else {
                continue;
            };
            let key = match key {
                "regen" | "delete" | "advance" | "lazy" => format!("root_{key}"),
                other => other.to_string(),
            };
            totals.insert(key, number);
        }
    }
    Some(totals)
}

const AABB_TOLERANCE_MM: f32 = 1.0;

/// `geometry_before` / `geometry_after` 两格的 `aabb` 对出来的 min / max 平移；任一格缺席或没盒就 `None`。
fn aabb_shift_of(unit: &Value) -> Option<([f32; 3], [f32; 3])> {
    let aabb = |which: &str| -> Option<[f32; 6]> {
        let values = unit.pointer(&format!("/{which}/aabb"))?.as_array()?;
        let mut out = [0f32; 6];
        for (slot, value) in out.iter_mut().zip(values) {
            *slot = value.as_f64()? as f32;
        }
        (values.len() == 6).then_some(out)
    };
    let before = aabb("geometry_before")?;
    let after = aabb("geometry_after")?;
    Some((
        [after[0] - before[0], after[1] - before[1], after[2] - before[2],],
        [after[3] - before[3], after[4] - before[4], after[5] - before[5],],
    ))
}

fn within_tolerance(actual: [f32; 3], expected: [f32; 3]) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(a, e)| (a - e).abs() <= AABB_TOLERANCE_MM)
}

/// `24384/24776` / `24384_24776` → `(24384 << 32) | 24776`，与 `store_rows_under` 同一算法。
pub fn refno_u64(root: &str) -> u64 {
    let (word1, word2) = root
        .split_once('/')
        .or_else(|| root.split_once('_'))
        .unwrap_or_else(|| panic!("refno {root:?} 不是 a/b"));
    (word1.trim().parse::<u64>().expect("refno word1") << 32)
        | word2.trim().parse::<u64>().expect("refno word2")
}

/// WARN 与只记不判的不挡。样本写在运行目录的 `budget.json`。
pub fn check_increment_budget(run_dir: &Path, case: &Case) {
    let case_name = &case.name;
    let script = repo().join("scripts/increment_budget.py");
    let out = run_dir.join("budget.json");
    let mut command = Command::new(crate::harness::python_exe());
    command
        .env_remove("AIOS_REPLAY_TICKET_FILE")
        .env_remove("PLANT_SITE_TICKET_SECRET");
    command.arg(&script).arg("collect").arg(run_dir);
    if case.registry.iter().any(|id| id == "INC-I04")
        && std::env::var("AIOS_REPLAY_CHECK_LOCAL_I04").as_deref() == Ok("1")
    {
        command.arg("--local-i04");
    }
    let output = command
        .arg("--case")
        .arg(case_name)
        .arg("--out")
        .arg(&out)
        .arg("--check")
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .output()
        .unwrap_or_else(|error| {
            panic!("[{case_name}] 跑不了 python {}：{error}。请检查 AIOS_REPLAY_PYTHON 或系统 Python 3", script.display())
        });
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "[{case_name}] 预算门没过（exit {:?}）：\n{text}样本 {}",
        output.status.code(),
        out.display()
    );
    eprint!("{text}");
}

/// INC-J01 / J02：链已经追平之后看 `/health` 的监听范围和启动复核，再 `POST /update/execute` 只勾选本库。
/// 非设计库不受勾选名单约束，回执里可能有它们的入队；这里不判 `enqueued` 为空。
pub fn assert_operator_surface(service: &Service, case: &Case) {
    let health = service
        .get("health")
        .unwrap_or_else(|| panic!("GET /health 没有 JSON"));
    let watched_nums: Vec<u64> = health
        .get("watch_dbnums")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    assert!(watched_nums.contains(&(case.dbnum as u64)), "INC-J02 /health.watch_dbnums={watched_nums:?}，期望含 {}", case.dbnum);
    let origin = health.get("watch_dbnums_origin").and_then(Value::as_str).unwrap_or("");
    assert!(origin.contains("watch_dbnums"), "INC-J02 watch_dbnums_origin={origin:?}，期望点名 watch_dbnums");
    let behind = health.pointer("/initialization/startup/reconcile/catalogue_behind_out_of_scope");
    assert!(
        behind.and_then(Value::as_array).is_some(),
        "INC-J02 启动复核没有 catalogue_behind_out_of_scope 数组：initialization={}",
        health.get("initialization").unwrap_or(&Value::Null)
    );
    assert!(health.get("catalogue_reconcile").is_some(), "INC-J02 /health 没有 catalogue_reconcile 这一格");
    let reconcile_state = match health.get("catalogue_reconcile") {
        Some(value) if value.is_null() => "null",
        Some(_) => "有",
        None => "缺",
    };
    eprintln!(
        "  [health] watch_dbnums={watched_nums:?} origin={origin} 域外落后目录={behind:?} catalogue_reconcile={reconcile_state}"
    );
    let receipt = service.post(
        "update/execute",
        serde_json::json!({ "dbnums": [case.dbnum] }),
    );
    let warning_text: Vec<String> = receipt
        .get("warnings")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    assert!(
        warning_text
            .iter()
            .any(|line| line.contains("目录版本核对已随本次执行另起任务")),
        "INC-J01 warnings 里没有目录核对句：{warning_text:?}"
    );
    assert!(
        warning_text.iter().any(|line| line.contains("监听限定")),
        "INC-J01 warnings 里没有监听限定声明：{warning_text:?}"
    );
    let unselected_nums: Vec<u64> = receipt
        .get("unselected")
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_u64).collect())
        .unwrap_or_default();
    assert!(
        receipt.get("unselected").and_then(Value::as_array).is_some(),
        "INC-J01 回执缺 unselected 数组：scanned={:?} up_to_date={:?}",
        receipt.get("scanned"),
        receipt.get("up_to_date")
    );
    assert!(
        !unselected_nums.contains(&(case.dbnum as u64)),
        "INC-J01 勾选了 {} 却出现在 unselected：{unselected_nums:?}",
        case.dbnum
    );
    // 「非空」不能无条件断言：`subset_selects` 对非 DESI（SYST / DICT / CATA …）永远放行，
    // 而影子工程根里目前只有 8000 一个 DESI（2026-10-27 实测 scanned=18 / up_to_date=18 /
    // 等 INC-H03 把第二个 dbnum 的夹具做出来，再把 `expect_unselected_non_empty` 打开。
    if case.expect_unselected_non_empty {
        assert!(
            !unselected_nums.is_empty(),
            "INC-J01 unselected 是空的：工程里应有别的 DESI 没被勾选（scanned={:?} up_to_date={:?} enqueued 长度 {:?} ）",
            receipt.get("scanned"),
            receipt.get("up_to_date"),
            receipt
                .get("enqueued")
                .and_then(Value::as_array)
                .map(|items| items.len())
        );
    }
    for key in ["scanned", "enqueued", "up_to_date", "project", "warnings"] {
        assert!(receipt.get(key).is_some(), "INC-J01 回执缺 {key}");
    }
    eprintln!(
        "  [execute] scanned={:?} up_to_date={:?} enqueued={} unselected={unselected_nums:?}",
        receipt.get("scanned"),
        receipt.get("up_to_date"),
        receipt
            .get("enqueued")
            .and_then(Value::as_array)
            .map(|items| items.len())
            .unwrap_or(0),
    );
}

/// 与 `rooms_changed` 分工：那个比回执（O3，只在回执被拍对的那一版之后才有意义），这个比库上的边。
pub fn assert_room_edges(service: &Service, step: &Step, what: &str) {
    for (root, expect) in &step.room_edges {
        let rooms = service.store_rooms_of(root);
        let mut problems = Vec::new();
        for room in &expect.present {
            if !rooms.contains(room) {
                problems.push(format!("少了 {room}"));
            }
        }
        for room in &expect.absent {
            if rooms.contains(room) {
                problems.push(format!("还留着 {room}"));
            }
        }
        if expect.exact {
            let expected: BTreeSet<String> = expect.present.iter().cloned().collect();
            let extra: Vec<&String> = rooms.difference(&expected).collect();
            if !extra.is_empty() {
                problems.push(format!("多了未预期房间 {extra:?}"));
            }
        }
        assert!(problems.is_empty(), "[{what}] 根 {root} 库上 room_relate 边对不上：{}（实读 {rooms:?}）", problems.join("、"));
        eprintln!("  [{what}] 根 {root} 库上房间边 {rooms:?}（present {:?} / absent {:?} 都对上）", expect.present, expect.absent);
    }
}

/// `rooms_equal_fresh_init` 的对拍：增量跑出来的三张房间表（`incremental`）与另一台从零初始化出来的（`fresh`）逐行比。
pub fn room_tables_differ(incremental: &RoomTables, fresh: &RoomTables, tolerance: f64) -> Vec<String> {
    const SAMPLE: usize = 6;
    fn by_identity(rows: &[RoomRow]) -> BTreeMap<&str, Vec<&RoomRow>> {
        let mut groups: BTreeMap<&str, Vec<&RoomRow>> = BTreeMap::new();
        for row in rows {
            groups.entry(row.identity.as_str()).or_default().push(row);
        }
        groups
    }
    fn close(a: &[Option<f64>], b: &[Option<f64>], tolerance: f64) -> bool {
        a.len() == b.len()
            && a.iter().zip(b).all(|pair| match pair {
                (Some(x), Some(y)) => (x - y).abs() <= tolerance,
                (None, None) => true,
                _ => false,
            })
    }
    let sample = |items: &[String]| {
        let mut text = items
            .iter()
            .take(SAMPLE)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n      ");
        if items.len() > SAMPLE {
            text.push_str(&format!("\n      ……共 {} 行", items.len()));
        }
        text
    };
    let empty: Vec<RoomRow> = Vec::new();
    let tables: BTreeSet<&str> = incremental.keys().chain(fresh.keys()).copied().collect();
    let mut problems = Vec::new();
    for table in tables {
        let ours = incremental.get(table).unwrap_or(&empty);
        let theirs = fresh.get(table).unwrap_or(&empty);
        let (ours_by, theirs_by) = (by_identity(ours), by_identity(theirs));
        let mut only_incremental = Vec::new();
        let mut only_fresh = Vec::new();
        let mut numbers_off = Vec::new();
        for (identity, rows) in &ours_by {
            let Some(other) = theirs_by.get(identity) else {
                only_incremental.extend(rows.iter().map(|row| row.identity.clone()));
                continue;
            };
            if rows.len() != other.len() {
                numbers_off.push(format!("{identity}：增量 {} 行、全新初始化 {} 行", rows.len(), other.len()));
                continue;
            }
            for (left, right) in rows.iter().zip(other) {
                if !close(&left.numbers, &right.numbers, tolerance) {
                    numbers_off.push(format!("{identity}：增量 {:?}、全新初始化 {:?}", left.numbers, right.numbers));
                }
            }
        }
        for (identity, rows) in &theirs_by {
            if !ours_by.contains_key(identity) {
                only_fresh.extend(rows.iter().map(|row| row.identity.clone()));
            }
        }
        if only_incremental.is_empty() && only_fresh.is_empty() && numbers_off.is_empty() {
            continue;
        }
        problems.push(format!(
            "{table}：增量 {} 行、全新初始化 {} 行；只在增量那边 {} 行、只在全新初始化那边 {} 行、数对不上 {} 行",
            ours.len(),
            theirs.len(),
            only_incremental.len(),
            only_fresh.len(),
            numbers_off.len()
        ));
        if !only_incremental.is_empty() {
            problems.push(format!(
                "    只在增量那边（库里多留的）：\n      {}",
                sample(&only_incremental)
            ));
        }
        if !only_fresh.is_empty() {
            problems.push(format!(
                "    只在全新初始化那边（增量没写上的）：\n      {}",
                sample(&only_fresh)
            ));
        }
        if !numbers_off.is_empty() {
            problems.push(format!(
                "    同一行、数差出 {tolerance}：\n      {}",
                sample(&numbers_off)
            ));
        }
    }
    problems
}

/// 全量重建是 `POST /api/v1/dbnums/{dbnum}/model/rebuild` 排的一条起点 0 的 `ModelOnly` 任务（ADR-079），
pub fn assert_rebuild_parity(service: &mut Service, case: &Case, what: &str) {
    let mut records_before = BTreeMap::new();
    for root in &case.rebuild_records_equal {
        let (source, items) = service
            .records_items(root)
            .unwrap_or_else(|| panic!("[{what}] 根 {root} 不在索引里，没法对拍"));
        assert!(!items.is_empty(), "[{what}] 根 {root} 重建前一行都没有（source={source}）：先让它真生成过（generate_prime / records_present）");
        eprintln!("  [{what}] 重建前根 {root}：{} 行（source={source}）", items.len());
        records_before.insert(root.clone(), items);
    }
    let mut before = BTreeMap::new();
    for root in &case.rebuild_edges_equal {
        let edges = service.store_room_edges_under(root);
        assert!(!edges.is_empty(), "[{what}] 根 {root} 名下一条 room_relate 边都没有：增量那半本该写出边，先看根名 / 房间段是否真的跑过");
        eprintln!("  [{what}] 重建前根 {root}：{} 条房间边", edges.len());
        before.insert(root.clone(), edges);
    }
    let receipt = service.post(
        &format!("dbnums/{}/model/rebuild", case.dbnum),
        serde_json::json!({}),
    );
    let task_id = receipt.get("task_id").and_then(Value::as_str).unwrap_or("").to_string();
    assert!(!task_id.is_empty(), "[{what}] model/rebuild 没回 task_id：{receipt}");
    eprintln!(
        "  [{what}] 整库重建任务 {task_id}（expected_roots={:?} state={:?}）",
        receipt.get("expected_roots"),
        receipt.get("state")
    );
    let deadline = Instant::now() + Duration::from_secs(900);
    loop {
        service.assert_alive(what);
        let task = service
            .get(&format!("tasks/{task_id}"))
            .unwrap_or_else(|| panic!("[{what}] /tasks/{task_id} 没有 JSON"));
        let state = task.get("state").and_then(Value::as_str).unwrap_or("");
        if matches!(state, "succeeded" | "failed" | "cancelled" | "partial") {
            assert_eq!(state, "succeeded", "[{what}] 整库重建任务 {task_id} 落了 {state}：{task}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "[{what}] 900 s 内整库重建任务 {task_id} 没落终态（state={state}）；日志 {}",
            service.stdout_path.display()
        );
        std::thread::sleep(Duration::from_millis(1000));
    }
    for (root, before_edges) in &before {
        let after = service.store_room_edges_under(root);
        let missing: Vec<_> = before_edges.difference(&after).cloned().collect();
        let extra: Vec<_> = after.difference(before_edges).cloned().collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "[{what}] 根 {root} 的增量边集合 != 同数据全量重建边集合（RI-12）：\n\
             只在增量有 {missing:?}\n  只在重建有 {extra:?}"
        );
        eprintln!("  [{what}] 根 {root}：增量后与全量重建后都是 {} 条房间边（逐边相等，RI-12）", after.len());
    }
    let mut problems = Vec::new();
    for (root, before_items) in &records_before {
        match service.records_items(root) {
            Some((source, after)) => {
                match records_differ(before_items, &after, case.rebuild_records_tolerance) {
                    Some(diff) => problems.push(format!(
                        "根 {root} 增量后的行与整库重建后的不同（source={source}）：{diff}"
                    )),
                    None => eprintln!(
                        "  [{what}] 根 {root}：增量后与整库重建后 {} 行逐条相等（容差 {}，source={source}）",
                        after.len(),
                        case.rebuild_records_tolerance
                    ),
                }
            }
            None => problems.push(format!("根 {root} 整库重建后不在索引里")),
        }
    }
    assert!(
        problems.is_empty(),
        "[{what}] 增量 vs 整库重建的记录对拍不过：\n{}\n日志 {}",
        problems.join("\n"),
        service.stdout_path.display()
    );
}

fn encode_query_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn task_page(service: &Service, query: &str, what: &str) -> Vec<Value> {
    let page = service
        .get(query)
        .unwrap_or_else(|| panic!("[{what}] GET /api/v1/{query} 没有 JSON"));
    page.get("tasks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| panic!("[{what}] {query} 回的不是任务页：{page}"))
}

pub fn assert_task_history(service: &Service, case: &Case, step: &Step, what: &str) {
    let root = step.history_root.as_deref().unwrap_or("");
    let rows = task_page(service, "tasks?limit=160&kind=data_batch", what);
    let task = rows
        .iter()
        .find(|row| {
            row.get("dbnum").and_then(Value::as_u64) == Some(case.dbnum as u64)
                && row.get("end_sesno").and_then(Value::as_u64) == Some(step.to as u64)
        })
        .cloned()
        .unwrap_or_else(|| {
            panic!("[{what}] /tasks?kind=data_batch 里找不到 dbnum {} 右端 {} 的批次（共 {} 条）", case.dbnum, step.to, rows.len())
        });
    let task_id = task.get("task_id").and_then(Value::as_str).unwrap_or("").to_string();
    let created_at = task.get("created_at").and_then(Value::as_str).unwrap_or("").to_string();
    assert!(!task_id.is_empty() && !created_at.is_empty(), "[{what}] 任务行缺 task_id / created_at：{task}");
    let older = task_page(
        service,
        &format!("tasks?limit=160&kind=data_batch&before={}", encode_query_component(&created_at)),
        what,
    );
    assert!(
        older
            .iter()
            .all(|row| row.get("task_id").and_then(Value::as_str) != Some(task_id.as_str())),
        "[{what}] ?before= 仍然含上界任务 {task_id}"
    );
    assert!(
        older.iter().any(|row| {
            row.get("created_at")
                .and_then(Value::as_str)
                .is_some_and(|at| at < created_at.as_str())
        }),
        "[{what}] ?before={created_at} 没有翻出更早的数据批次"
    );
    let changes = service
        .get(&format!("tasks/{task_id}/changes?limit=1000"))
        .unwrap_or_else(|| panic!("[{what}] /tasks/{task_id}/changes 没有 JSON"));
    let items = changes
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_else(|| panic!("[{what}] 变化清单不可用：{changes}"));
    let total = changes.get("total").and_then(Value::as_u64).unwrap_or(0);
    assert!(
        changes.get("end_sesno").and_then(Value::as_u64) == Some(step.to as u64),
        "[{what}] 变化清单右端不是 {}：{changes}",
        step.to
    );
    assert!(
        total >= 1
            && total == items.len() as u64
            && changes.get("truncated").and_then(Value::as_bool) != Some(true),
        "[{what}] 变化清单条数对不上：total={total} items={} truncated={:?}",
        items.len(),
        changes.get("truncated")
    );
    let mut rooted = false;
    for item in &items {
        let op = item.get("op").and_then(Value::as_str).unwrap_or("");
        let refno = item.get("refno").and_then(Value::as_str).unwrap_or("");
        assert!(!op.is_empty() && !refno.is_empty(), "[{what}] 变化条目缺 op / refno：{item}");
        if item.get("root_refno").and_then(Value::as_str) == Some(root) {
            rooted = true;
        }
    }
    assert!(rooted, "[{what}] 变化清单里没有折进根 {root} 的条目");
    eprintln!("  [{what}] 任务 {task_id} 重启后仍在，?before= 翻出 {} 条更早的，变化清单 {total} 条含根 {root}", older.len());
}

/// 只移动世界坐标和世界包围盒。身份、局部几何、旋转和缩放仍走原有逐行对拍。
pub fn translated_records_differ(
    before: &[Value],
    after: &[Value],
    shift: [f64; 3],
    tolerance: f64,
) -> Option<String> {
    if before.is_empty() {
        return Some("平移基线为空".into());
    }
    let mut expected = before.to_vec();
    for item in &mut expected {
        if item["refno"].is_null() {
            return Some("平移基线缺少 refno".into());
        }
        for path in ["/world_trans/translation", "/world_aabb/mins", "/world_aabb/maxs"] {
            let Some(coords) = item.pointer_mut(path).and_then(Value::as_array_mut)
                .filter(|v| v.len() == 3) else {
                return Some(format!("平移基线缺少三维坐标 {path}"));
            };
            for (coord, delta) in coords.iter_mut().zip(shift) {
                let Some(x) = coord.as_f64() else {
                    return Some(format!("平移基线 {path} 含非数值坐标"));
                };
                *coord = Value::from(x + delta);
            }
        }
    }
    records_differ(&expected, after, tolerance)
}

pub fn compare_with_stash(
    service: &Service,
    stash: &BTreeMap<(u32, String), Vec<Value>>,
    at: u32,
    tolerance: f64,
    translations: &BTreeMap<String, [f64; 3]>,
    what: &str,
) {
    let stashed: Vec<_> = stash
        .iter()
        .filter(|((sesno, _), _)| *sesno == at)
        .collect();
    assert!(!stashed.is_empty(), "[{what}] 没有在 sesno {at} 存过任何根的行（前面的步要带 stash_records）");
    for root in translations.keys() {
        assert!(stash.contains_key(&(at, root.clone())), "[{what}] 根 {root} 没有 sesno {at} 的平移基线");
    }
    let mut problems = Vec::new();
    for ((_, root), before) in stashed {
        let shift = translations.get(root);
        let compare = |now: &[Value]| match shift {
            Some(delta) => translated_records_differ(before, now, *delta, tolerance),
            None => records_differ(before, now, tolerance),
        };
        match service.records_items(root) {
            Some((source, now)) => match compare(&now) {
                Some(diff) => problems.push(format!(
                    "根 {root} 现在的行（source={source}）与 sesno {at} 的预期不同（平移 {shift:?}）：{diff}"
                )),
                None => eprintln!(
                    "  [{what}] 根 {root} {} 行符合 sesno {at} 基线（平移 {shift:?}，source={source}）",
                    now.len()
                ),
            },
            None => problems.push(format!("根 {root} 不在索引里，却在 sesno {at} 时有行")),
        }
    }
    assert!(
        problems.is_empty(),
        "[{what}] 与 sesno {at} 对拍不过：\n{}\n日志 {}",
        problems.join("\n"),
        service.stdout_path.display()
    );
}

pub fn is_durable_record_source(source: &str) -> bool {
    matches!(source, "model-database" | "model-memory+rocksdb-fallback")
}

pub fn restart_parity(service: &mut Service, case: &Case, to: u32, restart: &Restart, what: &str) {
    let mut before = BTreeMap::new();
    for root in &restart.records_equal {
        let (source, items) = service
            .records_items(root)
            .unwrap_or_else(|| panic!("[{what}] 根 {root} 重启前已不在索引里"));
        eprintln!("  [{what}] 重启前根 {root}：{} 行（source={source}）", items.len());
        before.insert(root.clone(), items);
    }

    service.restart(what);
    // 水位在库里：重启后立刻还是 to，不许重新初始化。
    service.wait_in_sync(case.dbnum, to, Duration::from_secs(120), what);
    let mut problems = Vec::new();
    let mut log = Vec::new();
    for root in &restart.records_equal {
        let Some((source, after)) = service.records_items(root) else {
            problems.push(format!("根 {root} 重启后不在索引里"));
            continue;
        };
        if restart.cold_read_only && (after.is_empty() || !is_durable_record_source(&source)) {
            problems.push(format!("根 {root} 未读到持久记录（source={source}，{} 行）", after.len()));
        }
        if let Some(diff) = records_differ(&before[root], &after, restart.tolerance) {
            problems.push(format!("根 {root} 重启后库上行（source={source}）与重启前不同：{diff}"));
        } else {
            log.push(format!("{root} 冷读 {} 行相等（source={source}）", after.len()));
        }
    }
    // 全部根冷读完再允许补算，避免生成一个根影响另一个根的冷读结果。
    if !restart.cold_read_only && problems.is_empty() {
        for root in &restart.records_equal {
            let first = service.post("model/generate", serde_json::json!({ "refno": root }));
            let first_status = first.get("status").and_then(Value::as_str).unwrap_or("");
            let second = service.post("model/generate", serde_json::json!({ "refno": root }));
            let second_status = second.get("status").and_then(Value::as_str).unwrap_or("");
            if !matches!(first_status, "Generated" | "AlreadyAvailable")
                || second_status != "AlreadyAvailable"
            {
                problems.push(format!(
                    "根 {root} 重启后 /model/generate → {first_status} / {second_status}，期望 Generated|AlreadyAvailable / AlreadyAvailable"
                ));
            }
            match service.records_items(root) {
                Some((source, reprimed)) => {
                    if let Some(diff) =
                        records_differ(&before[root], &reprimed, restart.reprime_tolerance)
                    {
                        problems.push(format!("根 {root} 重启 + 补常驻重算后（source={source}）与重启前不同：{diff}"));
                    } else {
                        log.push(format!(
                            "{root} 补常驻（{first_status} / {second_status}）后 {} 行相等（source={source}）",
                            reprimed.len()
                        ));
                    }
                }
                None => problems.push(format!("根 {root} 补常驻后不在索引里")),
            }
        }
    }
    for line in &log {
        eprintln!("  [{what}] {line}");
    }
    assert!(
        problems.is_empty(),
        "[{what}] 重启对拍不过：\n{}\n日志 {}",
        problems.join("\n"),
        service.stdout_path.display()
    );
    eprintln!("  [{what}] 重启对拍全过");
}

fn health_unmet(health: &Value, expect: &HealthExpect) -> Option<String> {
    if expect.present && expect.absent {
        return Some(format!("/health 的 {} 同时写了 present 和 absent，用例写错了", expect.path));
    }
    let actual = health
        .pointer(&expect.path)
        .filter(|value| !value.is_null());
    let (ok, wanted) = if expect.absent {
        (actual.is_none(), "没有这一格".to_string())
    } else if let Some(want) = &expect.eq {
        let same = match (actual.and_then(Value::as_f64), want.as_f64()) {
            (Some(a), Some(b)) => (a - b).abs() < 1e-9,
            _ => actual == Some(want),
        };
        (same, format!("等于 {want}"))
    } else if let Some(floor) = expect.ge {
        (
            actual
                .and_then(Value::as_f64)
                .is_some_and(|value| value >= floor),
            format!("不小于 {floor}"),
        )
    } else {
        (actual.is_some(), "有这一格".to_string())
    };
    (!ok).then(|| {
        format!(
            "/health 的 {} 现在是 {}，期望{wanted}",
            expect.path,
            actual.map_or_else(|| "（没有）".to_string(), Value::to_string)
        )
    })
}

/// 未返回单元清单的回执不能证明零单元、零失败或某个根未参与。
fn task_units(task: &Value, required: bool) -> Result<&[Value], String> {
    let Some(units) = task.pointer("/result/units").and_then(Value::as_array) else {
        return if required {
            Err("任务回执缺少 result.units 数组".into())
        } else {
            Ok(&[])
        };
    };
    if required {
        for (index, unit) in units.iter().enumerate() {
            if unit["root_refno"].as_str().is_none_or(|root| root.trim().is_empty())
                || !matches!(unit["status"].as_str(), Some("generated" | "failed"))
            {
                return Err(format!("result.units[{index}] 的根或状态无效"));
            }
        }
    }
    Ok(units)
}

#[test]
fn empty_unit_expectations_need_an_explicit_valid_list() {
    use serde_json::json;
    for task in [
        json!({}),
        json!({"result": {}}),
        json!({"result": {"units": null}}),
        json!({"result": {"units": {}}}),
        json!({"result": {"units": [{}]}}),
        json!({"result": {"units": [{"root_refno": "1/1"}]}}),
        json!({"result": {"units": [{"root_refno": "", "status": "generated"}]}}),
        json!({"result": {"units": [{"root_refno": "1/1", "status": "unknown"}]}}),
    ] {
        assert!(task_units(&task, true).is_err(), "{task}");
    }
    assert!(task_units(&json!({"result": {"units": []}}), true).unwrap().is_empty());
    assert!(task_units(&json!({"state": "queued"}), false).unwrap().is_empty());
    let failed = json!({"result": {"units": [{"root_refno": "1/1", "status": "failed"}]}});
    assert_eq!(task_units(&failed, true).unwrap().len(), 1);
}

fn task_brief(task: &Value) -> String {
    let text = |pointer: &str| {
        task.pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_string()
    };
    let roots: Vec<String> = task
        .pointer("/result/units")
        .and_then(Value::as_array)
        .map(|units| {
            units
                .iter()
                .filter_map(|unit| unit.get("root_refno").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    format!(
        "{} kind={} state={} intent={} 区间 {:?}..={:?} 单元 {:?}",
        text("/task_id"),
        text("/kind"),
        text("/state"),
        text("/detail/intent"),
        task.get("start_sesno").and_then(Value::as_i64),
        task.get("end_sesno").and_then(Value::as_i64),
        roots
    )
}

fn shift_close(actual: [f32; 3], expected: [f32; 3], tolerance: f32) -> bool {
    actual
        .iter()
        .zip(expected)
        .all(|(a, e)| (a - e).abs() <= tolerance)
}

pub fn assert_companion_tasks(
    service: &mut Service,
    expectations: &[OtherDbTaskExpect],
    before: &BTreeMap<u32, BTreeSet<String>>,
    stash: &BTreeMap<(u32, String), Vec<Value>>,
    what: &str,
) {
    for expect in expectations {
        let tag = format!("{what} 库 {} 上的新任务", expect.dbnum);
        let known = before.get(&expect.dbnum).cloned().unwrap_or_default();
        let wanted_intent = expect.intent_contains.as_deref().map(str::to_lowercase);
        let intent_matches = |task: &Value| match &wanted_intent {
            Some(needle) => task
                .pointer("/detail/intent")
                .and_then(Value::as_str)
                .is_some_and(|intent| intent.to_lowercase().contains(needle)),
            None => true,
        };
        let started = Instant::now();
        if expect.absent {
            let settle = Duration::from_secs(expect.timeout_secs.unwrap_or(15));
            loop {
                service.assert_alive(&tag);
                let fresh: Vec<Value> = service
                    .new_tasks(expect.dbnum, &known)
                    .into_iter()
                    .filter(|task| intent_matches(task))
                    .collect();
                assert!(
                    fresh.is_empty(),
                    "[{tag}] 不该有，却多出来了：{:?}；日志 {}",
                    fresh.iter().map(task_brief).collect::<Vec<_>>(),
                    service.stdout_path.display()
                );
                if started.elapsed() >= settle {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1000));
            }
            eprintln!("  [{tag}] 看了 {} 秒，没有多出任务（对照）", settle.as_secs());
            continue;
        }
        let timeout = Duration::from_secs(expect.timeout_secs.unwrap_or(180));
        let task = loop {
            service.assert_alive(&tag);
            let fresh = service.new_tasks(expect.dbnum, &known);
            let done = fresh.iter().rev().find(|task| {
                intent_matches(task)
                    && matches!(
                        task.get("state").and_then(Value::as_str),
                        Some("succeeded" | "failed" | "partial")
                    )
            });
            if let Some(task) = done {
                break task.clone();
            }
            assert!(
                started.elapsed() < timeout,
                "[{tag}] {timeout:?} 内没有等到一条落终态的新任务{}；这个库上新出现的：{:?}；日志 {}",
                wanted_intent
                    .as_ref()
                    .map(|needle| format!("（意图含 {needle:?}）"))
                    .unwrap_or_default(),
                fresh.iter().map(task_brief).collect::<Vec<_>>(),
                service.stdout_path.display()
            );
            std::thread::sleep(Duration::from_millis(1000));
        };
        eprintln!("  [{tag}] {}（等了 {:.1}s）", task_brief(&task), started.elapsed().as_secs_f64());
        let units = task_units(&task, expect.units_exactly.is_some())
            .unwrap_or_else(|reason| panic!("[{tag}] {reason}"));
        for unit in units {
            let shift = aabb_shift_of(unit)
                .map(|(mins, maxs)| format!(" 包围盒 min 位移 {mins:?} max 位移 {maxs:?}"))
                .unwrap_or_default();
            eprintln!(
                "  [{tag}] 单元 {} kind={} 几何差 moved/added/removed={}/{}/{} 行数 {}→{}{shift}",
                unit.get("root_refno").and_then(Value::as_str).unwrap_or("?"),
                unit.get("kind").and_then(Value::as_str).unwrap_or("regen"),
                unit.pointer("/geometry_diff/moved").unwrap_or(&Value::Null),
                unit.pointer("/geometry_diff/added").unwrap_or(&Value::Null),
                unit.pointer("/geometry_diff/removed").unwrap_or(&Value::Null),
                unit.pointer("/geometry_before/records").unwrap_or(&Value::Null),
                unit.pointer("/geometry_after/records").unwrap_or(&Value::Null),
            );
        }
        let normal = |root: &str| root.trim().trim_start_matches('=').replace('_', "/");
        let unit_of = |root: &str| {
            let root = normal(root);
            units.iter().find(|unit| {
                unit.get("root_refno")
                    .and_then(Value::as_str)
                    .is_some_and(|have| normal(have) == root)
            })
        };
        let mut problems = Vec::new();
        let state = task.get("state").and_then(Value::as_str).unwrap_or("");
        let expected_state = expect.task_state.as_deref().unwrap_or("succeeded");
        if state != expected_state {
            problems.push(format!("任务 state={state}，期望 {expected_state}"));
        }
        if let Some(expected) = &expect.units_exactly {
            let have: BTreeSet<String> = units
                .iter()
                .filter_map(|unit| unit.get("root_refno").and_then(Value::as_str))
                .map(normal).collect();
            let want: BTreeSet<String> = expected.iter().map(|root| normal(root)).collect();
            if have != want {
                problems.push(format!(
                    "交付单元的根对不上：缺 {:?}，多 {:?}",
                    want.difference(&have).collect::<Vec<_>>(),
                    have.difference(&want).collect::<Vec<_>>()
                ));
            }
        }
        for (root, kind) in &expect.unit_kinds {
            match unit_of(root) {
                Some(unit) => {
                    let actual = unit.get("kind").and_then(Value::as_str).unwrap_or("regen");
                    if actual != kind {
                        problems.push(format!("根 {root} kind={actual}，期望 {kind}"));
                    }
                }
                None => problems.push(format!("根 {root} 不在这条任务的单元里")),
            }
        }
        let tolerance = expect.aabb_tolerance.unwrap_or(AABB_TOLERANCE_MM);
        let shifts = [
            ("aabb_shift", &expect.aabb_shift, true, true),
            ("aabb_min_shift", &expect.aabb_min_shift, true, false),
            ("aabb_max_shift", &expect.aabb_max_shift, false, true),
        ];
        for (label, table, check_min, check_max) in shifts {
            for (root, expected) in table {
                let Some(unit) = unit_of(root) else {
                    problems.push(format!("根 {root} 不在这条任务的单元里（{label}）"));
                    continue;
                };
                match aabb_shift_of(unit) {
                    Some((mins, maxs)) => {
                        if (check_min && !shift_close(mins, *expected, tolerance))
                            || (check_max && !shift_close(maxs, *expected, tolerance))
                        {
                            problems.push(format!(
                                "根 {root} {label}：min 位移 {mins:?}、max 位移 {maxs:?}，期望 {expected:?}（容差 {tolerance} mm）"
                            ));
                        }
                    }
                    None => problems.push(format!(
                        "根 {root} 的回执里没有前后两只包围盒（{label}）：{:?} / {:?}",
                        unit.get("geometry_before"),
                        unit.get("geometry_after")
                    )),
                }
            }
        }
        for (root, expected) in &expect.geometry_counts {
            let Some(unit) = unit_of(root) else {
                problems.push(format!("根 {root} 不在这条任务的单元里（几何计数）"));
                continue;
            };
            let checks = [
                ("geometry_diff.moved", "/geometry_diff/moved", expected.moved),
                ("geometry_diff.added", "/geometry_diff/added", expected.added),
                ("geometry_diff.removed", "/geometry_diff/removed", expected.removed),
                ("geometry_before.records", "/geometry_before/records", expected.records_before),
                ("geometry_after.records", "/geometry_after/records", expected.records_after),
            ];
            for (label, pointer, want) in checks {
                let Some(want) = want else {
                    continue;
                };
                let actual = unit.pointer(pointer).and_then(Value::as_u64);
                if actual != Some(want) {
                    problems.push(format!("根 {root} {label}={actual:?}，期望 {want}"));
                }
            }
        }
        let warnings_text = task
            .pointer("/result/warnings")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        for needle in &expect.warnings_contain {
            if !warnings_text.contains(needle.as_str()) {
                problems.push(format!("任务回执的 warnings 里没有 {needle:?}：{}", truncate(&warnings_text, 600)));
            }
        }
        for needle in &expect.warnings_absent {
            if warnings_text.contains(needle.as_str()) {
                problems.push(format!("任务回执的 warnings 里不该有 {needle:?}"));
            }
        }
        assert!(
            problems.is_empty(),
            "[{tag}] 断言不过（{}）：\n{}\n日志 {}",
            task_brief(&task),
            problems.join("\n"),
            service.stdout_path.display()
        );
        eprintln!("  [{tag}] 断言全过");
        if let Some(at) = expect.records_equal_to_step {
            compare_with_stash(service, stash, at, expect.records_equal_tolerance.unwrap_or(0.5), &BTreeMap::new(), &tag);
        }
    }
}

pub fn health_and_log_problems(service: &mut Service, dbnum: u32, step: &Step, what: &str) -> Vec<String> {
    let mut problems = Vec::new();
    if let Some(expected) = &step.expect_model_generator {
        let actual = service.model_generator(dbnum);
        let expected = if expected == "initial" {
            service.initial_generator.as_deref().expect("初始化缺少生成器指纹")
        } else {
            expected.as_str()
        };
        if actual.as_deref() != Some(expected) {
            problems.push(format!("model_generator={actual:?}，期望 {expected}"));
        } else {
            eprintln!("  [{what}] model_generator 与预期一致");
        }
    }
    // 同一步的健康和日志检查共用截止时间。健康失败后仍查已产生的日志，
    // 避免每个缺失的关键字再消耗一轮完整超时。
    let timeout = Duration::from_secs(step.timeout_secs.unwrap_or(180));
    let deadline = Instant::now() + timeout;
    if !step.expect_health.is_empty() {
        loop {
            service.assert_alive(what);
            let health = service.get("health").unwrap_or(Value::Null);
            let unmet: Vec<String> = step
                .expect_health
                .iter()
                .filter_map(|expect| health_unmet(&health, expect))
                .collect();
            if unmet.is_empty() {
                break;
            }
            if Instant::now() >= deadline {
                problems.extend(
                    unmet
                        .into_iter()
                        .map(|line| format!("{timeout:?} 内没等到：{line}")),
                );
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    for needle in &step.log_must_contain {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match service.wait_for_log_after_mark(needle, remaining, what) {
            Some(line) => eprintln!("  [{what}] 日志里有：{}", truncate(&line, 200)),
            None => problems.push(format!(
                "{timeout:?} 内这一步开始之后的日志里没出现「{needle}」"
            )),
        }
    }
    problems
}

pub fn assert_catalogue_reconcile(service: &mut Service, step: &Step, what: &str) {
    let catalogue_timeout = Duration::from_secs(step.timeout_secs.unwrap_or(300));
    // INC-E03（GitHub #67）：域外落后库在周期拍上**只点名、不出声、不排工**。
    if !step.expect_catalogue_out_of_scope_behind.is_empty() {
        let snapshot = service.wait_catalogue_out_of_scope_behind(
            &step.expect_catalogue_out_of_scope_behind,
            catalogue_timeout,
            what,
        );
        assert!(
            crate::harness::catalogue_reconcile_is_quiet(&snapshot),
            "[{what}] 域外库落后时域内应无过期目录、反查或落款任务：{snapshot}"
        );
        let log = fs::read_to_string(&service.stdout_path).unwrap_or_default();
        let noisy = log
            .lines()
            .filter(|line| line.contains("但在监听限定（"))
            .collect::<Vec<_>>();
        assert!(noisy.is_empty(), "[{what}] 域外落后库这一拍不该出声（周期拍没有别的过期库），日志里却有：{noisy:?}");
        eprintln!(
            "  [{what}] 域外落后库 {:?} 只在 /health 点名（trigger={:?}，stale 空、没排工），日志里没有那句横幅",
            step.expect_catalogue_out_of_scope_behind,
            snapshot.get("trigger")
        );
    }
    if !step.expect_catalogue_stamp_only.is_empty() {
        let snapshot = service.wait_catalogue_stamp_only(&step.expect_catalogue_stamp_only, catalogue_timeout, what);
        assert_eq!(snapshot["trigger"], "periodic", "[{what}] 应由周期复核触发");
        assert_eq!(snapshot["catalogue_cascade_degraded"], false, "[{what}] 目录反查降级：{snapshot}");
        assert_eq!(snapshot["unreadable_catalogue_dbnums"], 0, "[{what}] 目录读取失败：{snapshot}");
        eprintln!(
            "  [{what}] 目录版本核对（trigger={:?}）排了只盖落款的空任务 {:?}，stale={:?}",
            snapshot.get("trigger"),
            step.expect_catalogue_stamp_only,
            snapshot.get("stale_catalogue_dbnums")
        );
        for dbnum in &step.expect_catalogue_stamp_only {
            // 健康快照表示已经排队。落款和任务回执在执行完成后才有保证。
            let end = service.watermark_row(*dbnum)
                .and_then(|row| row["applied_sesno"].as_u64())
                .and_then(|end| u32::try_from(end).ok())
                .unwrap_or_else(|| panic!("[{what}] 目录任务缺少设计库 {dbnum} 的数据水位"));
            let task = service.wait_terminal_task_for_intent(
                *dbnum, end, Some("model_only"), catalogue_timeout, what,
            ).unwrap_or_else(|| panic!("[{what}] 没有找到库 {dbnum} 到 {end} 的目录落款任务"));
            assert_eq!(task["state"], "succeeded", "[{what}] 目录落款任务失败");
            assert_eq!(task["result"]["units"], serde_json::json!([]), "[{what}] 空任务不应生成模型单元");
            eprintln!("  [{what}] 库 {dbnum} 的目录落款任务 {} 成功，0 个模型单元", task["task_id"]);
            let rows = service.store_rows(&format!("SELECT model_catalogue_sessions FROM dbnum_watermark:{dbnum};"));
            let stamps = rows
                .first()
                .and_then(|row| row.get("model_catalogue_sessions"))
                .and_then(Value::as_array).cloned().unwrap_or_default();
            let sessions = stamps
                .iter()
                .filter_map(|stamp| stamp.get("session").and_then(Value::as_u64))
                .collect::<Vec<_>>();
            assert!(
                !sessions.is_empty() && sessions.iter().all(|session| *session > 0),
                "[{what}] dbnum {dbnum} 的空任务跑完该把落款盖成当前会话，现在读到的还是 {stamps:?}"
            );
            for (&cata_dbnum, &min_sesno) in &step.expect_catalogue_stamp_gt {
                let actual = stamps.iter().find_map(|stamp| {
                    (stamp.get("dbnum").and_then(Value::as_u64) == Some(u64::from(cata_dbnum)))
                        .then(|| stamp.get("session").and_then(Value::as_u64))
                        .flatten()
                });
                assert!(
                    actual.is_some_and(|ses| ses > min_sesno),
                    "[{what}] dbnum {dbnum} 的目录 {cata_dbnum} 落款期望 > {min_sesno}，实际 {stamps:?}"
                );
                let window = snapshot["catalogue_windows"].as_array().and_then(|windows| {
                    windows.iter().find(|window| window["dbnum"] == cata_dbnum)
                }).unwrap_or_else(|| panic!("[{what}] 快照中没有目录 {cata_dbnum} 的变更窗口：{snapshot}"));
                assert_eq!(actual, window["target_sesno"].as_u64(),
                    "[{what}] 设计库 {dbnum} 的目录 {cata_dbnum} 落款应等于复核目标版本");
            }
            eprintln!("  [{what}] dbnum {dbnum} 落款已盖上：{stamps:?}");
        }
        let at = snapshot["at"].as_str().filter(|at| !at.is_empty())
            .unwrap_or_else(|| panic!("[{what}] 目录复核缺少时间戳：{snapshot}"));
        service.wait_catalogue_quiet(at, catalogue_timeout, what);
    }
}

pub fn check_rvm_compare(service: &mut Service, step: &Step, label: &str, what: &str) -> Option<String> {
    let compare = step.rvm_compare.as_ref()?;
    let snapshot = repo().join(&compare.snapshot);
    let rvm = compare.rvm.as_ref().map(|path| repo().join(path));
    match service.rvm_compare(&snapshot, rvm.as_deref(), label) {
        Ok(()) => {
            eprintln!("  [{what}] 生成结果对上了 E3D 导出的快照 {}", compare.snapshot);
            None
        }
        Err(reason) => Some(reason),
    }
}

pub fn assert_step(service: &mut Service, case: &Case, step: &Step, what: &str) {
    {
        let mut problems = health_and_log_problems(service, case.dbnum, step, what);
        assert_catalogue_reconcile(service, step, what);
        let end = step.race.as_ref().map_or(step.to, |race| race.next);
        if let Some(race) = &step.race {
            let refused = service.latest_task(case.dbnum, step.to).unwrap_or_else(|| {
                panic!("[{what}] /tasks 里找不到被追上的那一窗（dbnum {} 右端 {}）", case.dbnum, step.to)
            });
            let follow_up = service
                .latest_task(case.dbnum, race.next)
                .unwrap_or_else(|| {
                    panic!("[{what}] /tasks 里找不到后继窗（dbnum {} 右端 {}）", case.dbnum, race.next)
                });
            let refused_id = refused.get("task_id").and_then(Value::as_str).unwrap_or("");
            let follow_up_id = follow_up.get("task_id").and_then(Value::as_str).unwrap_or("");
            let refused_state = refused.get("state").and_then(Value::as_str).unwrap_or("");
            if refused_state != "yielded"
                || refused["result"]["yield_reason"] != "source_advanced"
                || refused["result"]["frozen_sesno"] != step.to
                || refused["result"]["successor_sesno"] != race.next
            {
                problems.push(format!("被追上的窗 {refused_id}（右端 {}）state={refused_state}，期望安全交接到 {}", step.to, race.next));
            }
            let refused_text = refused.to_string();
            if !refused_text.contains(race.message_contains.as_str()) {
                problems.push(format!("被追上的窗 {refused_id} 里没有「{}」：{}", race.message_contains, truncate(&refused_text, 600)));
            }
            let superseded_by = refused.get("superseded_by").and_then(Value::as_str);
            if superseded_by != Some(follow_up_id) {
                problems.push(format!("被追上的窗 {refused_id}.superseded_by={superseded_by:?}，期望 {follow_up_id}"));
            }
            let supersedes = follow_up
                .get("supersedes")
                .and_then(Value::as_array)
                .map(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if !supersedes.iter().any(|id| id == refused_id) {
                problems.push(format!("后继窗 {follow_up_id}.supersedes={supersedes:?}，期望含 {refused_id}"));
            }
            let start = follow_up.get("start_sesno").and_then(Value::as_u64);
            if start != Some(step.to as u64) {
                problems.push(format!("后继窗 {follow_up_id} 应从 {} 重覆盖（start_sesno），实际 {start:?}", step.to));
            }
            eprintln!(
                "  [race] {refused_id}（{}..={}）{refused_state} → superseded_by {follow_up_id}（{start:?}..={}）",
                refused.get("start_sesno").and_then(Value::as_u64).unwrap_or(0),
                step.to,
                race.next
            );
        }
        if !step.unit_kinds.is_empty()
            || step.expect_failed_roots.is_some()
            || step.task_state.is_some()
            || step.unit_count.is_some()
            || step.expect_intent.is_some()
            || step.expect_reinit_trigger.is_some()
            || !step.geometry_moved.is_empty()
            || !step.rooms_unchanged.is_empty()
            || !step.rooms_changed.is_empty()
            || !step.aabb_shift.is_empty()
            || !step.units_absent.is_empty()
            || !step.warnings_contain.is_empty()
            || !step.warnings_absent.is_empty()
            || !step.plan_totals.is_empty()
            || !step.geometry_counts.is_empty()
            || !step.geometry_sample.is_empty()
        {
            // `succeeded` 之后 2 s，日志里落下 `[reconcile] 新排 sesno 728..=728`，于是「最新一条」是
            // `queued`，断言读空（同一份代码连跑两次都红在同一行）。所以只要期望的是终态，就挑「最近一条
            let expected_state = step.task_state.as_deref().unwrap_or("succeeded");
            let want_terminal = matches!(expected_state, "succeeded" | "failed" | "partial");
            let intent = step.expect_intent.as_deref();
            let task = if step.expect_model_sesno_stay.is_some() || want_terminal {
                service.wait_terminal_task_for_intent(
                    case.dbnum,
                    end,
                    intent,
                    Duration::from_secs(15),
                    what,
                )
            } else {
                service.latest_task_for_intent(case.dbnum, end, intent)
            }
            .unwrap_or_else(|| {
                panic!(
                    "[{what}] /tasks 里找不到 dbnum {} 右端 {}（intent={intent:?}）的批次",
                    case.dbnum, end
                )
            });
            let state = task.get("state").and_then(Value::as_str).unwrap_or("");
            if state != expected_state {
                problems.push(format!("任务 state={state}，期望 {expected_state}"));
            }
            // 建行时的意图在 `detail` 里（`batch_scheduler` 入队时写：`intent` / `reinit_trigger` / `frozen_target_sesno`）。
            let detail_str = |key: &str| {
                task.pointer(&format!("/detail/{key}"))
                    .or_else(|| task.get(key))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            if let Some(expected) = &step.expect_intent {
                let intent = detail_str("intent");
                if &intent != expected {
                    problems.push(format!("任务 detail.intent={intent}，期望 {expected}"));
                }
            }
            if let Some(expected) = &step.expect_reinit_trigger {
                let trigger = detail_str("reinit_trigger");
                if &trigger != expected {
                    problems.push(format!("任务 detail.reinit_trigger={trigger}，期望 {expected}"));
                }
            }
            if step.expect_intent.is_some() || step.expect_reinit_trigger.is_some() {
                eprintln!(
                    "  任务 {} intent={} reinit_trigger={} 区间 {:?}..={:?} state={state}",
                    task.get("task_id").and_then(Value::as_str).unwrap_or("?"),
                    detail_str("intent"),
                    detail_str("reinit_trigger"),
                    task.get("start_sesno").and_then(Value::as_i64),
                    task.get("end_sesno").and_then(Value::as_i64)
                );
            }
            let requires_list = step.unit_count.is_some()
                || step.expect_failed_roots.is_some()
                || !step.units_absent.is_empty();
            let units = task_units(&task, requires_list)
                .unwrap_or_else(|reason| panic!("[{what}] {reason}，任务 {}", task["task_id"]));
            if let Some(expected) = &step.expect_failed_roots {
                let mut failed: Vec<_> = units.iter()
                    .filter(|unit| unit["status"] == "failed")
                    .map(|unit| unit["root_refno"].as_str().unwrap_or("?"))
                    .collect();
                failed.sort_unstable();
                let mut expected: Vec<_> = expected.iter().map(String::as_str).collect();
                expected.sort_unstable();
                if failed != expected {
                    problems.push(format!("失败根 {failed:?}，期望 {expected:?}"));
                }
            }
            if let Some(expected) = step.unit_count {
                if units.len() != expected {
                    problems.push(format!(
                        "这一窗交付单元 {} 个，期望 {expected}：{:?}",
                        units.len(),
                        units
                            .iter()
                            .map(|unit| unit.get("root_refno").cloned().unwrap_or(Value::Null))
                            .collect::<Vec<_>>()
                    ));
                }
            }
            for (root, kind) in &step.unit_kinds {
                match units.iter().find(|unit| {
                    unit.get("root_refno").and_then(Value::as_str) == Some(root.as_str())
                }) {
                    Some(unit) => {
                        let actual = unit.get("kind").and_then(Value::as_str).unwrap_or("regen");
                        if actual != kind {
                            problems.push(format!(
                                "根 {root} kind={actual}，期望 {kind}（fallback: {:?}）",
                                unit.get("transform_fallback_reason")
                            ));
                        }
                    }
                    None => problems.push(format!("根 {root} 不在这一窗的单元里：{units:?}")),
                }
            }
            let unit_of = |root: &str| {
                units
                    .iter()
                    .find(|unit| unit.get("root_refno").and_then(Value::as_str) == Some(root))
            };
            for (root, moved) in &step.geometry_moved {
                match unit_of(root) {
                    Some(unit) => {
                        let actual = unit.pointer("/geometry_diff/moved").and_then(Value::as_u64);
                        if actual != Some(*moved) {
                            problems.push(format!(
                                "根 {root} geometry_diff.moved={actual:?}，期望 {moved}（diff: {:?}）",
                                unit.get("geometry_diff")
                            ));
                        }
                    }
                    None => problems.push(format!("根 {root} 不在这一窗的单元里（几何差）")),
                }
            }
            for root in &step.units_absent {
                if unit_of(root).is_some() {
                    problems.push(format!("根 {root} 不该在这一窗的交付单元里，却在"));
                }
            }
            let warnings: Vec<String> = task
                .pointer("/result/warnings")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let warnings_text = warnings.join("\n");
            if let Some(line) = warnings
                .iter()
                .find(|line| parse_plan_totals(line).is_some())
            {
                eprintln!("  [{what}] {line}");
            }
            let mut omitted = 0;
            for unit in units {
                let root = unit.get("root_refno").and_then(Value::as_str).unwrap_or("?");
                if units.len() > 32 && !step.unit_kinds.contains_key(root)
                    && !step.records_translation.contains_key(root)
                    && !step.geometry_counts.contains_key(root)
                    && !step.geometry_moved.contains_key(root)
                    && !step.geometry_sample.contains_key(root)
                    && !step.aabb_shift.contains_key(root)
                    && !step.rooms_changed.contains_key(root)
                    && unit["status"] == "generated"
                    && unit["unit_fallback_reason"].is_null()
                    && unit["transform_fallback_reason"].is_null()
                    && ["added", "removed", "moved"].iter().all(|k| {
                        unit["geometry_diff"][*k].as_u64().unwrap_or(0) == 0
                    })
                {
                    omitted += 1;
                    continue;
                }
                let fallback: Vec<String> = ["unit_fallback_reason", "transform_fallback_reason"]
                    .iter()
                    .filter_map(|key| {
                        unit.get(*key)
                            .and_then(Value::as_str)
                            .map(|reason| format!(" {key}={reason:?}"))
                    })
                    .collect();
                // 回执带了房间前后就一起打出来：写 `rooms_changed` / `rooms_unchanged` 的人从这里抄房间号。
                let rooms = match (
                    room_nums(unit.get("rooms_before")),
                    room_nums(unit.get("rooms_after")),
                ) {
                    (None, None) => String::new(),
                    (before, after) => format!(
                        " 房间 {:?}→{:?}",
                        before.unwrap_or_default(),
                        after.unwrap_or_default()
                    ),
                };
                eprintln!(
                    "  [{what}] 单元 {} kind={} 几何差 moved/added/removed={}/{}/{} 行数 {}→{} 样本 {}{}{rooms}",
                    unit.get("root_refno").and_then(Value::as_str).unwrap_or("?"),
                    unit.get("kind").and_then(Value::as_str).unwrap_or("regen"),
                    unit.pointer("/geometry_diff/moved").unwrap_or(&Value::Null),
                    unit.pointer("/geometry_diff/added").unwrap_or(&Value::Null),
                    unit.pointer("/geometry_diff/removed").unwrap_or(&Value::Null),
                    unit.pointer("/geometry_before/records").unwrap_or(&Value::Null),
                    unit.pointer("/geometry_after/records").unwrap_or(&Value::Null),
                    unit.pointer("/geometry_diff/sample").unwrap_or(&Value::Null),
                    fallback.concat(),
                );
            }
            if omitted != 0 {
                eprintln!("  [{what}] 省略 {omitted} 个未报告几何变化的成功单元日志，共 {} 个单元", units.len());
            }
            for needle in &step.warnings_contain {
                if !warnings_text.contains(needle.as_str()) {
                    problems.push(format!("任务回执的 warnings 里没有 {needle:?}：{}", truncate(&warnings_text, 600)));
                }
            }
            for needle in &step.warnings_absent {
                if warnings_text.contains(needle.as_str()) {
                    problems.push(format!("任务回执的 warnings 里不该有 {needle:?}"));
                }
            }
            if !step.plan_totals.is_empty() {
                match warnings.iter().find_map(|line| parse_plan_totals(line)) {
                    Some(actual) => {
                        for (key, expected) in &step.plan_totals {
                            if actual.get(key.as_str()) != Some(expected) {
                                problems.push(format!(
                                    "窗口规划 {key}={:?}，期望 {expected}（整行：{actual:?}）",
                                    actual.get(key.as_str())
                                ));
                            }
                        }
                    }
                    None => problems.push(format!(
                        "任务回执的 warnings 里没有窗口规划那一行（window S→T: candidates=…）：{}",
                        truncate(&warnings_text, 400)
                    )),
                }
            }
            for (root, expected) in &step.geometry_counts {
                match unit_of(root) {
                    Some(unit) => {
                        let checks = [
                            ("geometry_diff.moved", "/geometry_diff/moved", expected.moved),
                            ("geometry_diff.added", "/geometry_diff/added", expected.added),
                            ("geometry_diff.removed", "/geometry_diff/removed", expected.removed),
                            ("geometry_before.records", "/geometry_before/records", expected.records_before),
                            ("geometry_after.records", "/geometry_after/records", expected.records_after),
                        ];
                        for (label, pointer, want) in checks {
                            let Some(want) = want else {
                                continue;
                            };
                            let actual = unit.pointer(pointer).and_then(Value::as_u64);
                            if actual != Some(want) {
                                problems.push(format!("根 {root} {label}={actual:?}，期望 {want}"));
                            }
                        }
                    }
                    None => problems.push(format!("根 {root} 不在这一窗的单元里（几何计数）")),
                }
            }
            for (root, expected) in &step.geometry_sample {
                let Some(unit) = unit_of(root) else {
                    problems.push(format!("根 {root} 不在这一窗的单元里（几何样本）"));
                    continue;
                };
                let normal = |text: &str| text.trim().trim_start_matches('=').replace('/', "_");
                let sample: Vec<String> = unit
                    .pointer("/geometry_diff/sample")
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(normal))
                            .collect()
                    })
                    .unwrap_or_default();
                let changed = ["moved", "added", "removed"]
                    .iter()
                    .filter_map(|key| {
                        unit.pointer(&format!("/geometry_diff/{key}"))
                            .and_then(Value::as_u64)
                    })
                    .sum::<u64>();
                let wanted: Vec<String> = expected.iter().map(|text| normal(text)).collect();
                let missing: Vec<&String> = wanted
                    .iter()
                    .filter(|refno| !sample.contains(refno))
                    .collect();
                let complete = sample.len() as u64 == changed;
                let extra: Vec<&String> = sample
                    .iter()
                    .filter(|refno| complete && !wanted.contains(refno))
                    .collect();
                if !missing.is_empty() || !extra.is_empty() {
                    problems.push(format!(
                        "根 {root} 几何有变化的构件对不上：缺 {missing:?}，多 {extra:?}（回执样本 {sample:?}，共 {changed} 只有变化{}）",
                        if complete { "" } else { "，样本被截断，只查缺的" }
                    ));
                }
            }
            for root in &step.rooms_unchanged {
                match unit_of(root) {
                    Some(unit) => {
                        let before = room_nums(unit.get("rooms_before"));
                        let after = room_nums(unit.get("rooms_after"));
                        match (&before, &after) {
                            (Some(b), Some(a)) if !b.is_empty() && b == a => {}
                            _ => problems.push(format!(
                                "根 {root} 房间前后应非空且相同：before={before:?} after={after:?}"
                            )),
                        }
                    }
                    None => problems.push(format!("根 {root} 不在这一窗的单元里（房间）")),
                }
            }
            for (root, change) in &step.rooms_changed {
                let Some(unit) = unit_of(root) else {
                    problems.push(format!("根 {root} 不在这一窗的单元里（跨房）"));
                    continue;
                };
                let before = room_nums(unit.get("rooms_before"));
                let after = room_nums(unit.get("rooms_after"));
                let expect_before: BTreeSet<String> = change.before.iter().cloned().collect();
                let expect_after: BTreeSet<String> = change.after.iter().cloned().collect();
                if before.as_ref() != Some(&expect_before) || after.as_ref() != Some(&expect_after)
                {
                    problems.push(format!(
                        "根 {root} 房间号 before={before:?} after={after:?}，期望 {:?} → {:?}",
                        change.before, change.after
                    ));
                } else {
                    eprintln!("  根 {root} 房间 {:?} → {:?}", change.before, change.after);
                }
            }
            for (root, expected) in &step.aabb_shift {
                let Some(unit) = unit_of(root) else {
                    problems.push(format!("根 {root} 不在这一窗的单元里（包围盒）"));
                    continue;
                };
                match aabb_shift_of(unit) {
                    Some((mins, maxs)) => {
                        if !within_tolerance(mins, *expected) || !within_tolerance(maxs, *expected)
                        {
                            problems.push(format!(
                                "根 {root} 包围盒平移 min={mins:?} max={maxs:?}，期望 {expected:?}（before={:?} after={:?}）",
                                unit.get("geometry_before"),
                                unit.get("geometry_after")
                            ));
                        } else {
                            eprintln!("  根 {root} 包围盒平移 {mins:?}（期望 {expected:?}）");
                        }
                    }
                    None => problems.push(format!(
                        "根 {root} 回执里缺几何前后或没包围盒：before={:?} after={:?}",
                        unit.get("geometry_before"),
                        unit.get("geometry_after")
                    )),
                }
                let records = |which: &str| {
                    unit.pointer(&format!("/{which}/records"))
                        .and_then(Value::as_u64)
                };
                let (before, after) = (records("geometry_before"), records("geometry_after"));
                if before.is_none() || before != after {
                    problems.push(format!("根 {root} 刚体位移前后行数应相同：before={before:?} after={after:?}"));
                }
            }
        }
        for root in &step.records_present {
            match service.records_count(root) {
                Some(0) => problems.push(format!("根 {root} /model/records 应有行，实际 0")),
                Some(_) => {}
                None => problems.push(format!("根 {root} 已不在文件索引里，却期望有模型行")),
            }
            let rows = service.store_rows_under(root);
            if rows == 0 {
                problems.push(format!("根 {root} 库上 inst_relate 应有行，实际 0"));
            }
        }
        for root in &step.records_absent {
            let residue = service.previous_member_residue(root);
            if !residue.is_empty() {
                problems.push(format!("根 {root} 删除前的成员仍有模型行或房间边 {residue:?}"));
            }
            if let Some(count) = service.records_count(root) {
                if count != 0 {
                    problems.push(format!("根 {root} /model/records 应为空，实际 {count} 行"));
                }
            }
            let rows = service.store_rows_under(root);
            if rows != 0 {
                problems.push(format!("根 {root} 库上还留着 {rows} 条 inst_relate（ADR-088 那类老行）"));
            }
            let orphan_rooms = service.store_room_edges_under(root);
            if !orphan_rooms.is_empty() {
                problems.push(format!(
                    "根 {root} 库上还留着 {} 条 room_relate 边：{orphan_rooms:?}",
                    orphan_rooms.len()
                ));
            }
        }
        for root in &step.generate_prime {
            let first = service.post("model/generate", serde_json::json!({ "refno": root }));
            let first_status = first.get("status").and_then(Value::as_str).unwrap_or("");
            if !matches!(first_status, "Generated" | "AlreadyAvailable") {
                problems.push(format!(
                    "根 {root} 首次 /model/generate → {first_status}，期望 Generated 或 AlreadyAvailable：{first}"
                ));
                continue;
            }
            let started = Instant::now();
            let second = service.post("model/generate", serde_json::json!({ "refno": root }));
            let elapsed = started.elapsed();
            let second_status = second.get("status").and_then(Value::as_str).unwrap_or("");
            if second_status != "AlreadyAvailable" {
                problems.push(format!("根 {root} 常驻后第二次 /model/generate → {second_status}，期望 AlreadyAvailable"));
            }
            eprintln!("  根 {root} 常驻：首次 {first_status}，第二次 {second_status}（{} ms）", elapsed.as_millis());
        }
        for root in &step.generate_already_available {
            let started = Instant::now();
            let payload = service.post("model/generate", serde_json::json!({ "refno": root }));
            let elapsed = started.elapsed();
            let status = payload.get("status").and_then(Value::as_str).unwrap_or("");
            if status != "AlreadyAvailable" {
                problems.push(format!("根 {root} /model/generate → {status}，期望 AlreadyAvailable"));
            }
            eprintln!("  根 {root} /model/generate → {status}，{} ms", elapsed.as_millis());
            if let Some(budget) = step.generate_budget_ms {
                if elapsed.as_millis() > u128::from(budget) {
                    problems.push(format!("根 {root} /model/generate 用了 {} ms，超过预算 {budget} ms", elapsed.as_millis()));
                }
            }
        }
        if let Some(reason) = check_rvm_compare(service, step, &step.to.to_string(), what) {
            problems.push(reason);
        }
        if !step.datacenter_deletes.is_empty() {
            let route = format!("datacenter/deletes?dbnum={}&since_sesno={}&limit=1000", case.dbnum, case.start);
            let page = service.get(&route);
            if page.is_none() {
                problems.push(format!("GET /{route} 没有回 JSON"));
            }
            let items = page
                .as_ref()
                .and_then(|page| page.get("items"))
                .and_then(Value::as_array).cloned().unwrap_or_default();
            for expect in &step.datacenter_deletes {
                let rows: Vec<&Value> = items
                    .iter()
                    .filter(|row| {
                        row.get("refno").and_then(Value::as_str) == Some(expect.refno.as_str())
                    })
                    .collect();
                if !expect.present {
                    if !rows.is_empty() {
                        problems.push(format!("交付删除记录里不该有 {}，却有：{rows:?}", expect.refno));
                    }
                    continue;
                }
                let matched =
                    rows.iter().any(|row| {
                        expect.name.as_deref().is_none_or(|name| {
                            row.get("name").and_then(Value::as_str) == Some(name)
                        }) && expect.reason.as_deref().is_none_or(|reason| {
                            row.get("reason").and_then(Value::as_str) == Some(reason)
                        }) && expect.sesno.is_none_or(|sesno| {
                            row.get("sesno").and_then(Value::as_u64) == Some(u64::from(sesno))
                        })
                    });
                if !matched {
                    problems.push(format!(
                        "交付删除记录里没有对得上的 {}（期望 name={:?} reason={:?} sesno={:?}）：{rows:?}",
                        expect.refno, expect.name, expect.reason, expect.sesno
                    ));
                }
            }
        }
        if !step.log_must_not_contain.is_empty() {
            let log = read_service_logs(&service.stdout_path);
            for needle in &step.log_must_not_contain {
                let hits = log
                    .lines()
                    .filter(|line| line.contains(needle.as_str()))
                    .count();
                if hits > 0 {
                    let sample = log
                        .lines()
                        .find(|line| line.contains(needle.as_str()))
                        .unwrap_or_default();
                    problems.push(format!("服务日志里不该有「{needle}」，却有 {hits} 行，如：{sample}"));
                }
            }
        }
        assert!(
            problems.is_empty(),
            "[{what}] 断言不过：\n{}\n日志 {}",
            problems.join("\n"),
            service.stdout_path.display()
        );
        eprintln!("  [{what}] 断言全过");
    }
}
