//! 模型面的写道：另开的几条写连接。删除用（ADR-111），写后台的发布也用（ADR-112）。2026-12-01。
//!
//! # 为什么要另开连接
//!
//! 本进程到 SurrealDB 只有 `aios_core::SUL_DB` 一条连接，库把同一条连接上的请求放在一个任务里轮着跑，
//! 一条连接只用得上一个核（[`model_read_pool`](super::model_read_pool) 的模块文档有实测）。一次大范围的删除
//! 要让库逐条删掉几十万行，根与根之间的行互不相干，挤在共享连接上就是一笔等一笔。
//!
//! 2026-12-01 实测（7997 最大的 SITE，1541 个生成根的墓碑，一次性的库副本，每个变体从同一份数据重新复制，
//! 删完各表剩下的行数都相同）：
//!
//! | 发法 | 用时 |
//! |---|---|
//! | 共享连接上一笔一笔发 | 21.1 s |
//! | 共享连接上 8 笔同时在飞 | 11.3 s |
//! | 4 条连接各发各的 | 6.5 s |
//! | 8 条连接各发各的 | 4.5 s |
//!
//! # 这里做什么
//!
//! 另开几条连接，**只**给模型面的这几样用：按根落墓碑（`projection_removal`）、清房间归属（`helper`）、
//! 写后台一组根的几何块（`model_db_adapter::persist_group`），连同夹在它们前后的那几次空间版本号递增
//! （共享连接上可能正排着别的大事务，递增排在它后面就是攥着锁干等）。
//!
//! - 条数：[`configured_write_lanes`]（环境变量与缺省值都在 [`concurrency`](super::concurrency) 里定）；`0` = 不开。
//! - 只在持久层是外部那台库时开：内嵌 kv-mem 没有第二条连接可言。
//! - 第一次有人要用时才建，不动启动序列。连接参数与读连接同一套（[`open_connection`]），不灌函数、不修数据。
//! - 一批语句整批独占全部写道（[`WriteLanes::run_all`]）：一条写道同一时刻只发一句，库里同时在飞的事务数不超过写道数。
//! - 交给写道的语句必须**互不相干、各自幂等**。写冲突（撞在内容寻址的共享行上）整笔没落，就地退避重发；
//!   别的错不再领新的、等在飞的回来、上抛第一个错。调用方收到错就把这一批在共享连接上原样重做——所以结果不会比
//!   没有这个模块时差。出过错的那一组写道收掉，过一会儿再开（[`retire`]）。
//! - **期限只给迟到也无害的语句**（[`WriteLanes::run_all_bounded`]，与落盘写者同一个口径 [`transaction_timeout`]）。
//!   到期之后那一句的下落是不明的：连接正在重连的话它还排在客户端的队里，连上之后照发，不管调用方还等不等
//!   （`sul_db_link` 的模块文档）。调用方这时已经在共享连接上把这一批重做完了。所以：
//!   - **只管删的语句**（墓碑、清房间归属、发布的整片删）迟到了，删掉的就是刚重做出来的行。它们要么走
//!     [`WriteLanes::run_all`]——**不设期限**，等到库回话为止，与共享连接上的老路一样；要么干脆留在共享连接上
//!     （发布的整片删，ADR-112）。
//!   - **自己删、自己再写回去的语句**（一根的几何块：按 id 或按构件删掉自己那几行、再插同一批）和版本号递增
//!     才走带期限的那一个：迟到的那一句把它自己管的那几行重写成重做时已经写过的同一份，等于没写
//!     （剩下的那一点界见 ADR-112「已知的界」）。调用方多半攥着空间串行锁在等，一条连接挂住不回话不能把
//!     空间查询一起拖死。
//! - 交给写道的语句**不许隐式建表**（[`TABLES_WRITTEN_ON_LANES`]）。这台库上，一笔事务隐式建了表、又因写冲突被
//!   回滚重发，重发成功之后那张表在 `INFO FOR DB` 里没有登记（行都在，表定义丢了）——2026-12-01 在一次性的库副本上
//!   40 轮 40 次必现；先 `DEFINE TABLE IF NOT EXISTS` 再并发写就 0 次。单连接上几乎没有写冲突，所以此前碰不到；
//!   多条连接并发写时冲突是常事。写道建好时把名单里的表先建一遍；删除语句不会隐式建表（实测），只有 `INSERT` /
//!   `UPSERT` 会。
//!
//! [`transaction_timeout`]: crate::data_interface::persist_writer::transaction_timeout
//!
//! [`open_connection`]: super::model_read_pool::open_connection

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use surrealdb::{Surreal, engine::any::Any};

