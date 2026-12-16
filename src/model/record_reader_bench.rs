//! 冷读翻页的回归与基准夹具（2026-11-11 从 `droid/coldread-paging` 并进来，改成对着本仓现在的读法）。
//! `model_record_reader` 自己的单测夹具最多几行，一页（[`DURABLE_READ_CHUNK`] = 5000）都装不满，翻页的毛病一条也碰不到。
//! 这里造行数过页的根，把 `/model/records` 用的两种翻法——整根（[`durable_model_records_of_root`]）与按窗口
//! | `coldread_paging_keeps_rows_from_both_scopes` | 10000 行，两路各 5000 | 整根读不完：游标停在原地，同一页翻不完 |
//! | `coldread_paging_keeps_the_slot_of_a_tube_cursor` | 5010 条管身，记录 id 是 `[分支, 槽位]` | 整根读不完；按窗口翻一直有「下一页」，读回的全是头一页（重复 10000 行），最后 10 行读不到 |
//! | `coldread_paging_keeps_the_rows_ahead_of_the_roots_own_row` | 现场的 id 形状，根自己的那一行排在 6000 行子树行后面 | 两种翻法都悄悄少 1000 行 |
//! 基准那一条要开环境变量才跑：
//! AIOS_COLDREAD_BENCH=1 cargo test --lib coldread_ -- --nocapture --test-threads=1
//! 另有一条真库只读对拍（`coldread_live_paging_matches_the_row_counts_on_the_database`，`--ignored`）：给一份根清单，
//! 逐根把两种翻法读回来的行数对着库上直接数出来的准数。只发 `SELECT`。

use std::collections::HashSet;
use std::time::{Duration, Instant};

use aios_core::RefnoEnum;
use surrealdb::Surreal;
use surrealdb::engine::any::{Any, connect};

use crate::model::record_reader::{
    DURABLE_READ_CHUNK, ModelRecord, durable_count_sql, durable_model_records_of_root,
    durable_model_records_window, durable_records_of_root,
};

const BENCH_ROWS: usize = 2 * DURABLE_READ_CHUNK + 1;

const WINDOW: usize = 3000;

const TUBE_SLOTS: usize = 15;

fn bench_enabled() -> bool {
    std::env::var("AIOS_COLDREAD_BENCH").is_ok()
}

async fn scratch_db(name: &str) -> Surreal<Any> {
    let db = connect("mem://").await.unwrap();
    db.use_ns("bench").use_db(name).await.unwrap();
    crate::store_ops::embedded_surql::define_test_tables(&db).await;
    db.query(crate::model::inst_relate::INST_RELATE_INDEX_SQL).await.unwrap().check().unwrap();
    db
}

/// 造 `count` 条 `inst_relate`：记录 id 是 `24384_<first + i>`，`in` 由 `in_expr` 给（可以用 `$i`、`$k`），`anc` 命中根。
/// 每行把自己的 id 那一串写进 `booled_id`——读回来在 `insts[0].geo_hash`，用例拿它认行。
async fn seed_inst_rows(db: &Surreal<Any>, packed: u64, in_expr: &str, first: usize, count: usize) {
    db.query(format!(
        "FOR $i IN 0..{count} {{
           LET $k = '24384_' + <string> ({first} + $i);
           CREATE type::record('inst_relate', $k) SET
             in = {in_expr}, anc = [{packed}],
             aabb_d = {{mins:[0,0,0],maxs:[1,1,1]}}, world_trans_d = {{translation:[0,0,0],rotation:[0,0,0,1],scale:[1,1,1]}}, generic = 'FLOOR', booled_id = $k;
         }};"
    ))
    .await.unwrap().check().unwrap();
}

/// 造一根名下有 `rows` 条 `inst_relate` 的库，分两组，id 区间不重叠：
/// - 子树组：id `24384_1xxxxx`，`in` 各不相同（`pe:24384_8xxxxx`）；
async fn seed_root(db: &Surreal<Any>, root: RefnoEnum, rows: usize) {
    let packed = root.refno().0;
    let owner = root.to_pe_key();
    let subtree = rows / 2;
    let own = rows - subtree;
    seed_inst_rows(db, packed, "type::record('pe', '24384_' + <string> (800000 + $i))", 100_000, subtree).await;
    seed_inst_rows(db, packed, &owner, 500_000, own).await;
}

