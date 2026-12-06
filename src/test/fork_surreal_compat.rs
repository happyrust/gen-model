//! fork-surreal-compat-suite（ADR-017 / 开发方案 T0.1）。
//! 暂存与写回把「嵌入式 mem 引擎」当作 fork 服务器（rocksdb 后端）的行为等价物：
//! 生成读窗口新态走暂存库，写回时按语句日志对持久层重放。这个等价假设必须被
//!   project_hd 对 `fn::room_code` 的重放矫正 + `retire_dbnum_event` + 索引）；
//! - fn:: 覆盖顺序（`fn::room_code` hd/hh 两版、`fn::room_num_of` 排序键语义）；
//! - `ast_payload` 兼容（fork 侧连接与生产完全同款：`Config::default().ast_payload()`）；
//! - `INSERT RELATION` 撞 id 行为（ADR-010 D13：fork 服务器静默保留旧行）;
//! 双跑侧基建：`bin/surreal.exe`（fork 2.1.4，gitignore 的机器本地文件）+ 一次性
//! rocksdb 临时目录，每个用例自带服务器、互不共享全局连接（刻意不用 `SUL_DB`，

use std::collections::HashMap;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use aios_core::RefU64;
use itertools::Itertools;
use surrealdb::Surreal;
use surrealdb::engine::any::{Any, connect};
use surrealdb::opt::Config;
use surrealdb::opt::auth::Root;

/// 嵌入式 mem 引擎上开一个独立 database（ns 固定 `compat`，db 按用例隔离）。
async fn mem_db(db: &str) -> Surreal<Any> {
    let handle = connect("mem://")
        .await.expect("mem 引擎应能启动（surrealdb 需带 kv-mem feature）");
    handle.use_ns("compat").use_db(db).await.expect("mem use_ns/use_db");
    handle
}

/// 一次性 fork 服务器：rocksdb 后端落在临时目录，进程随守卫销毁，目录尽力清扫。
struct SpawnedFork {
    child: Child,
    dir: PathBuf,
    ws_url: String,
    preserve_dir: bool,
}

impl SpawnedFork {
}