use super::concurrency::configured_write_lanes;

/// 建一组写道最多用多久。库不在的时候不让第一个要用写道的调用方陪着干等。
const OPEN_LIMIT: Duration = Duration::from_secs(10);

/// 这一组收掉（或开不出来）之后隔多久再试。
const REOPEN_AFTER: Duration = Duration::from_secs(60);

/// 一组写道。
pub(crate) struct WriteLanes {
    connections: Vec<Surreal<Any>>,
    /// 一批语句整批独占全部写道。
    batch: tokio::sync::Mutex<()>,
}

impl WriteLanes {
    /// 拿给定的连接拼一组写道。生产上只由 [`Self::open`] 调；别的模块的单测拿它对一次性实例拼。
    pub(crate) fn from_connections(connections: Vec<Surreal<Any>>) -> Arc<Self> {
        Arc::new(Self {
            connections,
            batch: tokio::sync::Mutex::new(()),
        })
    }

    /// 连上配置里那台库，开 `width` 条。任何一条连不上就整组不要。
    async fn open(width: usize) -> anyhow::Result<Arc<Self>> {
        let connecting = futures::future::try_join_all(
            (0..width).map(|_| super::model_read_pool::open_connection()),
        );
        let connections = tokio::time::timeout(OPEN_LIMIT, connecting)
            .await
            .map_err(|_| anyhow::anyhow!("{} 秒内没连上", OPEN_LIMIT.as_secs()))??;
        // 并发写之前把写道上会写到的表先建好（模块文档「不许隐式建表」那一条）。只在一条连接上发、此刻写道还没
        // 交给任何人用；建表语句迟到也无害（`IF NOT EXISTS`），所以同样以 [`OPEN_LIMIT`] 为限。
        if let Some(first) = connections.first() {
            let definitions = render_lane_table_definitions();
            let defining = crate::surreal_retry::execute_surreal_checked_on(
                first,
                &definitions,
                "define the tables written on the write lanes",
            );
            tokio::time::timeout(OPEN_LIMIT, defining)
                .await
                .map_err(|_| {
                    anyhow::anyhow!("{} 秒内没建完写道要写的表", OPEN_LIMIT.as_secs())
                })??;
        }
        Ok(Self::from_connections(connections))
    }

    pub(crate) fn width(&self) -> usize {
        self.connections.len()
    }

    /// 把一批互不相干、各自幂等的语句分到各条写道上跑完。出错时这一批可能只做了一部分。
    /// 不设期限：等到库回话为止。**会删行的语句只能走这一个**（模块文档「期限只给迟到也无害的语句」）。
    pub(crate) async fn run_all(
        &self,
        statements: Vec<String>,
        context: &'static str,
    ) -> anyhow::Result<()> {
        let _batch = self.batch.lock().await;
        run_on(&self.connections, statements, context).await
    }

    /// 同 [`Self::run_all`]，但每一句都带期限（[`transaction_timeout`]），到期按这一批失败处理。
    /// **只给迟到也无害的语句用**：自己删、自己再写回去的那种，和版本号递增。到期的那一句可能在调用方重做之后才落库。
    ///
    /// [`transaction_timeout`]: crate::data_interface::persist_writer::transaction_timeout
    pub(crate) async fn run_all_bounded(
        &self,
        statements: Vec<String>,
        context: &'static str,
    ) -> anyhow::Result<()> {
        let _batch = self.batch.lock().await;
        drive(
            &self.connections,
            statements,
            context,
            Some(crate::data_interface::persist_writer::transaction_timeout),
        )
        .await
    }
}