/// 造 `branches` 条分支、每条 [`TUBE_SLOTS`] 段管身：记录 id 是 `[pe:<分支>, <槽位>]`，`in` 是分支，`anc` 命中根。
async fn seed_tubes(db: &Surreal<Any>, packed: u64, branches: usize) {
    db.query(format!(
        "FOR $b IN 0..{branches} {{
           LET $bk = '24384_' + <string> (200000 + $b);
           FOR $s IN 0..{TUBE_SLOTS} {{
             CREATE type::record('tubi_relate', [type::record('pe', $bk), $s]) SET
               in = type::record('pe', $bk), out = type::record('inst_geo', $bk + '_' + <string> $s),
               anc = [{packed}], aabb_d = {{mins:[0,0,0],maxs:[1,1,1]}}, world_trans_d = {{translation:[0,0,0],rotation:[0,0,0,1],scale:[1,1,1]}},
               leave = type::record('pe', $bk), arrive = type::record('pe', $bk);
           }};
         }};"
    ))
    .await.unwrap().check().unwrap();
}

fn tag_of_inst(inst: &aios_core::GeomInstQuery) -> String {
    inst.insts
        .first()
        .map(|inst| inst.geo_hash.clone())
        .unwrap_or_default()
}

fn tags(records: &[ModelRecord]) -> Vec<String> {
    records
        .iter()
        .map(|record| tag_of_inst(&record.inst))
        .collect()
}

/// 读回来的行与该有的行差在哪；一样就是 `None`。
fn difference(what: &str, got: &[String], want: &[String]) -> Option<String> {
    if got == want {
        return None;
    }
    let mut seen = HashSet::new();
    let repeated = got.iter().filter(|tag| !seen.insert(tag.as_str())).count();
    let wanted: HashSet<&str> = want.iter().map(String::as_str).collect();
    let missing = wanted.iter().filter(|tag| !seen.contains(**tag)).count();
    let unexpected = seen.iter().filter(|tag| !wanted.contains(**tag)).count();
    Some(format!(
        "{what}：读回 {} 行，该有 {} 行；重复 {repeated}、缺 {missing}、多出 {unexpected}{}",
        got.len(),
        want.len(),
        if repeated + missing + unexpected == 0 {
            "（行集相同，顺序不同）"
        } else {
            ""
        }
    ))
}

async fn read_by_windows(db: &Surreal<Any>, root: RefnoEnum, expected: usize) -> (Vec<ModelRecord>, bool) {
    let mut out = Vec::new();
    let mut skip = 0;
    for _ in 0..(expected / WINDOW + 4) {
        let window = durable_model_records_window(db, root, skip, WINDOW)
            .await
            .unwrap_or_else(|error| panic!("按窗口读 {root}（skip={skip}）失败: {error:#}"));
        skip += window.rows.len();
        out.extend(window.rows);
        if !window.more {
            return (out, true);
        }
    }
    (out, false)
}

async fn paging_problems(db: &Surreal<Any>, root: RefnoEnum, expected: usize) -> Vec<String> {
    let mut problems = Vec::new();

    let started = Instant::now();
    let reference = durable_records_of_root(db, root).await.unwrap();
    let reference_took = started.elapsed();
    let want: Vec<String> = reference.iter().map(tag_of_inst).collect();
    if want.len() != expected || want.iter().collect::<HashSet<_>>().len() != expected {
        problems.push(format!("夹具不对：不分页读回 {} 行，该是 {expected} 行各不相同", want.len()));
    }

    let limit = Duration::from_secs(10) + reference_took * 20;
    let started = Instant::now();
    match tokio::time::timeout(limit, durable_model_records_of_root(db, root)).await {
        Err(_) => problems.push(format!(
            "整根：{} 秒没读完（不分页读一遍只要 {} 毫秒）——翻页没有往前走",
            limit.as_secs(),
            reference_took.as_millis()
        )),
        Ok(Err(error)) => problems.push(format!("整根：读失败: {error:#}")),
        Ok(Ok(records)) => {
            println!(
                "[coldread] {root} 整根 {} 行，{} 毫秒（不分页 {} 毫秒）",
                records.len(),
                started.elapsed().as_millis(),
                reference_took.as_millis()
            );
            problems.extend(difference("整根", &tags(&records), &want));
            problems.extend(tube_ordinal_problem("整根", &records));
        }
    }

    let (records, finished) = read_by_windows(db, root, expected).await;
    if !finished {
        problems.push(format!("按窗口：翻了 {} 窗还说有下一页", expected / WINDOW + 4));
    }
    problems.extend(difference("按窗口", &tags(&records), &want));
    problems.extend(tube_ordinal_problem("按窗口", &records));
    problems
}