impl Drop for SpawnedFork {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Windows 上 rocksdb 句柄释放可能滞后于 kill，清不掉就留给系统临时目录。
        if !self.preserve_dir {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn compat_require() -> bool { std::env::var("AIOS_COMPAT_REQUIRE").is_ok_and(|v| v == "1") }

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port()
}

/// 起一台一次性 fork 服务器（rocksdb 后端）。二进制缺失时返回 `None`（软跳过）。
fn spawn_fork_server(case: &str) -> Option<SpawnedFork> {
    let dir = std::env::temp_dir().join(format!("aios-compat-{}-{}-{}", std::process::id(), case, free_port()));
    spawn_fork_server_in(case, dir)
}

fn fork_executable() -> PathBuf {
    std::env::var_os("AIOS_SURREAL_EXE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("bin/surreal.exe"))
}

fn spawn_fork_server_in(case: &str, dir: PathBuf) -> Option<SpawnedFork> {
    spawn_fork_server_at(case, dir, free_port())
}

fn spawn_fork_server_at(case: &str, dir: PathBuf, port: u16) -> Option<SpawnedFork> {
    let exe = fork_executable();
    if !exe.exists() {
        if compat_require() {
            panic!("AIOS_COMPAT_REQUIRE=1 但缺少 {}", exe.display());
        }
        eprintln!("[compat] skip {case}: 缺 {}（可用 AIOS_SURREAL_EXE 指定 fork 2.1.4）", exe.display());
        return None;
    }
    std::fs::create_dir_all(&dir).expect("create compat temp dir");
    let child = Command::new(&exe)
        .args(["start", "--user", "root", "--pass", "root", "--bind", &format!("127.0.0.1:{port}"), "rocksdb:compat-db",])
        .current_dir(&dir).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("spawn bin/surreal.exe");
    let spawned = SpawnedFork {
        child,
        dir,
        ws_url: format!("ws://127.0.0.1:{port}"),
        preserve_dir: false,
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if TcpStream::connect_timeout(
            &format!("127.0.0.1:{port}").parse().unwrap(),
            Duration::from_millis(200),
        )
        .is_ok()
        {
            return Some(spawned);
        }
        if Instant::now() > deadline {
            if compat_require() {
                panic!("AIOS_COMPAT_REQUIRE=1 但 fork 服务器 20s 内未就绪（port {port}）");
            }
            eprintln!("[compat] skip {case}: fork 服务器 20s 内未就绪");
            return None;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

async fn connect_fork(ws_url: &str, db: &str) -> Surreal<Any> {
    let deadline = Instant::now() + Duration::from_secs(15);
    let handle = loop {
        match connect((ws_url.to_string(), Config::default().ast_payload())).await {
            Ok(h) => break h,
            Err(error) => {
                if Instant::now() > deadline {
                    panic!("connect fork {ws_url}: {error}");
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };
    handle
        .signin(Root { username: "root", password: "root", }).await.expect("fork signin root");
    handle.use_ns("compat").use_db(db).await.expect("fork use_ns/use_db");
    handle
}

enum ForkGuard {
    Spawned(#[allow(dead_code)] SpawnedFork),
    External,
}

/// 双跑基建：mem 句柄 + fork 句柄。`AIOS_COMPAT_WS` 指向已运行的服务器时
/// 直接连它（人工排查用），否则自起一次性服务器；基建缺失时 `None`（软跳过）。
async fn dual_dbs(case: &str) -> Option<(Surreal<Any>, Surreal<Any>, ForkGuard)> {
    if let Ok(url) = std::env::var("AIOS_COMPAT_WS") {
        let mem = mem_db(case).await;
        let fork = connect_fork(&url, case).await;
        return Some((mem, fork, ForkGuard::External));
    }
    let server = spawn_fork_server(case)?;
    let mem = mem_db(case).await;
    let fork = connect_fork(&server.ws_url, case).await;
    Some((mem, fork, ForkGuard::Spawned(server)))
}

/// 把一次 `query()` 调用的每条语句结果规范化成 `Ok(JSON 文本)` / `Err(错误文本)`。
/// 渲染（字符串不带引号、record id 不带 ⟨⟩ 转义），字符串 `"pe:x"` 和记录 id
/// `pe:x` 会打成同一串，对拍会假相等。serde 序列化走 core 的结构化表示，
async fn exec_capture(db: &Surreal<Any>, sql: &str) -> Vec<Result<String, String>> {
    match db.query(sql).await {
        Err(error) => vec![Err(format!("transport: {error}"))],
        Ok(mut response) => {
            let statements = response.num_statements();
            let mut errors: HashMap<usize, surrealdb::Error> = response.take_errors();
            let mut out = Vec::with_capacity(statements);
            for index in 0..statements {
                if let Some(error) = errors.remove(&index) {
                    out.push(Err(error.to_string()));
                } else {
                    match response.take::<surrealdb::Value>(index) {
                        Ok(value) => out.push(Ok(serde_json::to_string(&value)
                            .unwrap_or_else(|e| format!("<serialize error: {e}>")))),
                        Err(error) => out.push(Err(format!("take: {error}"))),
                    }
                }
            }
            out
        }
    }
}

async fn assert_dual_same(case: &str, mem: &Surreal<Any>, fork: &Surreal<Any>, scripts: &[&str]) {
    for (step, sql) in scripts.iter().enumerate() {
        let mem_out = exec_capture(mem, sql).await;
        let fork_out = exec_capture(fork, sql).await;
        assert_eq!(
            mem_out, fork_out,
            "[{case}] 第 {step} 步 mem 与 fork 行为不一致\nsql:\n{sql}\nmem : {mem_out:#?}\nfork: {fork_out:#?}"
        );
    }
}

/// 暂存库建库初始化（T0.3）＝生产启动序列减去 update_dbnum_event（F4：该事件
/// `staging::lifecycle::init_staging_schema`——本套件排练的就是生产那个函数。
async fn replay_startup_defines(db: &Surreal<Any>) -> anyhow::Result<()> {
    crate::data_interface::staging::lifecycle::init_staging_schema(db).await
}

async fn info_for_db(db: &Surreal<Any>) -> String {
    let mut response = db.query("INFO FOR DB").await.expect("INFO FOR DB");
    let value: surrealdb::Value = response.take(0).expect("take info");
    value.to_string()
}

// ───────────────────────── mem-only：暂存介质自身的行为 ─────────────────────────

/// kv-mem 打通的最小证明：`⟨⟩` 形制与数组形制的 record id 在 mem 引擎上
#[tokio::test(flavor = "multi_thread")]
async fn mem_engine_round_trips_record_id_shapes() {
    let mem = mem_db("record_id_shapes").await;
    let out = exec_capture(
        &mem,
        r#"CREATE pe:⟨4000000001_10⟩ SET noun = 'PIPE', name = 'p1';"#,
    )
    .await;
    assert_eq!(out.len(), 1, "{out:?}");
    let created = out[0].as_ref().expect("create bracket id");
    assert!(
        created.contains(r#""Thing":{"tb":"pe","id":{"String":"4000000001_10"}}"#),
        "⟨⟩ 形制 id 应作为 Thing(tb=pe, String id) 往返: {created}"
    );
    let out = exec_capture(
        &mem,
        r#"CREATE pe:['4000000001_10', 5] SET noun = 'PIPE_H';"#,
    )
    .await;
    assert!(out[0].is_ok(), "数组形制 id 应能创建: {out:?}");
    let out = exec_capture(&mem, "SELECT VALUE id FROM pe ORDER BY id;").await;
    let ids = out[0].as_ref().expect("select ids");
    assert!(
        ids.contains(r#"{"Thing":{"tb":"pe","id":{"String":"4000000001_10"}}}"#),
        "⟨⟩ 形制应在场: {ids}"
    );
    assert!(
        ids.contains(r#""id":{"Array":[{"Strand":"4000000001_10"},{"Number":{"Int":5}}]}"#),
        "数组形制应在场且元素类型保真: {ids}"
    );
    let out = exec_capture(&mem, "RETURN record::id(pe:⟨4000000001_10⟩);").await;
    assert_eq!(
        out[0].as_deref(),
        Ok(r#"{"Strand":"4000000001_10"}"#),
        "record::id 应还原裸 id 文本"
    );
}

/// 暂存库初始化排练：生产启动序列的 DEFINE 全套在一个全新 mem 库上重放后，
/// 关键 fn:: / 索引在场，且 project_hd 下 `fn::room_code` 的胜者是 hd 版
/// （如全新库上 `REMOVE FUNCTION` 不存在的函数）被静默吞掉、后续 DEFINE 照常
#[tokio::test(flavor = "multi_thread")]
async fn mem_startup_define_replay_applies_and_hd_room_code_wins() {
    let mem = mem_db("startup_defines").await;
    replay_startup_defines(&mem).await.expect("全新 mem 库上重放启动 DEFINE 序列");
    let info = info_for_db(&mem).await;
    for function in [
        "ancestor",
        "room_code",
        "room_num_of",
        "room_relate_of",
        "newest_pe",
        "default_full_name",
    ] {
        assert!(
            info.contains(&format!("fn::{function}")),
            "启动重放后应有 fn::{function}，INFO: {info_head}…",
            info_head = &info[..info.len().min(400)]
        );
    }

    #[cfg(feature = "project_hd")]
    {
        assert!(info.contains("room_relate_of"), "hd 版 room_code 依赖 fn::room_relate_of");
        assert!(!info.contains("$uda_room"), "project_hd 下 fn::room_code 不应是 hh 版（$uda_room 是 hh 独有标记）");
    }

    let table_info = {
        let mut response = mem.query("INFO FOR TABLE pe").await.expect("INFO FOR TABLE");
        let value: surrealdb::Value = response.take(0).expect("take table info");
        value.to_string()
    };
    for index in ["pe_refno_index", "pe_noun_dbnum_index"] {
        assert!(table_info.contains(index), "pe 表应有索引 {index}: {table_info}");
    }
    assert!(!table_info.contains("fulltext_name"), "启动 schema 不该再建 pe.name 全文索引（无读者，且在有数据的库上会撑爆服务端）: {table_info}");
}

/// fn:: 覆盖顺序的执行面验收：`fn::room_num_of` 按归属强度取最强一条
/// （inside_count 降序 → center_dist 升序 → room_num 升序，ADR-010 §5）。
#[tokio::test(flavor = "multi_thread")]
async fn mem_room_num_of_picks_strongest_relation() {
    let mem = mem_db("room_num_of").await;
    replay_startup_defines(&mem).await.expect("replay defines");
    let out = exec_capture(
        &mem,
        r#"
        CREATE elem:e1 SET noun = 'BOX';
        CREATE panel:p1 SET noun = 'PANE';
        CREATE panel:p2 SET noun = 'PANE';
        INSERT RELATION INTO room_relate [
            { id: room_relate:weak, in: panel:p2, out: elem:e1, room_num: 'R102', inside_count: 4, center_dist: 0.5 },
            { id: room_relate:strong, in: panel:p1, out: elem:e1, room_num: 'R101', inside_count: 8, center_dist: 1.5 }
        ];
        RETURN fn::room_num_of(elem:e1);
        "#,
    )
    .await;
    let verdict = out.last().unwrap().as_ref().expect("room_num_of");
    assert_eq!(
        verdict, r#"{"Strand":"R101"}"#,
        "inside_count 高者应胜出: {out:?}"
    );
}

// ───────────────────────── 双跑：mem ↔ fork 行为对拍 ─────────────────────────

/// ADR-010 D13 的行为在两个引擎上必须一致：`INSERT RELATION` 撞 id 静默保留旧行。
/// 普通表 `INSERT` 撞 id 的行为也一并对拍（写回重放的语句里两类都有）。
#[tokio::test(flavor = "multi_thread")]
async fn dual_insert_id_collision_behavior_agrees() {
    let Some((mem, fork, _guard)) = dual_dbs("insert_collision").await else {
        return;
    };
    assert_dual_same(
        "insert_collision",
        &mem,
        &fork,
        &[
            "CREATE pe:a SET noun = 'ZONE'; CREATE pe:b SET noun = 'BRAN';",
            "INSERT RELATION INTO rel_t [{ id: rel_t:dup, in: pe:a, out: pe:b, tag: 'first' }];",
            // 撞 id：D13 说 fork 服务器静默保留旧行——mem 引擎必须同款。
            "INSERT RELATION INTO rel_t [{ id: rel_t:dup, in: pe:a, out: pe:b, tag: 'second' }];",
            "SELECT tag FROM rel_t ORDER BY id;",
            "INSERT INTO plain_t { id: plain_t:dup, v: 1 };",
            "INSERT INTO plain_t { id: plain_t:dup, v: 2 };",
            "SELECT v FROM plain_t ORDER BY id;",
        ],
    )
    .await;
}

async fn owner_block(db: &Surreal<Any>, owner: &str) -> Vec<String> {
    let mut response = db
        .query(format!("SELECT VALUE id FROM {owner}<-pe_owner ORDER BY id"))
        .await.expect("读 owner 块传输").check().expect("读 owner 块");
    let mut ids = response
        .take::<Vec<surrealdb::sql::Thing>>(0)
        .expect("解码边 id")
        .into_iter()
        .map(|thing| thing.to_string())
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

/// `DELETE pe_owner:[owner, NONE]..=[owner, ..]` 要正好圈住这一个 owner 的全部槽位。
/// `..` 排在所有槽位号之上），而生产写回落在 rocksdb 后端的 fork 服务器上、
/// 暂存与本仓全部回归跑在 mem 引擎上——两边值序但凡有出入，失败形态是静默把
/// 语句一律由生产渲染函数 [`render_pe_owner_replace`] 现渲染，不在这里抄一份字面量：
#[tokio::test(flavor = "multi_thread")]
async fn dual_pe_owner_owner_range_delete_agrees() {
    use crate::data_interface::cata_closure::render_pe_owner_replace;
    let Some((mem, fork, _guard)) = dual_dbs("pe_owner_range").await else {
        return;
    };
    let owner_a = RefU64((16189u64 << 32) | 0);
    let owner_b = RefU64((16189u64 << 32) | 1);
    let key_a = owner_a.to_pe_key();
    let key_b = owner_b.to_pe_key();
    let children = (0..4)
        .map(|i| RefU64((24381u64 << 32) | (34109 + i)))
        .collect::<Vec<_>>();
    let seed_a = render_pe_owner_replace(&key_a, &children[..3]).expect("render owner A");
    let seed_b = render_pe_owner_replace(&key_b, &[children[0], children[3]]).expect("render B");
    let shrink_a = render_pe_owner_replace(&key_a, &children[1..2]).expect("render shrunk A");
    let bare_range_delete = format!("DELETE pe_owner:[{key_a}, NONE]..=[{key_a}, ..];");

    // 唯一索引在场是前提：issue #14 的原始故障就是换槽重插撞 `unique_pe_owner`。
    let schema = "DEFINE TABLE pe_owner TYPE RELATION IN pe OUT pe SCHEMALESS; \
                  DEFINE INDEX unique_pe_owner ON pe_owner FIELDS in, out UNIQUE;";
    let readback = "SELECT id, in FROM pe_owner ORDER BY id;";
    assert_dual_same(
        "pe_owner_range",
        &mem,
        &fork,
        &[
            schema,
            &seed_a,
            &seed_b,
            readback,
            &bare_range_delete,
            readback,
            &seed_a,
            &shrink_a,
            &shrink_a,
            readback,
        ],
    )
    .await;
    let survivor = format!("pe_owner:[{key_a}, 0]");
    let b_block = vec![format!("pe_owner:[{key_b}, 0]"), format!("pe_owner:[{key_b}, 1]"),];
    for (engine, db) in [("mem", &mem), ("fork", &fork)] {
        assert_eq!(owner_block(db, &key_a).await, vec![survivor.clone()], "[{engine}] 缩短后的尾槽必须全部删除");
        assert_eq!(owner_block(db, &key_b).await, b_block, "[{engine}] owner 前缀范围删除不能越界到相邻 owner");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dual_transaction_semantics_agree() {
    let Some((mem, fork, _guard)) = dual_dbs("transactions").await else {
        return;
    };
    assert_dual_same(
        "transactions",
        &mem,
        &fork,
        &[
            "BEGIN; CREATE tx_t:a SET v = 1; CREATE tx_t:a SET v = 2; COMMIT;",
            "SELECT * FROM tx_t;",
            "BEGIN; CREATE tx_t:b SET v = 1; CANCEL;",
            "SELECT * FROM tx_t;",
            "BEGIN; CREATE tx_t:c SET v = 1; THROW 'boom'; COMMIT;",
            "SELECT * FROM tx_t;",
            "BEGIN; CREATE tx_t:d SET v = 4; UPSERT tx_t:e SET v = 5; COMMIT;",
            "SELECT v FROM tx_t ORDER BY id;",
        ],
    )
    .await;
}

/// record id 形制与类型转换对拍：`⟨⟩`、数组 id、`type::thing`、字符串投射。
#[tokio::test(flavor = "multi_thread")]
async fn dual_record_id_shapes_agree() {
    let Some((mem, fork, _guard)) = dual_dbs("record_ids").await else {
        return;
    };
    assert_dual_same(
        "record_ids",
        &mem,
        &fork,
        &[
            r#"CREATE pe:⟨4000000001_10⟩ SET noun = 'PIPE', name = 'p1';"#,
            r#"CREATE pe:['4000000001_10', 5] SET noun = 'PIPE_H';"#,
            "SELECT * FROM pe ORDER BY id;",
            "RETURN type::thing('pe', '4000000001_10');",
            "RETURN record::id(pe:⟨4000000001_10⟩);",
            r#"RETURN <string> pe:⟨4000000001_10⟩;"#,
            "RETURN pe:⟨4000000001_10⟩ == type::thing('pe', '4000000001_10');",
        ],
    )
    .await;
}

/// 生成产物（inst_geo.pts 等）就是这类形态。
#[tokio::test(flavor = "multi_thread")]
async fn dual_schemaless_bare_objects_agree() {
    let Some((mem, fork, _guard)) = dual_dbs("bare_objects").await else {
        return;
    };
    assert_dual_same(
        "bare_objects",
        &mem,
        &fork,
        &[
            "UPSERT inst_geo:x CONTENT { pts: [{ x: 1.0, y: 2.0, z: 3.0 }], meta: { hash: 'abc', n: 3 }, arr: [1, 2, 3] };",
            "SELECT * FROM inst_geo;",
            "UPDATE inst_geo:x SET meta.n += 1, arr += 4;",
            "SELECT VALUE meta.n FROM inst_geo;",
            "SELECT VALUE arr FROM inst_geo;",
            "UPSERT world_trans:⟨123_45⟩ CONTENT { m: [1,0,0,0, 0,1,0,0, 0,0,1,0, 0,0,0,1] };",
            "SELECT * FROM world_trans;",
        ],
    )
    .await;
}

/// `inst_relate` 增加 `anc: array<int>`（RefU64 打包祖先链）与 `dbnum: int` 之后，
/// 2.1.4 上「普通索引 + CONTAINS」这条主路线是否成立。
/// 1. 行为对拍：数组列/标量列索引 DEFINE 合法、CONTAINS / CONTAINSANY / dbnum
///    过滤在 mem 与 fork 上结果一致，i64::MAX 边界值往返保真；
/// 2. 标量索引绝对断言（备选路线地板）：`dbnum = n` 的 EXPLAIN 走 `idx_ir_dbnum`；
/// 3. 数组索引绝对断言（主路线 Go/No-Go）：`anc CONTAINS n` 的 EXPLAIN 走
/// 与暂存建库共用的 `INST_RELATE_INDEX_SQL` 首行靠它退役 zone_refno 索引
/// （fork 侧已实测；这里连 mem 一起钉住，防升级回归）。
#[tokio::test(flavor = "multi_thread")]
async fn dual_inst_relate_anc_u64_contains_index_agrees() {
    let Some((mem, fork, _guard)) = dual_dbs("anc_u64_index").await else {
        return;
    };
    let site = RefU64((24383u64 << 32) | 1).0;
    let zone = RefU64((24383u64 << 32) | 66457).0;
    let pipe = RefU64((24383u64 << 32) | 66458).0;
    let bran = RefU64((24383u64 << 32) | 66459).0;
    let leaf_a = RefU64((24383u64 << 32) | 70001).0;
    let leaf_b = RefU64((24383u64 << 32) | 70002).0;
    let other_zone = RefU64((17496u64 << 32) | 195578).0;
    let leaf_c = RefU64((17496u64 << 32) | 200001).0;
    let boundary = i64::MAX as u64;

    // 生产形制：inst_relate 是 pe -> inst_info 的 RELATION 边表（schemaless 裸字段）。
    let schema = "DEFINE TABLE inst_relate TYPE RELATION IN pe OUT inst_info SCHEMALESS; \
                  DEFINE INDEX IF NOT EXISTS idx_ir_anc ON TABLE inst_relate COLUMNS anc; \
                  DEFINE INDEX IF NOT EXISTS idx_ir_dbnum ON TABLE inst_relate COLUMNS dbnum;";
    let seed = format!(
        "CREATE pe:a SET noun = 'BOX'; CREATE pe:b SET noun = 'BOX'; CREATE pe:c SET noun = 'BOX'; \
         CREATE inst_info:h1; CREATE inst_info:h2; CREATE inst_info:h3; \
         INSERT RELATION INTO inst_relate [\
            {{ id: inst_relate:ra, in: pe:a, out: inst_info:h1, dbnum: 7997, anc: [{leaf_a}, {bran}, {pipe}, {zone}, {site}], aabb: {{ d: [0,0,0,1,1,1] }} }}, \
            {{ id: inst_relate:rb, in: pe:b, out: inst_info:h2, dbnum: 7997, anc: [{leaf_b}, {bran}, {pipe}, {zone}, {site}], aabb: {{ d: [1,1,1,2,2,2] }} }}, \
            {{ id: inst_relate:rc, in: pe:c, out: inst_info:h3, dbnum: 7999, anc: [{leaf_c}, {other_zone}, {site}], aabb: {{ d: [2,2,2,3,3,3] }} }}\
         ];"
    );
    let q_bran = format!(
        "SELECT VALUE record::id(id) FROM inst_relate WHERE anc CONTAINS {bran} AND aabb.d != none ORDER BY id;"
    );
    let q_zone = format!(
        "SELECT VALUE record::id(id) FROM inst_relate WHERE anc CONTAINS {zone} AND aabb.d != none ORDER BY id;"
    );
    let q_site = format!(
        "SELECT VALUE record::id(id) FROM inst_relate WHERE anc CONTAINS {site} AND aabb.d != none ORDER BY id;"
    );
    // dbnum 是按库补丁式刷新的过滤键（P3 衔接），与 anc 组合必须可用。
    let q_site_dbnum = format!(
        "SELECT VALUE record::id(id) FROM inst_relate WHERE anc CONTAINS {site} AND dbnum = 7999 ORDER BY id;"
    );
    let q_multi = format!(
        "SELECT VALUE record::id(id) FROM inst_relate WHERE anc CONTAINSANY [{zone}, {other_zone}] ORDER BY id;"
    );
    let seed_boundary = format!(
        "CREATE pe:bmax SET noun = 'BOX'; CREATE inst_info:hmax; \
         INSERT RELATION INTO inst_relate [{{ id: inst_relate:rmax, in: pe:bmax, out: inst_info:hmax, dbnum: 1, anc: [{boundary}], aabb: {{ d: [0,0,0,1,1,1] }} }}];"
    );
    let q_boundary = format!("SELECT VALUE anc FROM inst_relate WHERE anc CONTAINS {boundary};");
    assert_dual_same(
        "anc_u64_index",
        &mem,
        &fork,
        &[
            schema,
            &seed,
            &q_bran,
            &q_zone,
            &q_site,
            &q_site_dbnum,
            &q_multi,
            &seed_boundary,
            &q_boundary,
            "REMOVE INDEX IF EXISTS idx_inst_relate_zone_refno ON TABLE inst_relate;",
            "REMOVE INDEX IF EXISTS idx_gone ON TABLE table_never_created;",
            "DEFINE INDEX IF NOT EXISTS idx_ir_tmp ON TABLE inst_relate COLUMNS generic;",
            "REMOVE INDEX IF EXISTS idx_ir_tmp ON TABLE inst_relate;",
            "REMOVE INDEX IF EXISTS idx_ir_tmp ON TABLE inst_relate;",
            "INFO FOR TABLE inst_relate;",
        ],
    )
    .await;
    for (engine, db) in [("mem", &mem), ("fork", &fork)] {
        let plan = exec_capture(db, "SELECT * FROM inst_relate WHERE dbnum = 7999 EXPLAIN;").await;
        let text = plan[0].as_ref().expect("dbnum EXPLAIN 应可执行");
        assert!(text.contains("idx_ir_dbnum"), "[{engine}] 标量等值过滤应走 idx_ir_dbnum 索引，plan: {text}");
    }
    for (engine, db) in [("mem", &mem), ("fork", &fork)] {
        let plan = exec_capture(db, &format!("SELECT * FROM inst_relate WHERE anc CONTAINS {bran} EXPLAIN;")).await;
        let text = plan[0].as_ref().expect("anc EXPLAIN 应可执行");
        assert!(text.contains("idx_ir_anc"), "[{engine}] anc CONTAINS 应走 idx_ir_anc 索引（主路线 Go/No-Go 判据），plan: {text}");
    }
}

/// P1 判据（层级查询优化方案 P1 写入侧）：`fn::refno_u64` / `fn::anc_u64`
/// 在 2.1.4 上**真的定义得进、执行得对**。
/// `DEFINE FUNCTION OVERWRITE` 或闭包（`|$a| …`）若在 2.1.4 不合法，两引擎会
/// 再逐个执行：字符串 id / 历史数组 id 打包、owner 链上溯（NONE 与 pe:0_0
/// （`save_instance_data` 的 INSERT RELATION、`gen_cata_geos` 的 RELATE SET）
/// 一并钉 P3 读侧便捷层 `fn::zone_u64` / `fn::site_u64`（anc 尾部定位，
/// 24383 族 SITE.owner→pe:0_0 哨兵被滤、链止于 SITE（无 WORL 形），24384 族
/// `array::at` 负下标与 `%` 若在 2.1.4 不合法，同样靠在场断言防假绿。
/// 注意两个 helper 是**位置**判定不是名词判定（免责口径见 common.surql 定义处
/// ZONE/SITE。
#[tokio::test(flavor = "multi_thread")]
async fn dual_anc_u64_functions_execute_and_agree() {
    let Some((mem, fork, _guard)) = dual_dbs("anc_u64_fns").await else {
        return;
    };
    for (engine, db) in [("mem", &mem), ("fork", &fork)] {
        replay_startup_defines(db)
            .await
            .unwrap_or_else(|e| panic!("[{engine}] 启动 DEFINE 重放失败: {e}"));
        let info = info_for_db(db).await;
        for function in [
            "fn::refno_u64",
            "fn::anc_u64",
            "fn::zone_u64",
            "fn::site_u64",
        ] {
            assert!(
                info.contains(function),
                "[{engine}] 启动重放后 {function} 必须在场——define_common_functions \
                 吞逐语句错误，缺失说明 common.surql 里该定义没被 2.1.4 接受"
            );
        }
    }

    let site = RefU64((24383u64 << 32) | 1).0;
    let zone = RefU64((24383u64 << 32) | 66457).0;
    let pipe = RefU64((24383u64 << 32) | 66458).0;
    let bran = RefU64((24383u64 << 32) | 66459).0;

    // owner 链：SITE.owner → pe:0_0（null 哨兵）；链顶之上的多余跳是 NONE——
    // 24384 族是生产形：WORL（pe:24384_0，ref1=0）行不入库、owner 悬空指向它，
    let seed = "CREATE pe:0_0; \
         CREATE pe:24383_1 SET noun='SITE', dbnum=7997, owner=pe:0_0; \
         CREATE pe:24383_66457 SET noun='ZONE', dbnum=7997, owner=pe:24383_1; \
         CREATE pe:24383_66458 SET noun='PIPE', dbnum=7997, owner=pe:24383_66457; \
         CREATE pe:24383_66459 SET noun='BRAN', dbnum=7997, owner=pe:24383_66458; \
         CREATE pe:['24383_66459', 5] SET noun='BRAN'; \
         CREATE pe:24384_2 SET noun='SITE', dbnum=7998, owner=pe:24384_0; \
         CREATE pe:24384_3 SET noun='ZONE', dbnum=7998, owner=pe:24384_2; \
         CREATE pe:24384_4 SET noun='EQUI', dbnum=7998, owner=pe:24384_3; \
         CREATE inst_info:h1; CREATE inst_geo:g1;";
    // 函数调用与 `pe:x.dbnum` 字段访问出现在字面量值位的形态 1:1——这是
    // 回填（backfill_inst_relate_anc）与搬家重算（render_anc_repair_statements）
    let insert_inst_relate = "insert relation into inst_relate [{id: inst_relate:⟨24383_66459⟩, \
         in: pe:24383_66459, out: inst_info:h1, generic: 'BOX', \
         anc: fn::anc_u64(pe:24383_66459), dbnum: pe:24383_66459.dbnum, \
         has_cata_neg: false, solid: true}];";
    let relate_tubi = "relate pe:24383_66459->tubi_relate:[pe:24383_66459, 0]->inst_geo:g1 \
         set bore_size=100, anc=fn::anc_u64(pe:24383_66459), dbnum=pe:24383_66459.dbnum;";
    assert_dual_same(
        "anc_u64_fns",
        &mem,
        &fork,
        &[
            seed,
            "RETURN fn::refno_u64(pe:24383_66459);",
            "RETURN fn::refno_u64(pe:['24383_66459', 5]);",
            "RETURN fn::anc_u64(pe:24383_66459);",
            "RETURN fn::anc_u64(pe:24383_99999);",
            "RETURN fn::zone_u64(fn::anc_u64(pe:24383_66459));",
            "RETURN fn::site_u64(fn::anc_u64(pe:24383_66459));",
            "RETURN fn::anc_u64(pe:24384_4);",
            "RETURN fn::zone_u64(fn::anc_u64(pe:24384_4));",
            "RETURN fn::site_u64(fn::anc_u64(pe:24384_4));",
            "RETURN fn::zone_u64([]);",
            insert_inst_relate,
            "SELECT VALUE anc FROM inst_relate;",
            "SELECT VALUE dbnum FROM inst_relate;",
            "SELECT VALUE fn::zone_u64(anc) FROM inst_relate;",
            relate_tubi,
            "SELECT VALUE anc FROM tubi_relate;",
        ],
    )
    .await;
    let packed = |refno: u64| format!(r#"{{"Number":{{"Int":{refno}}}}}"#);
    let chain = format!(
        r#"{{"Array":[{},{},{},{}]}}"#,
        packed(bran),
        packed(pipe),
        packed(zone),
        packed(site)
    );
    let site_worl = RefU64((24384u64 << 32) | 2).0;
    let zone_worl = RefU64((24384u64 << 32) | 3).0;
    for (engine, db) in [("mem", &mem), ("fork", &fork)] {
        let out = exec_capture(db, "RETURN fn::refno_u64(pe:24383_66459);").await;
        assert_eq!(out[0].as_deref(), Ok(packed(bran).as_str()), "[{engine}] refno_u64 打包值必须等于 RefU64 的 high<<32|low");
        let out = exec_capture(db, "RETURN fn::anc_u64(pe:24383_66459);").await;
        assert_eq!(out[0].as_deref(), Ok(chain.as_str()), "[{engine}] anc_u64 必须是自身→SITE 的打包链（哨兵滤净、顺序保真）");
        let out = exec_capture(db, "SELECT VALUE anc FROM inst_relate;").await;
        assert_eq!(
            out[0].as_deref(),
            Ok(format!(r#"{{"Array":[{chain}]}}"#).as_str()),
            "[{engine}] 生产 INSERT 字面量写出的 anc 必须落成同一条链"
        );
        let out = exec_capture(db, "SELECT VALUE dbnum FROM inst_relate;").await;
        assert_eq!(
            out[0].as_deref(),
            Ok(r#"{"Array":[{"Number":{"Int":7997}}]}"#),
            "[{engine}] 生产 INSERT 字面量写出的 dbnum 必须取自 pe 行"
        );
        let out = exec_capture(db, "RETURN fn::zone_u64(fn::anc_u64(pe:24383_66459));").await;
        assert_eq!(out[0].as_deref(), Ok(packed(zone).as_str()), "[{engine}] 链止于 SITE 的尾形下 zone_u64 必须取到倒数第 2 的 ZONE");
        let out = exec_capture(db, "RETURN fn::site_u64(fn::anc_u64(pe:24383_66459));").await;
        assert_eq!(out[0].as_deref(), Ok(packed(site).as_str()), "[{engine}] 链止于 SITE 的尾形下 site_u64 必须取到链尾 SITE");
        let out = exec_capture(db, "RETURN fn::zone_u64(fn::anc_u64(pe:24384_4));").await;
        assert_eq!(out[0].as_deref(), Ok(packed(zone_worl).as_str()), "[{engine}] 含 WORL 尾形下 zone_u64 必须取到倒数第 3 的 ZONE");
        let out = exec_capture(db, "RETURN fn::site_u64(fn::anc_u64(pe:24384_4));").await;
        assert_eq!(out[0].as_deref(), Ok(packed(site_worl).as_str()), "[{engine}] 含 WORL 尾形下 site_u64 必须取到倒数第 2 的 SITE");
    }
}

/// P4 判据（写时物化）：平表副本三件套在 2.1.4 上**写得进、扫得动、读得对**。
/// 2. 指针+副本**同语句** UPDATE（`update_inst_relate_aabbs_by_refnos` 的 aabb
/// 3. 清扫语句（`sweep_inst_relate_flat`）：LET 圈行 + UPDATE SET 值位里的
#[tokio::test(flavor = "multi_thread")]
async fn dual_inst_relate_flat_materialization_agrees() {
    let Some((mem, fork, _guard)) = dual_dbs("flat_mat").await else {
        return;
    };
    let wt_a = serde_json::to_string(&bevy_transform::prelude::Transform::IDENTITY).unwrap();
    let wt_b = serde_json::to_string(&bevy_transform::prelude::Transform::from_xyz(1.0, 2.0, 3.0)).unwrap();
    let aabb_a = serde_json::to_string(&parry3d::bounding_volume::Aabb::new(
        parry3d::math::Point::new(0.0f32, 0.0, 0.0),
        parry3d::math::Point::new(1.0f32, 1.0, 1.0),
    ))
    .unwrap();
    let edge_t = serde_json::to_string(&bevy_transform::prelude::Transform::from_xyz(9.0, 0.0, 0.0)).unwrap();

    // 图形：inst_info:i1 挂三条 geo_relate 边——g1（可见+meshed+Pos，唯一入选）、
    // g2（未 meshed）、g3（Neg）；inst_info:i2 无边（insts_flat 应落空数组而非 NONE）。
    let seed = format!(
        "CREATE pe:24383_1 SET noun='SITE', dbnum=7997; \
         CREATE inst_info:i1; CREATE inst_info:i2; \
         CREATE inst_geo:g1 SET meshed = true; CREATE inst_geo:g2; \
         CREATE inst_geo:g3 SET meshed = true; \
         CREATE trans:t1 SET d = {wt_a}; CREATE trans:t2 SET d = {wt_b}; \
         CREATE trans:te SET d = {edge_t}; \
         CREATE aabb:a1 SET d = {aabb_a}; \
         INSERT RELATION INTO geo_relate [\
            {{ id: 'e1', in: inst_info:i1, out: inst_geo:g1, trans: trans:te, visible: true, geo_type: 'Pos' }}, \
            {{ id: 'e2', in: inst_info:i1, out: inst_geo:g2, trans: trans:te, visible: true, geo_type: 'Pos' }}, \
            {{ id: 'e3', in: inst_info:i1, out: inst_geo:g3, trans: trans:te, visible: true, geo_type: 'Neg' }}\
         ];"
    );
    let create_normal = format!(
        "INSERT RELATION INTO inst_relate [{{id: inst_relate:⟨24383_100⟩, in: pe:24383_1, \
         out: inst_info:i1, world_trans: trans:t1, world_trans_d: {wt_a}, generic: 'BOX', \
         anc: [42], dbnum: 7997, has_cata_neg: false, solid: true}}];"
    );
    let create_tubi = format!(
        "INSERT RELATION INTO inst_relate [{{id: inst_relate:⟨24383_101⟩, in: pe:24383_1, \
         out: inst_info:i2, world_trans: trans:t1, world_trans_d: {wt_a}, aabb: aabb:a1, \
         aabb_d: {aabb_a}, generic: 'TUBI', anc: [42], dbnum: 7997, \
         has_cata_neg: false, solid: true}}];"
    );
    let refresh_aabb = format!("UPDATE inst_relate:⟨24383_100⟩ SET aabb = aabb:a1, aabb_d = {aabb_a};");
    let cheap_transform = format!("UPDATE inst_relate:⟨24383_100⟩ SET world_trans = trans:t2, world_trans_d = {wt_b};");
    // 清扫（sweep_inst_relate_flat 同形，BATCH 缩到 10；2026-08-20 起值位带
    // booled_id 优先的 IF——UPDATE 记录上下文里的 IF/ELSE + 图遍历双分支）。
    // 按无成品处理），这里同步跟上——`string::lowercase(booled_id ?? '')` 在 UPDATE
    let sweep = "LET $rows = SELECT VALUE id FROM inst_relate WHERE insts_flat = NONE AND aabb.d != none LIMIT 10;\n\
         UPDATE $rows SET insts_flat = IF booled_id != NONE AND booled_id != '' \
         AND string::lowercase(booled_id ?? '') != 'none' THEN \
         [{ geo_hash: booled_id }] ELSE (SELECT trans.d AS transform, record::id(out) AS geo_hash \
         FROM out->geo_relate WHERE visible && out.meshed && trans.d != none && geo_type='Pos') END, \
         aabb_d = aabb.d, world_trans_d = world_trans.d RETURN NONE;\n\
         RETURN array::len($rows);";
    // 读侧两形态（FROM 显式记录列表定序，避开 2.1.4 `SELECT VALUE … ORDER BY` 的坑）。
    let read_flat = "SELECT in AS refno, generic, aabb_d AS world_aabb, \
         world_trans_d AS world_trans, insts_flat AS insts \
         FROM [inst_relate:⟨24383_100⟩, inst_relate:⟨24383_101⟩];";
    let read_slim = "SELECT in AS refno, generic, aabb.d AS world_aabb, \
         world_trans.d AS world_trans, \
         (SELECT trans.d AS transform, record::id(out) AS geo_hash FROM out->geo_relate \
         WHERE visible && out.meshed && trans.d != none && geo_type='Pos') AS insts \
         FROM [inst_relate:⟨24383_100⟩, inst_relate:⟨24383_101⟩];";
    assert_dual_same(
        "flat_mat",
        &mem,
        &fork,
        &[&seed, &create_normal, &create_tubi, &refresh_aabb, &cheap_transform, sweep, read_flat, read_slim, sweep,],
    )
    .await;
    for (engine, db) in [("mem", &mem), ("fork", &fork)] {
        let flat = exec_capture(db, read_flat).await;
        let slim = exec_capture(db, read_slim).await;
        assert_eq!(flat[0], slim[0], "[{engine}] 平表副本投影必须与解引用投影逐字段相等（读侧两段式的根据）");
        let swept = exec_capture(db, sweep).await;
        assert_eq!(
            swept[2].as_deref(),
            Ok(r#"{"Number":{"Int":0}}"#),
            "[{engine}] 清扫后不应再有 insts_flat = NONE 且对读者可见的行"
        );
        let insts = exec_capture(
            db,
            "SELECT VALUE insts_flat.geo_hash \
             FROM [inst_relate:⟨24383_100⟩, inst_relate:⟨24383_101⟩];",
        )
        .await;
        assert_eq!(
            insts[0].as_deref(),
            Ok(r#"{"Array":[{"Array":[{"Strand":"g1"}]},{"Array":[]}]}"#),
            "[{engine}] insts_flat 应只含可见+meshed+Pos 的边（g2 未 meshed、g3 是 Neg 都不得入选）"
        );
    }
}

/// 旧代码时代所有已布尔的行都是「先被清扫回填成正体、后写 booled_id」的形态
/// （RM13 事故基线 `docs/evidence/2026-08-20-rm13-dome-live/baseline-db.json`），
/// `booled_id` 有值（空串与任意大小写的字面 'none' 当缺失）且 `insts_flat`
/// - 200：booled_id='b9'，insts_flat=带缩放正体 → 修成 `[{ geo_hash: 'b9' }]`，
/// - 201：无 booled_id，正体 → 逐字节不动；
/// - 202：booled_id=''（空串脏值）→ 不动；
/// - 203：booled_id='NONE'（大小写字面脏值，钉 string::lowercase）→ 不动；
/// - 204：booled_id='b5'，insts_flat=[] → 修；
/// - 205：booled_id='b7'，insts_flat=NONE 且**无 aabb**（NONE 清扫因 aabb 谓词
/// - 206：booled_id='b6'，已是成品 → 不圈（幂等）。
#[tokio::test(flavor = "multi_thread")]
async fn dual_booled_flat_repair_converges() {
    let Some((mem, fork, _guard)) = dual_dbs("booled_repair").await else {
        return;
    };
    let tf_scaled = serde_json::to_string(&bevy_transform::prelude::Transform::from_scale(glam::Vec3::new(1.0, 1.0, 234.0)))
    .unwrap();
    let seed = format!(
        "CREATE pe:24383_2 SET noun='SITE', dbnum=7997; CREATE inst_info:i9; \
         INSERT RELATION INTO inst_relate [\
            {{ id: inst_relate:⟨24383_200⟩, in: pe:24383_2, out: inst_info:i9, dbnum: 7997, \
               booled_id: 'b9', insts_flat: [{{ transform: {tf_scaled}, geo_hash: 'pos1' }}] }}, \
            {{ id: inst_relate:⟨24383_201⟩, in: pe:24383_2, out: inst_info:i9, dbnum: 7997, \
               insts_flat: [{{ transform: {tf_scaled}, geo_hash: 'pos2' }}] }}, \
            {{ id: inst_relate:⟨24383_202⟩, in: pe:24383_2, out: inst_info:i9, dbnum: 7997, \
               booled_id: '', insts_flat: [{{ geo_hash: 'pos3' }}] }}, \
            {{ id: inst_relate:⟨24383_203⟩, in: pe:24383_2, out: inst_info:i9, dbnum: 7997, \
               booled_id: 'NONE', insts_flat: [{{ geo_hash: 'pos4' }}] }}, \
            {{ id: inst_relate:⟨24383_204⟩, in: pe:24383_2, out: inst_info:i9, dbnum: 7997, \
               booled_id: 'b5', insts_flat: [] }}, \
            {{ id: inst_relate:⟨24383_205⟩, in: pe:24383_2, out: inst_info:i9, dbnum: 7997, \
               booled_id: 'b7' }}, \
            {{ id: inst_relate:⟨24383_206⟩, in: pe:24383_2, out: inst_info:i9, dbnum: 7997, \
               booled_id: 'b6', insts_flat: [{{ geo_hash: 'b6' }}] }}\
         ];"
    );
    // 修复段（sweep_inst_relate_flat 修复循环同形，BATCH 缩到 10）。函数实参
    // `?? ''` / `?? []` 兜底不是装饰：生产 8009 对 NONE 实参直接报错（AND/OR
    // 不短路），mem/fork 反而容忍——本用例双跑只能证后两者，生产形态以
    let repair = "LET $rows = SELECT VALUE id FROM inst_relate \
         WHERE booled_id != NONE AND booled_id != '' AND string::lowercase(booled_id ?? '') != 'none' \
         AND (insts_flat = NONE OR array::first(insts_flat ?? []).geo_hash != booled_id) LIMIT 10;\n\
         UPDATE $rows SET insts_flat = [{ geo_hash: booled_id }] RETURN NONE;\n\
         RETURN array::len($rows);";
    let mismatch_probe = "RETURN array::len((SELECT VALUE id FROM inst_relate \
         WHERE booled_id != NONE AND booled_id != '' AND string::lowercase(booled_id ?? '') != 'none' \
         AND (insts_flat = NONE OR array::first(insts_flat ?? []).geo_hash != booled_id) \
         LIMIT 1)) > 0;";
    let read_untouched = "SELECT VALUE insts_flat FROM [inst_relate:⟨24383_201⟩, \
         inst_relate:⟨24383_202⟩, inst_relate:⟨24383_203⟩];";
    let read_hashes = "SELECT VALUE insts_flat.geo_hash FROM [inst_relate:⟨24383_200⟩, \
         inst_relate:⟨24383_204⟩, inst_relate:⟨24383_205⟩, inst_relate:⟨24383_206⟩];";
    assert_dual_same("booled_repair", &mem, &fork, &[&seed]).await;
    for (engine, db) in [("mem", &mem), ("fork", &fork)] {
        let before = exec_capture(db, read_untouched).await;
        let dirty = exec_capture(db, mismatch_probe).await;
        assert_eq!(
            dirty[0].as_deref(),
            Ok(r#"{"Bool":true}"#),
            "[{engine}] 修复前 mismatch 探针必须探到脏行"
        );
        let round1 = exec_capture(db, repair).await;
        assert_eq!(
            round1[2].as_deref(),
            Ok(r#"{"Number":{"Int":3}}"#),
            "[{engine}] 首轮必须恰好圈 200/204/205 三行：{round1:?}"
        );
        let after = exec_capture(db, read_untouched).await;
        assert_eq!(before, after, "[{engine}] 无成品 / 空串 / 字面 'NONE' 的行必须逐字节不动");
        let hashes = exec_capture(db, read_hashes).await;
        assert_eq!(
            hashes[0].as_deref(),
            Ok(concat!(
                r#"{"Array":[{"Array":[{"Strand":"b9"}]},{"Array":[{"Strand":"b5"}]},"#,
                r#"{"Array":[{"Strand":"b7"}]},{"Array":[{"Strand":"b6"}]}]}"#
            )),
            "[{engine}] 脏行必须收敛到成品 geo_hash，已收敛行保持原值"
        );
        let keys = exec_capture(db, "RETURN array::len(object::keys(inst_relate:⟨24383_200⟩.insts_flat[0]));").await;
        assert_eq!(
            keys[0].as_deref(),
            Ok(r#"{"Number":{"Int":1}}"#),
            "[{engine}] 成品实例只带 geo_hash 一个键，不得夹带 transform（读端 default 落单位变换）"
        );
        let round2 = exec_capture(db, repair).await;
        assert_eq!(
            round2[2].as_deref(),
            Ok(r#"{"Number":{"Int":0}}"#),
            "[{engine}] 第二轮必须圈 0 行——修复段的自收敛终止条件"
        );
        let clean = exec_capture(db, mismatch_probe).await;
        assert_eq!(
            clean[0].as_deref(),
            Ok(r#"{"Bool":false}"#),
            "[{engine}] 收敛后 mismatch 探针必须探不到——复核与启动探针共用这形态"
        );

        // 标记点查（record id SELECT 套 array::len，表尚不存在时也要稳定回 false）
        // 与落标记 UPSERT。completed_at 是 time::now()，跨引擎必然不同，因此
        let probe = "RETURN array::len((SELECT VALUE id \
             FROM queue_control:booled_flat_repair_migration)) > 0;";
        let absent = exec_capture(db, probe).await;
        assert_eq!(
            absent[0].as_deref(),
            Ok(r#"{"Bool":false}"#),
            "[{engine}] 表/行不存在时标记点查必须稳定回 false"
        );
        let landed = exec_capture(
            db,
            "UPSERT queue_control:booled_flat_repair_migration SET spec = 'dual', \
             repaired = 3, completed_at = time::now() RETURN NONE;",
        )
        .await;
        assert!(landed[0].is_ok(), "[{engine}] 落标记 UPSERT 必须可执行");
        let present = exec_capture(db, probe).await;
        assert_eq!(
            present[0].as_deref(),
            Ok(r#"{"Bool":true}"#),
            "[{engine}] 标记落下后点查必须回 true"
        );
    }
}

/// （函数体、事件、分析器一字不差），`fn::room_num_of` 的执行结果也一致。
#[tokio::test(flavor = "multi_thread")]
async fn dual_startup_define_replay_info_parity() {
    let Some((mem, fork, _guard)) = dual_dbs("define_parity").await else {
        return;
    };
    replay_startup_defines(&mem).await.expect("mem replay");
    replay_startup_defines(&fork).await.expect("fork replay");
    let mem_info = info_for_db(&mem).await;
    let fork_info = info_for_db(&fork).await;
    assert_eq!(mem_info, fork_info, "启动 DEFINE 重放后的 INFO FOR DB 应一字不差");
    assert_dual_same(
        "define_parity_exec",
        &mem,
        &fork,
        &[
            r#"
            CREATE elem:e1 SET noun = 'BOX';
            CREATE panel:p1 SET noun = 'PANE';
            INSERT RELATION INTO room_relate [
                { id: room_relate:r1, in: panel:p1, out: elem:e1, room_num: 'R201', inside_count: 6, center_dist: 2.0 }
            ];
            RETURN fn::room_num_of(elem:e1);
            "#,
        ],
    )
    .await;
}

/// 行与软删元素行被谓词排除、区间起点重复行由调用方剔重——mem 与 fork 两引擎行为
/// （`aabb_tree::render_pointer_scan_page`）与本用例共用同一份 SQL。
#[tokio::test(flavor = "multi_thread")]
async fn dual_pointer_scan_pagination_agrees() {
    let Some((mem, fork, _guard)) = dual_dbs("pointer_scan").await else {
        return;
    };

    // 种子：4 个 dbnum 段 × 10 行 current；穿插三类必须被排除的行——版本化历史行
    let mut seed = String::new();
    let mut expected: Vec<String> = Vec::new();
    for dbnum in [7997u32, 8000, 16777, 24381] {
        for elem in 1..=10u32 {
            let id = format!("{dbnum}_{elem}");
            seed.push_str(&format!(
                "UPSERT pe:{id} SET noun = 'BOX', deleted = false;\n\
                 INSERT RELATION INTO inst_relate {{ id: inst_relate:{id}, in: pe:{id}, out: inst_info:{id}, \
                 world_trans: {{ d: {{ t: 1 }} }}, aabb: {{ d: {{ mins: [0.0, 0.0, 0.0], maxs: [1.0, 1.0, 1.0] }} }} }};\n"
            ));
            expected.push(id);
        }
    }
    // 版本化历史行（数组 id，fn::backup_data 遗产形制）：字段齐全也不许进扫描。
    seed.push_str(
        "INSERT RELATION INTO inst_relate { id: inst_relate:['7997_1', 5], in: pe:7997_1, out: inst_info:7997_1, \
         world_trans: { d: { t: 1 } }, aabb: { d: { mins: [0.0, 0.0, 0.0], maxs: [1.0, 1.0, 1.0] } } };\n",
    );
    // 软删元素：inst_relate 行还在（DeleteCleanup 未跑），必须被 in.deleted 谓词排除。
    seed.push_str(
        "UPSERT pe:8000_99 SET noun = 'BOX', deleted = true;\n\
         INSERT RELATION INTO inst_relate { id: inst_relate:8000_99, in: pe:8000_99, out: inst_info:8000_99, \
         world_trans: { d: { t: 1 } }, aabb: { d: { mins: [0.0, 0.0, 0.0], maxs: [1.0, 1.0, 1.0] } } };\n",
    );
    seed.push_str(
        "UPSERT pe:8000_98 SET noun = 'BOX', deleted = false;\n\
         INSERT RELATION INTO inst_relate { id: inst_relate:8000_98, in: pe:8000_98, out: inst_info:8000_98, \
         world_trans: { d: { t: 1 } } };\n",
    );
    assert_dual_same("pointer_scan", &mem, &fork, &[seed.as_str()]).await;

    #[derive(serde::Deserialize)]
    struct WalkRow {
        row_id: String,
    }
    async fn walk(db: &Surreal<Any>, page: usize) -> Vec<String> {
        let mut cursor: Option<String> = None;
        let mut ids = Vec::new();
        loop {
            let sql = crate::fast_model::aabb_tree::render_pointer_scan_page(cursor.as_deref(), page);
            let mut response = db.query(&sql).await.expect("scan page").check().expect("scan page ok");
            let rows: Vec<WalkRow> = response.take(0).expect("decode scan page");
            let fetched = rows.len();
            let mut last = None;
            for row in rows {
                let repeat = cursor.as_deref() == Some(row.row_id.as_str());
                last = Some(row.row_id.clone());
                if !repeat {
                    ids.push(row.row_id);
                }
            }
            if fetched < page {
                break;
            }
            cursor = last;
        }
        ids
    }

    let mem_ids = walk(&mem, 7).await;
    let fork_ids = walk(&fork, 7).await;
    assert_eq!(mem_ids, fork_ids, "两引擎分页轨迹必须一致");
    let mut unique = mem_ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), mem_ids.len(), "分页不得产出重复行: {mem_ids:?}");
    let mut want = expected.clone();
    want.sort();
    assert_eq!(unique, want, "分页结果必须与 current 行集合完全相等（无漏无重、排除行不在场）");

    // 单页扫完整表（page 大于总量）与多页扫描必须同集合。
    let mut single = walk(&mem, 1000).await;
    single.sort();
    assert_eq!(single, want, "单页与多页扫描必须同集合");
}

// ───────── 双跑：元素数据行「批量先删后插」要用到的四种语句形状（rocksdb 批量写回重构 P0-3） ─────────
// `docs/plans/2026-09-06-rocksdb-batch-write-and-cata-dependency-plan.md` §3 D1/D2 把数据面的写法
// 收成「`LET $ids = [..]; DELETE $ids` → 每表一条 `INSERT IGNORE` / `INSERT RELATION IGNORE`」，
// §1.1 #7 把 `datacenter_version` 的逐条 UPDATE 归组成多目标 UPDATE。模型侧的 `render_chunk`
// 已经在 rocksdb 上用前两种，但数据面的表（`pe` / `<NOUN>` / `ATT_UDA` / `pe_owner`）此前只见过
// UPSERT 与 `INSERT IGNORE INTO pe [..]`，多目标 UPDATE 全仓没用过——P1/P3 开工前先让四种形状
// 在两个引擎上双跑，任何一条在 fork（rocksdb）侧不成立，对应处置改回逐条并记进计划。

/// 一条 `SELECT VALUE …` 的结果按类型取回并排序（不经 JSON 文本，避免押 `surrealdb::Value` 的
/// 序列化形状；`SELECT VALUE x … ORDER BY id` 在 2.1 上不合法——排序键必须在选择列里，所以这里
async fn sorted_values<T: serde::de::DeserializeOwned + Ord>(db: &Surreal<Any>, sql: &str) -> Vec<T> {
    let mut out = db
        .query(sql)
        .await.expect("probe transport").check().expect("probe statements").take::<Vec<T>>(0).expect("probe decode");
    out.sort();
    out
}

/// `LET $ids = [pe:a, pe:b]; DELETE $ids;` 只删名单里的记录，邻居一行不动；
#[tokio::test(flavor = "multi_thread")]
async fn dual_array_delete_removes_exactly_the_listed_records() {
    let Some((mem, fork, _guard)) = dual_dbs("array_delete").await else {
        return;
    };
    assert_dual_same(
        "array_delete",
        &mem,
        &fork,
        &[
            "INSERT IGNORE INTO pe [\
               { id: pe:⟨8000_1⟩, noun: 'BRAN' }, { id: pe:⟨8000_2⟩, noun: 'BRAN' }, \
               { id: pe:⟨8000_3⟩, noun: 'EQUI' }];\n\
             INSERT IGNORE INTO BRAN [{ id: BRAN:⟨8000_1⟩, NAME: '/B1' }, { id: BRAN:⟨8000_2⟩, NAME: '/B2' }];",
            "BEGIN TRANSACTION;\n\
             LET $pe_ids = [pe:⟨8000_1⟩, pe:⟨8000_2⟩, pe:⟨8000_404⟩];\n\
             LET $bran_ids = [BRAN:⟨8000_1⟩, BRAN:⟨8000_404⟩];\n\
             DELETE $bran_ids;\n\
             DELETE $pe_ids;\n\
             COMMIT TRANSACTION;",
            "SELECT record::id(id) AS id FROM pe ORDER BY id;",
            "SELECT record::id(id) AS id FROM BRAN ORDER BY id;",
        ],
    )
    .await;
    let pe: Vec<String> = sorted_values(&fork, "SELECT VALUE record::id(id) FROM pe;").await;
    assert_eq!(pe, vec!["8000_3".to_string()], "只剩名单之外的那一行");
    let bran: Vec<String> = sorted_values(&fork, "SELECT VALUE record::id(id) FROM BRAN;").await;
    assert_eq!(bran, vec!["8000_2".to_string()]);
}

/// `INSERT RELATION IGNORE INTO pe_owner [..]`：撞 id 保留旧行、边照样登记成图
/// （`owner<-pe_owner` 走得通）；与 `INSERT IGNORE INTO <NOUN> [..]` 撞旧行同款。
#[tokio::test(flavor = "multi_thread")]
async fn dual_insert_ignore_keeps_existing_rows_and_relation_edges_stay_graph_edges() {
    let Some((mem, fork, _guard)) = dual_dbs("insert_ignore").await else {
        return;
    };
    assert_dual_same(
        "insert_ignore",
        &mem,
        &fork,
        &[
            "INSERT IGNORE INTO pe [{ id: pe:⟨8000_10⟩, noun: 'ZONE' }, { id: pe:⟨8000_11⟩, noun: 'PIPE' }];",
            "INSERT RELATION IGNORE INTO pe_owner [\
               { id: pe_owner:[pe:⟨8000_10⟩, 0], in: pe:⟨8000_11⟩, out: pe:⟨8000_10⟩, tag: 'first' }];",
            "INSERT RELATION IGNORE INTO pe_owner [\
               { id: pe_owner:[pe:⟨8000_10⟩, 0], in: pe:⟨8000_11⟩, out: pe:⟨8000_10⟩, tag: 'second' }];",
            "SELECT VALUE tag FROM pe_owner;",
            // 边必须是图上的边：读侧 `{owner}<-pe_owner` 取 `in` 当 children。
            "SELECT VALUE record::id(in) FROM pe:⟨8000_10⟩<-pe_owner;",
            "INSERT IGNORE INTO PIPE [{ id: PIPE:⟨8000_11⟩, NAME: '/P-old' }];",
            "INSERT IGNORE INTO PIPE [{ id: PIPE:⟨8000_11⟩, NAME: '/P-new' }];",
            "SELECT VALUE NAME FROM PIPE;",
        ],
    )
    .await;
    let tags: Vec<String> = sorted_values(&fork, "SELECT VALUE tag FROM pe_owner;").await;
    assert_eq!(tags, vec!["first".to_string()], "撞 id 必须保留旧行");
    let names: Vec<String> = sorted_values(&fork, "SELECT VALUE NAME FROM PIPE;").await;
    assert_eq!(names, vec!["/P-old".to_string()]);
    let children: Vec<String> = sorted_values(&fork, "SELECT VALUE record::id(in) FROM pe:⟨8000_10⟩<-pe_owner;").await;
    assert_eq!(children, vec!["8000_11".to_string()], "INSERT RELATION IGNORE 写出来的必须是图上的边");
}

/// 多目标 `UPDATE a, b SET …`：只改名单里的记录、一条语句、不存在的目标静默略过。
/// `datacenter_version` 状态归组（计划 §1.1 #7 / P3）押在这上面。
#[tokio::test(flavor = "multi_thread")]
async fn dual_multi_target_update_sets_every_listed_record_only() {
    let Some((mem, fork, _guard)) = dual_dbs("multi_update").await else {
        return;
    };
    assert_dual_same(
        "multi_update",
        &mem,
        &fork,
        &[
            "INSERT IGNORE INTO datacenter_version [\
               { id: datacenter_version:⟨8000_1⟩, status: 'None' }, \
               { id: datacenter_version:⟨8000_2⟩, status: 'None' }, \
               { id: datacenter_version:⟨8000_3⟩, status: 'None' }];",
            "UPDATE datacenter_version:⟨8000_1⟩, datacenter_version:⟨8000_2⟩ SET status = 'Modify';",
            "SELECT record::id(id) AS id, status FROM datacenter_version ORDER BY id;",
            // 名单里混一个不存在的目标：UPDATE 不许凭空造行。
            "UPDATE datacenter_version:⟨8000_3⟩, datacenter_version:⟨8000_404⟩ SET status = 'Delete';",
            "SELECT record::id(id) AS id FROM datacenter_version ORDER BY id;",
        ],
    )
    .await;
    #[derive(serde::Deserialize, PartialEq, Eq, PartialOrd, Ord, Debug)]
    struct Row {
        id: String,
        status: String,
    }
    let rows: Vec<Row> = sorted_values(&fork, "SELECT record::id(id) AS id, status FROM datacenter_version;").await;
    assert_eq!(
        rows,
        vec![
            Row { id: "8000_1".into(), status: "Modify".into() },
            Row { id: "8000_2".into(), status: "Modify".into() },
            Row { id: "8000_3".into(), status: "Delete".into() },
        ],
        "多目标 UPDATE 必须只改名单里的行，且不凭空造行"
    );
}

/// 交付删除事件的 ID 只取 refno 值，`INSERT IGNORE` 让首次事件赢。生产渲染器在两引擎上须满足：
/// `'` / `\` 原样往返；`zone_refno` 索引仍可用。
#[tokio::test(flavor = "multi_thread")]
async fn dual_datacenter_delete_refno_ids_insert_ignore() {
    use crate::data_interface::increment_pipeline::{DatacenterDeleteRecord, render_datacenter_delete_insert_ignore};
    let Some((mem, fork, _guard)) = dual_dbs("datacenter_delete").await else {
        return;
    };
    let refno = |n: u64| RefU64((8000u64 << 32) | n);
    let renamed = render_datacenter_delete_insert_ignore(&DatacenterDeleteRecord {
        refno: refno(3),
        name: "/A-OLD",
        noun: "BRAN",
        zone: Some(refno(5)),
        dbnum: 8000,
        sesno: 12,
        sesno_time: Some("2026-09-22T10:00:00+08:00"),
        reason: "renamed",
    });
    let deleted = render_datacenter_delete_insert_ignore(&DatacenterDeleteRecord {
        refno: refno(21),
        name: "/E'Q\\1",
        noun: "EQUI",
        zone: None,
        dbnum: 8000,
        sesno: 30,
        sesno_time: None,
        reason: "deleted",
    });
    let renamed_again = render_datacenter_delete_insert_ignore(&DatacenterDeleteRecord {
        refno: refno(3),
        name: "/A-MID",
        noun: "BRAN",
        zone: Some(refno(5)),
        dbnum: 8000,
        sesno: 14,
        sesno_time: None,
        reason: "renamed",
    });
    let probe_rows = "SELECT name, type, reason, dbnum, sesno, sesno_time, zone_refno, refno \
                      FROM datacenter_delete ORDER BY name;";
    assert_dual_same(
        "datacenter_delete",
        &mem,
        &fork,
        &[
            crate::fast_model::pdms_inst::INST_RELATE_INDEX_SQL,
            &renamed,
            &deleted,
            probe_rows,
            &renamed,
            "SELECT count() AS n FROM datacenter_delete GROUP ALL;",
            &renamed_again,
            "SELECT count() AS n FROM datacenter_delete GROUP ALL;",
            probe_rows,
            "SELECT name FROM datacenter_delete WHERE zone_refno = pe:⟨8000_5⟩ ORDER BY name;",
            "SELECT name FROM datacenter_delete WHERE zone_refno IN [pe:⟨8000_5⟩, pe:⟨8000_6⟩] ORDER BY name;",
            "SELECT name FROM datacenter_delete WHERE zone_refno = NONE ORDER BY name;",
            "SELECT VALUE record::id(id) FROM datacenter_delete ORDER BY name;",
            // 消费端仍可用 refno 字段 join datacenter_version。
            "SELECT VALUE type::thing('datacenter_version', record::id(refno)) FROM datacenter_delete ORDER BY name;",
        ],
    )
    .await;

    #[derive(serde::Deserialize, PartialEq, Eq, PartialOrd, Ord, Debug)]
    struct Row {
        name: String,
        reason: String,
        zone: String,
    }
    let zoned: Vec<Row> = sorted_values(
        &fork,
        "SELECT name, reason, record::id(zone_refno) AS zone FROM datacenter_delete \
         WHERE zone_refno != NONE;",
    )
    .await;
    assert_eq!(
        zoned,
        vec![Row { name: "/A-OLD".into(), reason: "renamed".into(), zone: "8000_5".into(), }],
        "同一 refno 只保留首次事件，zone 链接往返保真"
    );
    let unzoned: Vec<String> = sorted_values(&fork, "SELECT VALUE name FROM datacenter_delete WHERE zone_refno = NONE;")
    .await;
    assert_eq!(
        unzoned,
        vec!["/E'Q\\1".to_string()],
        "转义后的位号原样落库、链断的 zone_refno 是 NONE"
    );
    let total: Vec<String> = sorted_values(&fork, "SELECT VALUE <string> record::id(id) FROM datacenter_delete;").await;
    assert_eq!(total, vec!["8000_21".to_string(), "8000_3".to_string()], "ID 只取 refno 值；同 refno 的重放和后续事件均被忽略");
    let by_zone: Vec<String> = sorted_values(
        &fork,
        "SELECT VALUE name FROM datacenter_delete WHERE zone_refno = pe:⟨8000_5⟩;",
    )
    .await;
    assert_eq!(by_zone, vec!["/A-OLD".to_string()]);
    let plan = exec_capture(&fork, "SELECT * FROM datacenter_delete WHERE zone_refno = pe:⟨8000_5⟩ EXPLAIN;").await;
    let text = plan[0].as_ref().expect("zone_refno EXPLAIN 应可执行");
    assert!(
        text.contains("idx_datacenter_delete_zone"),
        "[fork] 按 zone_refno 等值收行应走 idx_datacenter_delete_zone，plan: {text}"
    );
}

/// `pe` 是图顶点：删它会把 `pe_owner` / `ref_rev` / `tubi_relate` 这些挂在它身上的边一并带走（元素批
/// 模块头「pe 行为什么不删」）。所以 `pe` 行走一条批量 `INSERT … ON DUPLICATE KEY UPDATE <全部字段>`：
#[tokio::test(flavor = "multi_thread")]
async fn dual_pe_rows_replace_in_place_and_keep_their_edges() {
    let Some((mem, fork, _guard)) = dual_dbs("pe_replace").await else {
        return;
    };
    let assignments = crate::data_interface::element_batch::PE_REPLACE_ASSIGNMENTS;
    let seed = "INSERT IGNORE INTO pe [\
                  { id: pe:⟨8000_30⟩, name: '/OLD', noun: 'BRAN', dbnum: 8000, sesno: 1, deleted: false, owner: pe:⟨8000_31⟩ },\
                  { id: pe:⟨8000_31⟩, name: '/Z', noun: 'ZONE', dbnum: 8000, sesno: 1, deleted: false }];\n\
                INSERT RELATION IGNORE INTO pe_owner [{ id: pe_owner:[pe:⟨8000_31⟩, 0], in: pe:⟨8000_30⟩, out: pe:⟨8000_31⟩ }];\n\
                INSERT RELATION IGNORE INTO tubi_relate [{ id: tubi_relate:[pe:⟨8000_30⟩, 0], in: pe:⟨8000_30⟩, out: inst_geo:t1 }];";
    let replace = format!(
        "INSERT INTO pe [\
           {{ id: pe:⟨8000_30⟩, name: '/NEW', noun: 'BRAN', dbnum: 8000, sesno: 2, status_code: NONE, cata_hash: '', lock: false, deleted: false, refno: BRAN:⟨8000_30⟩, owner: pe:⟨8000_31⟩ }},\
           {{ id: pe:⟨8000_32⟩, name: '/ADDED', noun: 'EQUI', dbnum: 8000, sesno: 2, status_code: NONE, cata_hash: '', lock: false, deleted: false, refno: EQUI:⟨8000_32⟩, owner: pe:⟨8000_31⟩ }}\
         ] ON DUPLICATE KEY UPDATE {assignments} RETURN NONE;"
    );
    let probe = "SELECT record::id(id) AS id, name, sesno FROM pe ORDER BY id;\n\
                 SELECT VALUE record::id(in) FROM pe:⟨8000_31⟩<-pe_owner;\n\
                 SELECT VALUE record::id(out) FROM pe:⟨8000_30⟩->tubi_relate;";
    assert_dual_same("pe_replace", &mem, &fork, &[seed, replace.as_str(), probe, replace.as_str(), probe]).await;
    #[derive(serde::Deserialize, PartialEq, Eq, PartialOrd, Ord, Debug)]
    struct Row {
        id: String,
        name: String,
        sesno: i64,
    }
    let rows: Vec<Row> = sorted_values(&fork, "SELECT record::id(id) AS id, name, sesno FROM pe;").await;
    assert_eq!(
        rows,
        vec![
            Row { id: "8000_30".into(), name: "/NEW".into(), sesno: 2 },
            Row { id: "8000_31".into(), name: "/Z".into(), sesno: 1 },
            Row { id: "8000_32".into(), name: "/ADDED".into(), sesno: 2 },
        ],
        "已有行整行换新、别的行不动、新 id 直接插"
    );
    let children: Vec<String> = sorted_values(&fork, "SELECT VALUE record::id(in) FROM pe:⟨8000_31⟩<-pe_owner;").await;
    assert_eq!(children, vec!["8000_30".to_string()], "owner 边必须还在");
    let tubes: Vec<String> = sorted_values(&fork, "SELECT VALUE record::id(out) FROM pe:⟨8000_30⟩->tubi_relate;").await;
    assert_eq!(tubes, vec!["t1".to_string()], "模型面的 tubi_relate 边必须还在");
    let after_delete: Vec<String> = {
        fork.query("DELETE pe:⟨8000_30⟩;").await.unwrap().check().unwrap();
        sorted_values(&fork, "SELECT VALUE record::id(in) FROM pe:⟨8000_31⟩<-pe_owner;")
        .await
    };
    assert!(after_delete.is_empty(), "删 pe 顶点应级联删掉它的 owner 边（证明不能删 pe）: {after_delete:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn dual_delete_then_insert_ignore_block_is_idempotent_and_replaces_rows() {
    let Some((mem, fork, _guard)) = dual_dbs("replace_block").await else {
        return;
    };
    let seed = "INSERT IGNORE INTO pe [{ id: pe:⟨8000_20⟩, noun: 'BRAN', sesno: 1 }, { id: pe:⟨8000_21⟩, noun: 'ZONE', sesno: 1 }];\n\
                INSERT IGNORE INTO BRAN [{ id: BRAN:⟨8000_20⟩, NAME: '/old' }];\n\
                INSERT IGNORE INTO ATT_UDA [{ id: ATT_UDA:⟨8000_20⟩, udas: [] }];\n\
                INSERT RELATION IGNORE INTO pe_owner [{ id: pe_owner:[pe:⟨8000_21⟩, 0], in: pe:⟨8000_20⟩, out: pe:⟨8000_21⟩ }];";
    let block = "BEGIN TRANSACTION;\n\
                 DELETE pe_owner:[pe:⟨8000_21⟩, NONE]..=[pe:⟨8000_21⟩, ..];\n\
                 LET $uda_ids = [ATT_UDA:⟨8000_20⟩];\n\
                 DELETE $uda_ids;\n\
                 LET $bran_ids = [BRAN:⟨8000_20⟩];\n\
                 DELETE $bran_ids;\n\
                 LET $pe_ids = [pe:⟨8000_20⟩, pe:⟨8000_21⟩];\n\
                 DELETE $pe_ids;\n\
                 INSERT IGNORE INTO pe [{ id: pe:⟨8000_20⟩, noun: 'BRAN', sesno: 2 }, { id: pe:⟨8000_21⟩, noun: 'ZONE', sesno: 2 }] RETURN NONE;\n\
                 INSERT IGNORE INTO BRAN [{ id: BRAN:⟨8000_20⟩, NAME: '/new' }] RETURN NONE;\n\
                 INSERT RELATION IGNORE INTO pe_owner [{ id: pe_owner:[pe:⟨8000_21⟩, 0], in: pe:⟨8000_20⟩, out: pe:⟨8000_21⟩ }] RETURN NONE;\n\
                 COMMIT TRANSACTION;";
    let probe = "SELECT record::id(id) AS id, sesno FROM pe ORDER BY id;\n\
                 SELECT VALUE NAME FROM BRAN;\n\
                 SELECT VALUE record::id(id) FROM ATT_UDA;\n\
                 SELECT VALUE record::id(in) FROM pe:⟨8000_21⟩<-pe_owner;";
    assert_dual_same("replace_block", &mem, &fork, &[seed, block, probe, block, probe]).await;
    let sesno: Vec<i64> = sorted_values(&fork, "SELECT VALUE sesno FROM pe;").await;
    assert_eq!(sesno, vec![2, 2]);
    let names: Vec<String> = sorted_values(&fork, "SELECT VALUE NAME FROM BRAN;").await;
    assert_eq!(names, vec!["/new".to_string()]);
    let udas: Vec<String> = sorted_values(&fork, "SELECT VALUE record::id(id) FROM ATT_UDA;").await;
    assert!(udas.is_empty(), "删除块里的 UDA 行不许残留: {udas:?}");
    let children: Vec<String> = sorted_values(&fork, "SELECT VALUE record::id(in) FROM pe:⟨8000_21⟩<-pe_owner;").await;
    assert_eq!(children, vec!["8000_20".to_string()]);
}

/// 有 `(in, out)` 唯一索引的边表上，fork 2.1.4 对 `WHERE in IN [字面数组]` 一行都不回（真库 8009，
#[test]
fn unique_in_out_tables_are_not_queried_with_in_in_literal() {
    const TABLES: [&str; 5] = ["nearest_relate", "room_relate", "neg_relate", "room_panel_relate", "pe_owner",];
    let pattern = regex::Regex::new(&format!(
        r"(?i)\bFROM\s+({})\b[^;]*?\bWHERE\b[^;]*?\bin\s+IN\s*\[",
        TABLES.join("|")
    ))
    .expect("pattern");

    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("src 可读") {
            let path = entry.expect("目录项可读").path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    walk(&root, &mut files);
    let mut offenders = Vec::new();
    for path in files {
        let source = std::fs::read_to_string(&path).expect("源码可读");
        let code = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for hit in pattern.find_iter(&code) {
            offenders.push(format!(
                "{}: {}",
                path.display(),
                hit.as_str().replace('\n', " ")
            ));
        }
    }
    assert!(
        offenders.is_empty(),
        "这些语句在 (in, out) 唯一索引表上写了 `in IN [..]`，fork 2.1.4 会静默返回 0 行：\n{}",
        offenders.join("\n")
    );
    let canary = concat!("SELECT * FROM nearest_", "relate WHERE in IN [pe:1_2];");
    assert!(pattern.is_match(canary), "钉自己要能认出反例");
    assert!(!pattern.is_match("SELECT * FROM nearest_relate WHERE [pe:1_2] CONTAINS in;"));
    assert!(!pattern.is_match("SELECT * FROM inst_relate WHERE in IN [pe:1_2];"));
}

// ───────── mem-only：`->inst_relate` 图遍历恒空的成因定位（交接说明 N5） ─────────

#[derive(Debug)]
struct TraversalProbe {
    /// 从 `pe:a` 走 `->inst_relate` 命中的条数。
    hits: usize,
    /// 同一 `pe:a` 用 `WHERE in = ` 等值查到的条数（对照组）。
    eq_hits: usize,
    /// 插入「没有 `out` 的行」时的语句级错误（`None` 表示被接受了）。
    dirty_insert_error: Option<String>,
}

/// `SELECT VALUE x` 的顶层是 `{"Array": [...]}` 包装，不是裸数组——直接
/// `as_array()` 恒为 `None`，会把「命中 2 条」静默读成 0。
fn count_array(body: &str) -> usize {
    let value: serde_json::Value = serde_json::from_str(body).expect("结果应为 JSON");
    value
        .get("Array")
        .and_then(|array| array.as_array())
        .map(|items| items.len())
        .unwrap_or(0)
}

/// 建表、造两条完整边、可选混入 `out = NONE` 的行，然后从 `pe:a` 做一次图遍历。
/// 三段分开跑：`DEFINE` / `INSERT RELATION` / 脏行插入各自独立，脏行插入的语句级
/// 真库形制（2026-11-02 实测）：`inst_relate` 308560 行里 289709 行是
/// `id_mode` 决定边的 id 形制，这是真库与 `dual_inst_relate_anc_u64_*` 之间
/// - `"named"`：`inst_relate:r1`（测试里常见的随手命名）
/// - `"mirror"`：`inst_relate:⟨a⟩`——**id 的 id-part 与 `in` 的 id-part 完全相同**，
///   真库就是这种（`inst_relate:15516_106` 配 `in: pe:15516_106`）
async fn probe_traversal(case: &str, ddl: &str, dirty_rows: usize, id_mode: &str) -> TraversalProbe {
    probe_traversal_with(case, ddl, dirty_rows, id_mode, "INSERT RELATION INTO").await
}

/// - `"INSERT RELATION INTO"`：正统写法，边同时进**边存储**（图遍历走这里）
/// - `"INSERT INTO"`：只写普通字段，**不进边存储**——`WHERE in = ` 查得到，
///   `->inst_relate` 恒空。真库 `pe:X->inst_relate` 恒 0 而 `WHERE in =` 命中的
async fn probe_traversal_with(
    case: &str,
    ddl: &str,
    dirty_rows: usize,
    id_mode: &str,
    write: &str,
) -> TraversalProbe {
    let db = mem_db(case).await;
    let (id1, id2) = match id_mode {
        "mirror" => ("inst_relate:⟨a⟩", "inst_relate:⟨a_h⟩"),
        _ => ("inst_relate:r1", "inst_relate:r2"),
    };
    let setup = format!(
        "{ddl} \
         CREATE pe:a; CREATE inst_info:h1; CREATE inst_info:h2; \
         {write} inst_relate [\
           {{ id: {id1}, in: pe:a, out: inst_info:h1, booled: false }}, \
           {{ id: {id2}, in: pe:a, out: inst_info:h2, booled: false }}\
         ];"
    );
    let out = exec_capture(&db, &setup).await;
    for (index, item) in out.iter().enumerate() {
        assert!(item.is_ok(), "[{case}] setup 第 {index} 条语句失败: {item:?}");
    }

    let mut dirty_insert_error = None;
    if dirty_rows > 0 {
        let rows = (0..dirty_rows)
            .map(|i| format!("{{ id: inst_relate:g{i}, in: pe:a, booled: true }}"))
            .join(", ");
        let out = exec_capture(&db, &format!("INSERT INTO inst_relate [{rows}];")).await;
        for item in &out {
            if let Err(error) = item {
                dirty_insert_error = Some(error.clone());
            }
        }
    }

    let (hits, eq_hits) = {
        let out = exec_capture(&db, "SELECT VALUE <string>id FROM pe:a->inst_relate;").await;
        let body = out[0]
            .as_ref()
            .unwrap_or_else(|error| panic!("[{case}] 图遍历语句本身报错: {error}"));
        let hits = count_array(body);
        let out = exec_capture(&db, "SELECT VALUE <string>id FROM inst_relate WHERE in = pe:a;").await;
        let body = out[0]
            .as_ref()
            .unwrap_or_else(|error| panic!("[{case}] 等值查询本身报错: {error}"));
        let eq_hits = count_array(body);
        (hits, eq_hits)
    };
    if std::env::var("N5_PROBE_VERBOSE").is_ok_and(|v| v == "1") {
        for sql in [
            "SELECT VALUE <string>id FROM inst_relate;",
            "SELECT VALUE <string>id FROM pe:a->?;",
            "SELECT VALUE <string>id FROM pe:a->inst_relate->inst_info;",
            "SELECT VALUE <string>id FROM inst_info:h1<-inst_relate;",
        ] {
            let out = exec_capture(&db, sql).await;
            eprintln!("[{case}] {sql} => {out:?}");
        }
    }

    TraversalProbe { hits, eq_hits, dirty_insert_error, }
}

/// 真库 `pe:X->inst_relate` 恒为 0 行，而 `->tubi_relate` / `->nearest_relate` /
/// `->geo_relate` / `->pe_owner` 都正常。五张表在 `INFO FOR DB` 里定义完全一致
/// 真库 `EXPLAIN` 给出了决定性线索：图遍历走 **`Iterate Edges`**（边存储），
/// 等值查询走 **`Iterate Index`**（`idx_inst_relate_in`）。两条路径读的不是同一份
/// 数据——`INSERT RELATION` 会同时写边存储与普通字段，而 `INSERT INTO` /
/// `UPDATE ... SET in =` 只写普通字段。这解释了「`WHERE in =` 命中、`->inst_relate`
/// | A | `TYPE ANY` | `INSERT RELATION` | 无 | 随手命名 | 通 |
/// | B | `TYPE ANY` | `INSERT RELATION` | 20 条 `out=NONE` | 随手命名 | 通 |
/// | C | `TYPE RELATION` | `INSERT RELATION` | 无 | 随手命名 | 通 |
/// | D | `TYPE RELATION` | `INSERT RELATION` | 20 条 | 随手命名 | 通（脏行被拒） |
/// | E | `TYPE ANY` | `INSERT RELATION` | 无 | **镜像 `in`** | 通 |
/// | **F** | `TYPE ANY` | **`INSERT INTO`** | 无 | 随手命名 | **空（真库现象）** |
/// 全都无关。这时 `filter_inst` 的 `array::len(->inst_relate) = 0` 在真库上恒真，
/// 过滤退化成只看 `->tubi_relate`，需要把判据换成 `WHERE in = ` 等值写法。
#[tokio::test(flavor = "multi_thread")]
async fn inst_relate_graph_traversal_needs_relate_type_or_clean_rows() {
    let any_ddl = "DEFINE TABLE inst_relate TYPE ANY SCHEMALESS;";
    let rel_ddl = "DEFINE TABLE inst_relate TYPE RELATION IN pe OUT inst_info SCHEMALESS;";
    let a = probe_traversal("n5_any_clean", any_ddl, 0, "named").await;
    let b = probe_traversal("n5_any_dirty", any_ddl, 20, "named").await;
    let c = probe_traversal("n5_rel_clean", rel_ddl, 0, "named").await;
    let d = probe_traversal("n5_rel_dirty", rel_ddl, 20, "named").await;
    let e = probe_traversal("n5_any_mirror", any_ddl, 0, "mirror").await;
    let f = probe_traversal_with("n5_any_plain_insert", any_ddl, 0, "named", "INSERT INTO").await;
    eprintln!("N5 六组 —— A={a:?}\nB={b:?}\nC={c:?}\nD={d:?}\nE={e:?}\nF={f:?}");

    // B 组有 20 条脏行也满足 `in = pe:a`，所以是 22。
    for (case, probe, expect_eq) in [
        ("A", &a, 2usize),
        ("B", &b, 22),
        ("C", &c, 2),
        ("D", &d, 2),
        ("E", &e, 2),
        ("F", &f, 2),
    ] {
        assert_eq!(probe.eq_hits, expect_eq, "{case} 组等值查询命中数不符: {probe:?}");
    }

    // 走 `INSERT RELATION` 的四组：完整边必须可遍历，表类型与 id 形制都不影响。
    assert_eq!(a.hits, 2, "TYPE ANY + INSERT RELATION 应当可遍历: {a:?}");
    assert_eq!(c.hits, 2, "TYPE RELATION + INSERT RELATION 应当可遍历: {c:?}");
    assert_eq!(e.hits, 2, "镜像 id 形制不该让遍历变空: {e:?}");
    assert_eq!(b.hits, 2, "混入 out=NONE 的行不该改变遍历结果（引擎应跳过它们）: {b:?}");

    // 真库的 `pe:X->inst_relate` 恒 0 与 `WHERE in =` 命中，正是这一组的形状。
    assert_eq!(f.hits, 0, "`INSERT INTO` 只写普通字段、不进边存储，图遍历应为空: {f:?}");
    assert_eq!(f.eq_hits, 2, "同一批行用等值查询仍应命中 2 条（这正是真库的组合）: {f:?}");
    assert!(d.dirty_insert_error.is_some(), "TYPE RELATION 应拒收没有 out 的行: {d:?}");

    // G 组：先建「没有 out 的行」（烘焙网格行就是这个形状），再用 `UPDATE ... SET out`
    // 因为 `inst_relate` 里 289711 条 `booled = true` 的行本来就是这么建的。
    let g = {
        let db = mem_db("n5_update_out").await;
        let out = exec_capture(
            &db,
            "DEFINE TABLE inst_relate TYPE ANY SCHEMALESS; \
             CREATE pe:a; CREATE inst_info:h1; \
             CREATE inst_relate:baked SET in = pe:a, booled = true; \
             UPDATE inst_relate:baked SET out = inst_info:h1;",
        )
        .await;
        for (index, item) in out.iter().enumerate() {
            assert!(item.is_ok(), "G 组第 {index} 条语句失败: {item:?}");
        }
        let hits = {
            let out = exec_capture(&db, "SELECT VALUE <string>id FROM pe:a->inst_relate;").await;
            count_array(out[0].as_ref().expect("G 组图遍历"))
        };
        let eq_hits = {
            let out = exec_capture(&db, "SELECT VALUE <string>id FROM inst_relate WHERE in = pe:a;").await;
            count_array(out[0].as_ref().expect("G 组等值查询"))
        };
        let has_out = {
            let out = exec_capture(&db, "SELECT VALUE out FROM inst_relate:baked;").await;
            !out[0].as_ref().map(|s| s.contains("NONE")).unwrap_or(true)
        };
        (hits, eq_hits, has_out)
    };
    eprintln!("N5 G 组（CREATE 无 out + UPDATE 补 out）—— {g:?}");

    // 与真库「18849 行有 out、`->inst_relate` 恒 0」完全一致。
    assert!(g.2, "UPDATE 后 out 字段应当有值: {g:?}");
    assert_eq!(g.1, 1, "等值查询应命中这条行: {g:?}");
    assert_eq!(g.0, 0, "UPDATE 补 out 不写边存储，图遍历应为空（真库形态）: {g:?}");
    eprintln!(
        "N5 结论：图遍历走边存储、等值查询走字段索引，两者不是同一份数据。\
         `INSERT INTO` / `CREATE` + `UPDATE SET out` 写的行只进字段索引，\
         因此 `->inst_relate` 恒空而 `WHERE in =` 命中——与真库现象完全吻合。\
         表类型、out=NONE 脏行、id 形制均不是成因。"
    );
}