/// 写道上的语句会写到（因而可能隐式建出来）的表：空间版本号那一行，加上模型发布事务写的每一张表。
/// 写道建好时先把它们建一遍（[`render_lane_table_definitions`]）。**往写道上加新的写入语句，它写的表要先进这张名单**
/// ——`model_db_adapter` 里有一条测试拿发布事务渲出来的文本核对。
pub(crate) const TABLES_WRITTEN_ON_LANES: &[&str] = &[
    "spatial_epoch",
    "aabb",
    "trans",
    "inst_geo",
    "inst_info",
    "geo_relate",
    "inst_relate",
    "tubi_relate",
    "pe_ptset",
    "model_line",
    "room_relate",
    "room_panel_relate",
];

/// 把 [`TABLES_WRITTEN_ON_LANES`] 里的表建好的语句：已经有的不动（`IF NOT EXISTS`），没有的建成与隐式建表
/// 相同的定义（无模式、类型不限、不设权限）。
pub(crate) fn render_lane_table_definitions() -> String {
    TABLES_WRITTEN_ON_LANES
        .iter()
        .map(|table| {
            format!("DEFINE TABLE IF NOT EXISTS {table} TYPE ANY SCHEMALESS PERMISSIONS NONE;\n")
        })
        .collect()
}

/// [`WriteLanes::run_all`] 的本体，连接由调用方给（单测对一次性实例跑）。不设期限。
pub(crate) async fn run_on(
    connections: &[Surreal<Any>],
    statements: Vec<String>,
    context: &'static str,
) -> anyhow::Result<()> {
    drive(connections, statements, context, None).await
}

/// 把一批语句分到给定的连接上跑完。
///
/// 每条连接一个领活的循环，从同一个下标领下一句，所以一条连接同一时刻只发一句、语句多的时候各条连接都不闲着。
/// 每句走 [`execute_surreal_checked_on`]（写冲突退避重发）。`limit` 给了，每句（连同它的冲突重发）以
/// `limit(这一句的字节数)` 为限。失败或到期，各循环就不再领新的、等在飞的回来、上抛第一个错。
///
/// [`execute_surreal_checked_on`]: crate::surreal_retry::execute_surreal_checked_on
async fn drive(
    connections: &[Surreal<Any>],
    statements: Vec<String>,
    context: &'static str,
    limit: Option<fn(usize) -> Duration>,
) -> anyhow::Result<()> {
    if statements.is_empty() {
        return Ok(());
    }
    anyhow::ensure!(!connections.is_empty(), "{context}: 没有写道可用");
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let mut lanes = Vec::with_capacity(connections.len().min(statements.len()));
    for db in connections.iter().take(statements.len()) {
        let (next, failed, statements) = (&next, &failed, &statements);
        lanes.push(async move {
            while !failed.load(Ordering::Relaxed) {
                let Some(sql) = statements.get(next.fetch_add(1, Ordering::Relaxed)) else {
                    break;
                };
                let running = crate::surreal_retry::execute_surreal_checked_on(db, sql, context);
                let outcome = match limit.map(|limit| limit(sql.len())) {
                    None => running.await,
                    Some(limit) => match tokio::time::timeout(limit, running).await {
                        Ok(outcome) => outcome,
                        Err(_) => Err(anyhow::anyhow!(
                            "{context}: 写道上的一笔 {:.1} 秒没有回话（{} 字节）",
                            limit.as_secs_f64(),
                            sql.len()
                        )),
                    },
                };
                if let Err(error) = outcome {
                    failed.store(true, Ordering::Relaxed);
                    return Err(error);
                }
            }
            Ok(())
        });
    }
    let mut first = None;
    for result in futures::future::join_all(lanes).await {
        if let Err(error) = result {
            first.get_or_insert(error);
        }
    }
    first.map_or(Ok(()), Err)
}

/// 持久层是不是外部那台库。进程启动后读一次（介质在运行中不会变）。
fn store_is_external() -> bool {
    static EXTERNAL: OnceLock<bool> = OnceLock::new();
    *EXTERNAL.get_or_init(|| crate::options::store_mode().is_durable())
}