fn tube_ordinal_problem(what: &str, records: &[ModelRecord]) -> Option<String> {
    let wrong = records
        .iter()
        .filter_map(|record| {
            let tube = record.tube.as_ref()?;
            let tag = tag_of_inst(&record.inst);
            let slot: u32 = tag.rsplit('_').next()?.parse().ok()?;
            (tube.ordinal != slot).then(|| format!("{tag} 的序号是 {}", tube.ordinal))
        })
        .collect::<Vec<_>>();
    (!wrong.is_empty()).then(|| {
        format!("{what}：{} 段管身的序号不等于槽位，头一段：{}", wrong.len(), wrong[0])
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn coldread_bench_multi_page_root() {
    if !bench_enabled() {
        return;
    }
    let db = scratch_db("coldread").await;
    let root: RefnoEnum = "24384_26606".into();
    let seed_start = Instant::now();
    seed_root(&db, root, BENCH_ROWS).await;
    let seed_ms = seed_start.elapsed().as_millis();

    let started = Instant::now();
    let records = durable_model_records_of_root(&db, root).await.unwrap();
    let elapsed = started.elapsed();
    let mut seen = HashSet::new();
    let duplicates = tags(&records)
        .into_iter()
        .filter(|tag| !seen.insert(tag.clone()))
        .count();

    println!(
        "\n[coldread-bench] 夹具 {BENCH_ROWS} 行（CHUNK={DURABLE_READ_CHUNK}），造数 {seed_ms} ms"
    );
    println!("[coldread-bench] 冷读返回 {} 行，耗时 {elapsed:?}，重复 {duplicates}", records.len());
    assert_eq!(records.len(), BENCH_ROWS, "冷读必须取回整根的全部行");
    assert_eq!(duplicates, 0, "分页不得重复返回同一行");
}

#[tokio::test(flavor = "multi_thread")]
async fn coldread_paging_advances_past_the_first_chunk() {
    let db = scratch_db("coldread_advance").await;
    let root: RefnoEnum = "24384_26607".into();
    let rows = DURABLE_READ_CHUNK + 1;
    seed_root(&db, root, rows).await;

    let problems = paging_problems(&db, root, rows).await;
    assert!(problems.is_empty(), "{problems:#?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn coldread_paging_keeps_rows_from_both_scopes() {
    let db = scratch_db("coldread_scopes").await;
    let root: RefnoEnum = "24384_26608".into();
    let rows = 2 * DURABLE_READ_CHUNK;
    seed_root(&db, root, rows).await;

    let problems = paging_problems(&db, root, rows).await;
    assert!(problems.is_empty(), "{problems:#?}");
}

/// 下一页又从头读起。一页的边落在一条分支中间（5000 不是 [`TUBE_SLOTS`] 的倍数）。
#[tokio::test(flavor = "multi_thread")]
async fn coldread_paging_keeps_the_slot_of_a_tube_cursor() {
    let db = scratch_db("coldread_tubes").await;
    let root: RefnoEnum = "24384_26620".into();
    let branches = DURABLE_READ_CHUNK / TUBE_SLOTS + 1;
    let rows = branches * TUBE_SLOTS;
    assert!(rows > DURABLE_READ_CHUNK && DURABLE_READ_CHUNK % TUBE_SLOTS != 0);
    seed_tubes(&db, root.refno().0, branches).await;

    let problems = paging_problems(&db, root, rows).await;
    assert!(problems.is_empty(), "{problems:#?}");
}

/// 回归：现场的 id 形状（`inst_relate` 的 id 就是 `in` 那一串）。根 `24384/9` 自己有一行几何，按 id 排在它名下
/// 6000 行子树行（`24384_1xxxxx`）的后面。头一页里两路各取各的：子树那一路取前 5000，`in = 根` 那一路取到根自己那一行；
/// 游标要是落到根那一行上，子树的第 5001–6000 行就再也读不到了。
#[tokio::test(flavor = "multi_thread")]
async fn coldread_paging_keeps_the_rows_ahead_of_the_roots_own_row() {
    let db = scratch_db("coldread_own_row").await;
    let root: RefnoEnum = "24384_9".into();
    let packed = root.refno().0;
    let subtree = DURABLE_READ_CHUNK + 1000;
    seed_inst_rows(&db, packed, "type::record('pe', $k)", 100_000, subtree).await;
    db.query(format!(
        "CREATE inst_relate:⟨24384_9⟩ SET in = {owner}, anc = [{packed}],
           aabb_d = {{mins:[0,0,0],maxs:[1,1,1]}}, world_trans_d = {{translation:[0,0,0],rotation:[0,0,0,1],scale:[1,1,1]}}, generic = 'EQUI', booled_id = '24384_9';",
        owner = root.to_pe_key()
    ))
    .await.unwrap().check().unwrap();

    let problems = paging_problems(&db, root, subtree + 1).await;
    assert!(problems.is_empty(), "{problems:#?}");
}