/// 该不该开写道：要了至少一条，而且持久层是外部那台库。
fn lanes_allowed(wanted: usize, external_store: bool) -> bool {
    wanted > 0 && external_store
}

/// 写道的现状。
#[derive(Default)]
struct Gate {
    lanes: Option<Arc<WriteLanes>>,
    /// 在这之前不再尝试开（上次开不出来，或者刚收掉）。
    closed_until: Option<Instant>,
}

enum GateView {
    Open(Arc<WriteLanes>),
    /// 还没开过，或者歇够了：可以开。
    Empty,
    /// 歇着：这段时间删除与发布一律走共享连接。
    Closed,
}

impl Gate {
    fn view(&self, now: Instant) -> GateView {
        match (&self.lanes, self.closed_until) {
            (Some(lanes), _) => GateView::Open(lanes.clone()),
            (None, Some(until)) if now < until => GateView::Closed,
            (None, _) => GateView::Empty,
        }
    }

    fn install(&mut self, lanes: Arc<WriteLanes>) {
        self.lanes = Some(lanes);
        self.closed_until = None;
    }

    fn close(&mut self, now: Instant) {
        self.lanes = None;
        self.closed_until = Some(now + REOPEN_AFTER);
    }

    /// 收掉 `lanes`——只在它还是现役那一组时才收（别人已经换过一组就不动）。回是否真收了。
    fn retire(&mut self, lanes: &Arc<WriteLanes>, now: Instant) -> bool {
        let current = self
            .lanes
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, lanes));
        if current {
            self.close(now);
        }
        current
    }
}

fn gate() -> &'static StdMutex<Gate> {
    static GATE: OnceLock<StdMutex<Gate>> = OnceLock::new();
    GATE.get_or_init(|| StdMutex::new(Gate::default()))
}

/// 建写道这一步一次只让一个调用方做，别的等它。
fn opening() -> &'static tokio::sync::Mutex<()> {
    static OPENING: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    OPENING.get_or_init(|| tokio::sync::Mutex::new(()))
}

fn gate_view() -> GateView {
    match gate().lock() {
        Ok(gate) => gate.view(Instant::now()),
        Err(_) => GateView::Closed,
    }
}

/// 写道上出了错：把这一组收掉，过一会儿再开。调用方接着把那一批在共享连接上重做。
pub(crate) fn retire(lanes: &Arc<WriteLanes>, error: &anyhow::Error) {
    let retired = gate()
        .lock()
        .is_ok_and(|mut gate| gate.retire(lanes, Instant::now()));
    if retired {
        eprintln!(
            "[model-write-lanes] 写道上出了错，收掉这 {} 条写连接；{} 秒内模型面的删除与发布走共享连接，之后重开: {error:#}",
            lanes.width(),
            REOPEN_AFTER.as_secs()
        );
    }
}

/// 现役的那一组写道；没有就建。`None` = 这次不用写道（没开、内嵌库、歇着、建不出来），调用方走共享连接的老路。
pub(crate) async fn lanes() -> Option<Arc<WriteLanes>> {
    let wanted = configured_write_lanes();
    if !lanes_allowed(wanted, store_is_external()) {
        return None;
    }
    match gate_view() {
        GateView::Open(lanes) => return Some(lanes),
        GateView::Closed => return None,
        GateView::Empty => {}
    }
    let _opening = opening().lock().await;
    // 等锁的工夫别人可能已经建好了，或者刚试过没建成。
    match gate_view() {
        GateView::Open(lanes) => return Some(lanes),
        GateView::Closed => return None,
        GateView::Empty => {}
    }
    match WriteLanes::open(wanted).await {
        Ok(lanes) => {
            println!(
                "[model-write-lanes] 模型面的删除与发布另开了 {} 条写连接（{}，缺省 {}，0 = 不开）",
                lanes.width(),
                super::concurrency::WRITE_LANES_ENV,
                super::concurrency::DEFAULT_WRITE_LANES
            );
            if let Ok(mut gate) = gate().lock() {
                gate.install(lanes.clone());
            }
            Some(lanes)
        }
        Err(error) => {
            eprintln!(
                "[model-write-lanes] 写连接没开出来，模型面的删除与发布照旧走共享连接，{} 秒后再试: {error:#}",
                REOPEN_AFTER.as_secs()
            );
            if let Ok(mut gate) = gate().lock() {
                gate.close(Instant::now());
            }
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn mem_db() -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://")
            .await
            .expect("mem:// 需要 kv-mem feature");
        db.use_ns("model_write_lanes")
            .use_db("lanes")
            .await
            .unwrap();
        db
    }

    async fn ids(db: &Surreal<Any>) -> Vec<i64> {
        let mut response = db
            .query("SELECT VALUE n FROM lane_row ORDER BY n;")
            .await
            .unwrap()
            .check()
            .unwrap();
        response.take::<Vec<i64>>(0).unwrap()
    }

    /// 写道建好时预先建的表，定义与隐式建表逐字相同（只差表名）；已经有行的表再建一遍不动它；建两遍也没事。
    #[tokio::test]
    async fn lane_tables_are_predefined_exactly_like_implicit_ones() {
        let db = mem_db().await;
        // 先让库隐式建出三张：两张不在名单里的当参照（一张普通表、一张关系表），一张在名单里的带着行。
        db.query(
            "INSERT IGNORE INTO lane_implicit [{ id: lane_implicit:1 }] RETURN NONE; \
             INSERT RELATION IGNORE INTO lane_edge [{ id: lane_edge:1, in: lane_implicit:1, out: lane_implicit:1 }] RETURN NONE; \
             INSERT IGNORE INTO aabb [{ id: aabb:kept, d: 7 }] RETURN NONE;",
        )
        .await
        .unwrap()
        .check()
        .unwrap();
        for _ in 0..2 {
            db.query(render_lane_table_definitions())
                .await
                .unwrap()
                .check()
                .unwrap();
        }
        let mut response = db.query("INFO FOR DB;").await.unwrap().check().unwrap();
        let info: Option<serde_json::Value> = response.take(0).unwrap();
        let tables = info
            .as_ref()
            .and_then(|value| value.get("tables"))
            .and_then(|tables| tables.as_object())
            .expect("tables");
        let implicit = tables["lane_implicit"].as_str().expect("definition text");
        // 关系表隐式建出来也是同一个定义：名单里的关系表照这一个建不会建错型。
        assert_eq!(
            tables["lane_edge"].as_str().expect("edge definition text"),
            implicit.replace("lane_implicit", "lane_edge")
        );
        for table in TABLES_WRITTEN_ON_LANES {
            let defined = tables
                .get(*table)
                .and_then(|definition| definition.as_str())
                .unwrap_or_else(|| panic!("{table} 没建出来"));
            assert_eq!(defined, implicit.replace("lane_implicit", table), "{table}");
        }
        let mut response = db
            .query("RETURN aabb:kept.d;")
            .await
            .unwrap()
            .check()
            .unwrap();
        // 已有的行原样留着。
        assert_eq!(response.take::<Option<i64>>(0).unwrap(), Some(7));
    }

    /// 带期限的那一档：一句到期没回话，这一批就失败、不再领新的——而到期的那一句照样会在库里落下来，
    /// 所以这一档只能给迟到也无害的语句用。不设期限的那一档照等。
    #[tokio::test]
    async fn a_bounded_statement_past_its_deadline_fails_the_batch_and_still_lands_late() {
        let db = mem_db().await;
        let slow = |n: i64| format!("SLEEP 300ms; CREATE lane_row SET n = {n};");
        let quick = |n: i64| format!("CREATE lane_row SET n = {n};");
        let error = drive(
            std::slice::from_ref(&db),
            vec![slow(1), quick(2)],
            "lanes test",
            Some(|_| Duration::from_millis(20)),
        )
        .await
        .expect_err("the slow statement runs out of time");
        assert!(format!("{error:#}").contains("没有回话"), "{error:#}");
        assert!(ids(&db).await.is_empty(), "到期时一行都还没落");

        // 调用方早就不等了，那一句照样落库；它后面那一句没被领走。
        for _ in 0..100 {
            if !ids(&db).await.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(ids(&db).await, vec![1]);

        // 同样的一批不设期限：等得到。
        run_on(
            std::slice::from_ref(&db),
            vec![slow(3), quick(4)],
            "lanes test",
        )
        .await
        .unwrap();
        assert_eq!(ids(&db).await, vec![1, 3, 4]);
    }

    /// 一批语句分到几条写道上：每句恰好跑一次，语句比写道少也跑得完，空批不碰库。
    #[tokio::test]
    async fn every_statement_runs_exactly_once_across_the_lanes() {
        let db = mem_db().await;
        let lanes = [db.clone(), db.clone(), db.clone()];
        let statements = (0..20)
            .map(|n| format!("CREATE lane_row SET n = {n};"))
            .collect::<Vec<_>>();
        run_on(&lanes, statements, "lanes test").await.unwrap();
        assert_eq!(ids(&db).await, (0..20).collect::<Vec<_>>());

        run_on(
            &lanes,
            vec!["CREATE lane_row SET n = 20;".to_owned()],
            "lanes test",
        )
        .await
        .unwrap();
        assert_eq!(ids(&db).await.len(), 21, "语句比写道少");

        run_on(&[], Vec::new(), "lanes test").await.unwrap();
        assert!(
            run_on(&[], vec!["RETURN 1;".to_owned()], "lanes test")
                .await
                .is_err(),
            "有语句却没有写道是错，不许静默丢掉"
        );
    }

    /// 一句失败：上抛它的错，不再领新的。只有一条写道时失败之后的语句一句都不发。
    #[tokio::test]
    async fn a_failing_statement_stops_the_lanes_and_surfaces_its_error() {
        let db = mem_db().await;
        let statements = vec![
            "CREATE lane_row SET n = 1;".to_owned(),
            "THROW 'lane boom';".to_owned(),
            "CREATE lane_row SET n = 2;".to_owned(),
            "CREATE lane_row SET n = 3;".to_owned(),
        ];
        let error = run_on(std::slice::from_ref(&db), statements, "lanes test")
            .await
            .expect_err("第二句失败");
        assert!(format!("{error:#}").contains("lane boom"), "{error:#}");
        assert_eq!(ids(&db).await, vec![1], "失败之后的语句没有发");
    }

    /// 开关与介质：要了 0 条不开；内嵌库不开。
    #[test]
    fn lanes_open_only_for_an_external_store_and_a_positive_width() {
        assert!(lanes_allowed(8, true));
        assert!(!lanes_allowed(0, true), "0 = 不开");
        assert!(!lanes_allowed(8, false), "内嵌 kv-mem 没有第二条连接");
    }

    /// 写道的开关状态：没开过可以开；装上就一直用；收掉之后歇一阵再开；只收现役的那一组。
    #[tokio::test]
    async fn the_gate_reopens_only_after_a_rest_and_retires_only_the_current_lanes() {
        let db = mem_db().await;
        let first = WriteLanes::from_connections(vec![db.clone()]);
        let second = WriteLanes::from_connections(vec![db.clone(), db]);
        let now = Instant::now();
        let mut gate = Gate::default();
        assert!(matches!(gate.view(now), GateView::Empty));

        gate.install(first.clone());
        assert!(matches!(gate.view(now), GateView::Open(lanes) if lanes.width() == 1));
        assert!(!gate.retire(&second, now), "不是现役的那一组，不收");
        assert!(matches!(gate.view(now), GateView::Open(_)));

        assert!(gate.retire(&first, now));
        assert!(matches!(gate.view(now), GateView::Closed), "歇着");
        assert!(
            matches!(gate.view(now + REOPEN_AFTER), GateView::Empty),
            "歇够了可以再开"
        );

        gate.install(second);
        assert!(matches!(gate.view(now), GateView::Open(lanes) if lanes.width() == 2));
    }
}
