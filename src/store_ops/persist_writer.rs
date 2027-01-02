//! 落盘写者（ADR-077 D2 / D9 / D10）：**前台流着解析 / 生成，后台按 lane 单写者逐笔把事务文本写进库**。
//! 出处是基线摄入那条写者队列（2026-09-07 起 `versioned_db::baseline_ingest`，2026-09-14 抬成
//! `sql_write_queue`）。这里把它泛化成两条 lane 共用的一份：属性 lane 照旧收元素批事务；模型 lane
//!   7997 真库上曾经把重试预算耗尽（模型面 4 / 8 写者实测更慢，见 zone-partitioned plan）。并行度要
//! 失败不中断消费：**队列必须被排空**，否则生产者卡在 `send` 上永远收不了尾。要不要在第一笔
//! 每一笔都带期限（[`transaction_timeout`]）：WS router 会把 pending response 留到重连，一次挂起
//! 就是一条 lane 永远收不了尾（2026-09-06 run-ad 16:38）。超时按可重试处理再试一次，仍超就记账。

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use surrealdb::{Surreal, engine::any::Any};
use tokio::sync::mpsc;

use crate::sul_db_link::{LinkHandle, LinkLost};

/// 属性 lane 的有界队列容量：解析最多领先写者这么多笔事务。
pub(crate) const QUEUE_CAPACITY: usize = 8;
pub(crate) use super::write_budget::{queued_bytes, queue_stats};
/// 模型 lane 的有界队列深度（按片计）：一片在库里写、一片渲好等着、生成侧在攒第三片（ADR-077 D9）。
pub(crate) const MODEL_LANE_DEPTH: usize = 2;

/// 单笔事务的基础期限；随字节数往上加，见 [`transaction_timeout`]。
const TRANSACTION_BASE_TIMEOUT: Duration = Duration::from_secs(30);
const TRANSACTION_TIMEOUT_CAP: Duration = Duration::from_secs(180);
/// 冲突重试预算，与 `surreal_retry::execute_surreal_checked_on` 同值。
const CONFLICT_ATTEMPTS: usize = 16;
/// 超时之后再试几次。超时不是冲突：库那头可能已经在做，重试是赌它这次能回来，赌一次就够。
const TIMEOUT_RETRIES: usize = 1;
/// 允许在写的一笔耗完两次执行期限，另留一次小事务的调度余量。
pub(crate) const ENQUEUE_TIMEOUT: Duration = Duration::from_secs(
    TRANSACTION_TIMEOUT_CAP.as_secs() * (TIMEOUT_RETRIES as u64 + 1)
        + TRANSACTION_BASE_TIMEOUT.as_secs(),
);

/// 一笔事务的期限：30 s 是小事务的口径，每 MiB SQL 加 8 s，上限 180 s（`publication_timeout_for` 的口径）。
pub(crate) fn transaction_timeout(sql_bytes: usize) -> Duration {
    let per_mib = Duration::from_secs(8 * (sql_bytes / (1024 * 1024)) as u64);
    (TRANSACTION_BASE_TIMEOUT + per_mib).min(TRANSACTION_TIMEOUT_CAP)
}

/// 交给写者的一笔：已经包好 `BEGIN … COMMIT` 的事务文本，加一个只给失败样例用的标签。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteJob {
    pub sql: String,
    pub label: String,
    /// 这一笔写成之后算多少条已存（入库进度的分子，`ingest_progress`）。缺省 0 = 不计数。
    pub units: u64,
    /// 这一笔算哪一段。目录依赖段写成一笔另记一笔（[`Lane::written_dependency`]），不动 `units` 那个数。
    pub segment: WriteSegment,
}

/// 一笔事务属于入库的哪一段（Spec 043 FR-041）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WriteSegment {
    /// 元素批、模型切片，以及不单列进度的那些笔。
    #[default]
    Elements,
    /// 基线收尾的目录依赖事务：进度里单列「目录依赖 a / b 笔」。
    Dependency,
}

impl WriteJob {
    pub(crate) fn new(sql: impl Into<String>, label: impl Into<String>) -> Self {
        Self { sql: sql.into(), label: label.into(), units: 0, segment: WriteSegment::Elements, }
    }

    pub(crate) fn with_units(mut self, units: u64) -> Self {
        self.units = units;
        self
    }

    pub(crate) fn in_segment(mut self, segment: WriteSegment) -> Self {
        self.segment = segment;
        self
    }
}

/// 附着于排队与执行中的事务，供调用方延长资源保护期，写者无需知道资源类型。
type WriteLifetime = Arc<dyn std::fmt::Debug + Send + Sync>;

/// 许可只跟随通道中的事务，公开的 WriteJob 仍可独立构造和比较。
#[derive(Debug)]
pub(crate) struct QueuedJob {
    job: WriteJob,
    _charge: super::write_budget::Charge,
    // 前台被取消后写者仍可排空已接收的事务，快照须等最后一笔结束。
    _lifetime: Option<WriteLifetime>,
}

impl std::borrow::Borrow<WriteJob> for QueuedJob {
    fn borrow(&self) -> &WriteJob { &self.job }
}

#[derive(Clone)]
pub(crate) struct LaneSender {
    sender: mpsc::Sender<QueuedJob>,
    lifetime: Option<WriteLifetime>,
}

impl LaneSender {
    pub(crate) fn channel(capacity: usize) -> (Self, mpsc::Receiver<QueuedJob>) {
        let (sender, receiver) = mpsc::channel(capacity.max(1));
        (Self { sender, lifetime: None }, receiver)
    }

    pub(crate) fn with_lifetime(mut self, lifetime: WriteLifetime) -> Self {
        self.lifetime = Some(lifetime);
        self
    }

    pub(crate) async fn closed(&self) {
        self.sender.closed().await;
    }

    pub(crate) async fn send_async(&self, job: WriteJob) -> anyhow::Result<()> {
        self.enqueue(job, &super::write_budget::BUDGET).await
    }

    async fn enqueue(
        &self,
        mut job: WriteJob,
        budget: &'static super::write_budget::WriteBudget,
    ) -> anyhow::Result<()> {
        let bytes = job.sql.len();
        // 不把上游为拼接 SQL 预留的多余容量带进队列。
        job.sql.shrink_to_fit();
        let send = async {
            let charge = tokio::select! {
                biased;
                () = self.closed() => anyhow::bail!("写入通道已关闭"),
                charge = budget.reserve(bytes) => charge,
            };
            self.sender
                .send(QueuedJob {
                    job,
                    _charge: charge,
                    _lifetime: self.lifetime.clone(),
                })
                .await
                .map_err(|_| anyhow::anyhow!("写入通道已关闭"))
        };
        // 预算和队列共用同一期限。取消等待会同时释放许可和快照保护。
        tokio::time::timeout(ENQUEUE_TIMEOUT, send)
            .await
            .map_err(|_| anyhow::anyhow!("写入等待超时（{ENQUEUE_TIMEOUT:?}，SQL {bytes} 字节）"))?
    }
}

/// 第一笔失败之后怎么办。两档都**照常把队列排空**，区别只在还发不发库。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnWriteError {
    /// 接着写后面的事务。属性 lane 用它：一笔坏批不该让其余几万行也进不去，
    Continue,
    /// 后面的事务只丢不发。模型 lane 用它：一笔失败整库反正要清，继续往库里写只是白花时间。
    StopWriting,
}

/// 写者任务的收尾账：失败次数与前几条样例（错误文本进日志与回执），以及这条 lane 的体量与重试。
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WriterOutcome {
    pub errors: usize,
    pub samples: Vec<String>,
    /// 成功提交的事务数。
    pub transactions: usize,
    /// 成功提交的事务文本字节数合计。
    pub bytes: usize,
    /// 乐观事务冲突后重试的次数（ADR-077 D3 那道门的尺子）。
    pub conflict_retries: usize,
    /// 撞上期限的次数。
    pub timeouts: usize,
    /// 写者从起到**最后一笔写完**的墙钟毫秒数（一笔没写过就是到排空为止）。
    /// 两半都收工——按「到排空」算，模型 lane 的账会被数据半边的收工时刻顶上去（7997 实测：模型半边
    pub elapsed_ms: u64,
    /// 库连接断了、整条 lane 提前收工时的那一次断开（ADR-104）。
    pub link_lost: Option<LinkLost>,
    /// 断开时还排在队里、没发的笔数。丢接收端那一刻正卡在 `send` 上的那一笔可能漏计，所以是「至少」。
    pub abandoned: usize,
}

impl WriterOutcome {
    pub(crate) fn record(&mut self, context: &str, error: anyhow::Error) {
        self.errors += 1;
        if self.samples.len() < 3 {
            // `{:#}`：把标签与库的原话整条链打出来，只打最外层就只剩标签。
            self.samples.push(format!("{context}: {error:#}"));
        }
    }

    /// 把账折成一句话；`None` = 干净。
    pub(crate) fn failure(&self, what: &str) -> Option<String> {
        (self.errors > 0).then(|| {
            let left_behind = if self.link_lost.is_some() {
                format!("; 库连接已断，至少 {} 笔排着没发", self.abandoned)
            } else {
                String::new()
            };
            format!(
                "{what} SurrealDB write failed {} time(s); samples: {}{left_behind}",
                self.errors,
                self.samples.join("; ")
            )
        })
    }

    /// 排空时打的那一行账（ADR-077 后果 6）。
    pub(crate) fn summary(&self, lane: &str) -> String {
        format!(
            "persist lane drained: lane={lane} transactions={} bytes={} elapsed_ms={} conflict_retries={} timeouts={} errors={} link_lost={} abandoned={}",
            self.transactions,
            self.bytes,
            self.elapsed_ms,
            self.conflict_retries,
            self.timeouts,
            self.errors,
            self.link_lost.is_some(),
            self.abandoned
        )
    }
}

/// 一笔失败按哪一档处理。
enum Attempt {
    Done,
    Conflict(anyhow::Error),
    TimedOut,
    Failed(anyhow::Error),
    /// 库连接判断开了：这一笔不等期限，整条 lane 收工。
    LinkLost,
}

/// 生产的「发一笔」：把事务文本发给 `db`、等它回话。传输失败与语句失败都成 `Err`，文字带 `context`。
async fn send_to(db: &Surreal<Any>, sql: String, context: &str) -> anyhow::Result<()> {
    let mut response = db
        .query(sql)
        .await
        .map_err(|error| anyhow::anyhow!("{context} transport failed: {error}"))?;
    // 回滚掉的事务会给出错语句之前的每一条都报一句笼统的「事务失败」，只看第一条永远看不到
    let mut errors = response.take_errors().into_iter().collect::<Vec<_>>();
    errors.sort_by_key(|(index, _)| *index);
    if !errors.is_empty() {
        anyhow::bail!(
            "{context} statements failed: {}",
            errors
                .into_iter()
                .map(|(index, error)| format!("statement {index}: {error}"))
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    Ok(())
}

/// 发一次：请求（带期限）与断开信号竞速，已经断着就不发。
async fn attempt_once<S, F>(send: &S, job: &WriteJob, link: &LinkHandle) -> Attempt
where
    S: Fn(String) -> F,
    F: Future<Output = anyhow::Result<()>>,
{
    let request = tokio::time::timeout(transaction_timeout(job.sql.len()), send(job.sql.clone()));
    tokio::select! {
        biased;
        () = link.until_down() => Attempt::LinkLost,
        result = request => match result {
            Ok(Ok(())) => Attempt::Done,
            Ok(Err(error))
                if crate::surreal_retry::is_retryable_surreal_write_error(&error.to_string()) =>
            {
                Attempt::Conflict(error)
            }
            Ok(Err(error)) => Attempt::Failed(error),
            Err(_) => Attempt::TimedOut,
        },
    }
}

/// 一笔没写成：库连接断了（整条 lane 收工），或者别的失败（记账，按 [`OnWriteError`] 走）。
enum JobFailure {
    LinkLost(LinkLost),
    Failed(anyhow::Error),
}

/// 执行一笔：冲突按指数退避重试、超时再试一次，其余错误原样返回；库连接断了立刻返回、不再重试。
/// 重发靠 `INSERT IGNORE` / `UPSERT` 收敛——两条 lane 渲的行都是这个形状。
async fn execute_job<S, F>(
    send: &S,
    job: &WriteJob,
    context: &str,
    link: &LinkHandle,
    outcome: &mut WriterOutcome,
) -> Result<(), JobFailure>
where
    S: Fn(String) -> F,
    F: Future<Output = anyhow::Result<()>>,
{
    let mut conflicts = 0usize;
    let mut timeouts = 0usize;
    loop {
        match attempt_once(send, job, link).await {
            Attempt::Done => return Ok(()),
            Attempt::Conflict(error) => {
                conflicts += 1;
                if conflicts >= CONFLICT_ATTEMPTS {
                    return Err(JobFailure::Failed(
                        error.context(format!("{}: conflict retries exhausted", job.label)),
                    ));
                }
                outcome.conflict_retries += 1;
                tokio::time::sleep(crate::surreal_retry::conflict_retry_backoff(conflicts)).await;
            }
            Attempt::TimedOut => {
                timeouts += 1;
                outcome.timeouts += 1;
                if timeouts > TIMEOUT_RETRIES {
                    return Err(JobFailure::Failed(anyhow::anyhow!(
                        "{context} timed out {timeouts} time(s) after {:?} each ({} bytes): {}",
                        transaction_timeout(job.sql.len()),
                        job.sql.len(),
                        job.label
                    )));
                }
            }
            Attempt::Failed(error) => {
                return Err(JobFailure::Failed(error.context(job.label.clone())));
            }
            Attempt::LinkLost => {
                return Err(JobFailure::LinkLost(LinkLost::from_status(
                    &link.current(),
                    format!("{} 没写完", job.label),
                )));
            }
        }
    }
}

/// 起一个单写者：逐笔从队列取事务、逐笔执行（含期限与冲突重试），直到队列关闭并排空；
/// 库由调用方给（测试对一次性 `mem://` 实例用）。过去还有一个取本进程 `SUL_DB` 的包装，
pub(crate) fn spawn_writer_on(
    db: Surreal<Any>,
    receiver: mpsc::Receiver<impl std::borrow::Borrow<WriteJob> + Send + Sync + 'static>,
    context: &'static str,
    on_error: OnWriteError,
    written_units: Arc<AtomicU64>,
    written_dependency: Arc<AtomicU64>,
    link: LinkHandle,
) -> tokio::task::JoinHandle<WriterOutcome> {
    let send = move |sql: String| {
        let db = db.clone();
        async move { send_to(&db, sql, context).await }
    };
    spawn_writer_with(send, receiver, context, on_error, written_units, written_dependency, link)
}

/// [`spawn_writer_on`] 的本体，「发一笔」由调用方给：测试注入永不返回的 future，模拟请求挂在断了的连接上。
fn spawn_writer_with<S, F>(
    send: S,
    mut receiver: mpsc::Receiver<impl std::borrow::Borrow<WriteJob> + Send + Sync + 'static>,
    context: &'static str,
    on_error: OnWriteError,
    written_units: Arc<AtomicU64>,
    written_dependency: Arc<AtomicU64>,
    link: LinkHandle,
) -> tokio::task::JoinHandle<WriterOutcome>
where
    S: Fn(String) -> F + Send + Sync + 'static,
    F: Future<Output = anyhow::Result<()>> + Send + 'static,
{
    tokio::task::spawn(async move {
        let started = Instant::now();
        let mut last_write_done: Option<Duration> = None;
        let mut outcome = WriterOutcome::default();
        let (probe_idle, probe_execute) = lane_probe_steps(context);
        loop {
            let idle = crate::bench_probe::span(probe_idle);
            let job = tokio::select! {
                biased;
                () = link.until_down() => {
                    let lost = LinkLost::from_status(&link.current(), format!("{context} 停收"));
                    give_up(&mut outcome, &mut receiver, context, lost);
                    break;
                }
                received = receiver.recv() => match received {
                    Some(job) => job,
                    None => break,
                },
            };
            drop(idle);
            if outcome.errors > 0 && on_error == OnWriteError::StopWriting {
                continue;
            }
            crate::surreal_retry::pace_write().await;
            let _busy = crate::bench_probe::span(probe_execute);
            let job: &WriteJob = std::borrow::Borrow::borrow(&job);
            match execute_job(&send, job, context, &link, &mut outcome).await {
                Ok(()) => {
                    outcome.transactions += 1;
                    outcome.bytes += job.sql.len();
                    written_units.fetch_add(job.units, Ordering::Relaxed);
                    if job.segment == WriteSegment::Dependency {
                        written_dependency.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(JobFailure::Failed(error)) => outcome.record(context, error),
                Err(JobFailure::LinkLost(lost)) => {
                    give_up(&mut outcome, &mut receiver, context, lost);
                    last_write_done = Some(started.elapsed());
                    break;
                }
            }
            last_write_done = Some(started.elapsed());
        }
        outcome.elapsed_ms = last_write_done
            .unwrap_or_else(|| started.elapsed())
            .as_millis() as u64;
        outcome
    })
}

/// 这条 lane 在计时探针（`bench_probe`）里的两个步骤名：等下一笔、写一笔。两者之和就是写者的墙钟，
fn lane_probe_steps(context: &'static str) -> (&'static str, &'static str) {
    match context {
        "model slice" => ("lane.model.idle", "lane.model.execute"),
        "element batch" => ("lane.attr.idle", "lane.attr.execute"),
        _ => ("lane.other.idle", "lane.other.execute"),
    }
}

/// 库连接断了：记一笔失败、记下这次断开，队里已有的非阻塞取出计入 `abandoned`。调用方随即结束写者，
fn give_up<J>(outcome: &mut WriterOutcome, receiver: &mut mpsc::Receiver<J>, context: &str, lost: LinkLost) {
    outcome.record(context, anyhow::Error::new(lost.clone()));
    outcome.link_lost = Some(lost);
    receiver.close();
    while receiver.try_recv().is_ok() {
        outcome.abandoned += 1;
    }
}

/// 收尾写入管线：先关闭 sender、等写者把队列排空，再把账交出去。
pub(crate) async fn drain_writer<J>(
    sender: mpsc::Sender<J>,
    writer: tokio::task::JoinHandle<WriterOutcome>,
) -> WriterOutcome {
    drop(sender);
    match writer.await {
        Ok(outcome) => outcome,
        Err(error) => {
            let mut outcome = WriterOutcome::default();
            outcome.record("writer task join failed", anyhow::anyhow!("{error}"));
            outcome
        }
    }
}

/// 一条写入 lane：一条有界 channel + 一个单写者。属性 / 模型各一条，不同 lane 并发、同 lane 串行。
pub struct Lane {
    name: &'static str,
    sender: Option<LaneSender>,
    writer: tokio::task::JoinHandle<WriterOutcome>,
    written_units: Arc<AtomicU64>,
    written_dependency: Arc<AtomicU64>,
}

impl Lane {
    /// 在 `db` 上起一条 lane。库与库连接状态都由调用方显式给——`Lane` 自己不设默认。
    pub(crate) fn spawn_on(
        db: Surreal<Any>,
        name: &'static str,
        capacity: usize,
        on_error: OnWriteError,
        link: LinkHandle,
    ) -> Self {
        let (sender, receiver) = LaneSender::channel(capacity);
        let written_units = Arc::new(AtomicU64::new(0));
        let written_dependency = Arc::new(AtomicU64::new(0));
        Self {
            name,
            sender: Some(sender),
            writer: spawn_writer_on(
                db,
                receiver,
                name,
                on_error,
                written_units.clone(),
                written_dependency.clone(),
                link,
            ),
            written_units,
            written_dependency,
        }
    }

    pub(crate) fn name(&self) -> &'static str { self.name }

    /// 写成的那些笔的 [`WriteJob::units`] 之和，边写边涨；进度采样器拿着它读，不等排空。
    pub(crate) fn written_units(&self) -> Arc<AtomicU64> { self.written_units.clone() }

    /// 目录依赖段（[`WriteSegment::Dependency`]）写成的笔数，边写边涨。
    pub(crate) fn written_dependency(&self) -> Arc<AtomicU64> { self.written_dependency.clone() }

    /// 给生产者的那一头。`drain` 之后再调是编程错误。
    pub(crate) fn sender(&self) -> LaneSender {
        self.sender
            .clone()
            .expect("a persist lane hands out senders only before it is drained")
    }

    /// 关掉自己那一份 sender、等写者排空、交账。生产者手里 clone 出去的 sender 也得先掉，
    pub(crate) async fn drain(mut self) -> WriterOutcome {
        let sender = self.sender.take().expect("a persist lane is drained exactly once");
        let outcome = drain_writer(sender.sender, self.writer).await;
        log::info!("{}", outcome.summary(self.name));
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::store_ops::write_budget::WriteBudget;

    #[tokio::test]
    async fn a_lane_charges_utf8_bytes_and_releases_after_the_writer_drops_the_job() {
        static BUDGET: WriteBudget = WriteBudget::new(16);
        let (sender, mut receiver) = LaneSender::channel(1);
        let mut sql = String::with_capacity(1024);
        sql.push_str("测试");
        sender.enqueue(WriteJob::new(sql, "wide"), &BUDGET).await.unwrap();
        assert_eq!(BUDGET.available(), 10);
        let writing = receiver.recv().await.unwrap();
        assert_eq!(writing.job.sql, "测试");
        assert_eq!(BUDGET.available(), 10);
        drop(writing);
        assert_eq!(BUDGET.available(), 16);
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_lane_times_out_without_a_late_write_or_leaked_permit() {
        static BUDGET: WriteBudget = WriteBudget::new(8);
        let (sender, mut receiver) = LaneSender::channel(1);
        let lifetime = Arc::new(());
        let sender = sender.with_lifetime(lifetime.clone());
        sender.enqueue(WriteJob::new("one", "1"), &BUDGET).await.unwrap();
        let start = tokio::time::Instant::now();
        let err = sender.enqueue(WriteJob::new("two", "2"), &BUDGET).await.unwrap_err();
        assert!(err.to_string().contains("超时"), "{err}");
        assert!(start.elapsed() >= ENQUEUE_TIMEOUT);
        assert_eq!(BUDGET.available(), 5);
        drop(sender);
        assert_eq!(Arc::strong_count(&lifetime), 2);
        assert_eq!(receiver.recv().await.unwrap().job.sql, "one");
        assert!(receiver.recv().await.is_none());
        assert_eq!(BUDGET.available(), 8);
        assert_eq!(Arc::strong_count(&lifetime), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn oversized_waiters_cancel_on_timeout_and_writer_exit_across_lanes() {
        static BUDGET: WriteBudget = WriteBudget::new(4);
        let (first, mut rx) = LaneSender::channel(1);
        let (second, other) = LaneSender::channel(1);
        first.enqueue(WriteJob::new("large", "first"), &BUDGET).await.unwrap();
        let writing = rx.recv().await.unwrap();
        assert_eq!(BUDGET.available(), 0);
        let blocked = || second.enqueue(WriteJob::new("large", "second"), &BUDGET);
        assert!(blocked().await.unwrap_err().to_string().contains("超时"));
        let mut pending = Box::pin(blocked());
        assert!(futures::poll!(&mut pending).is_pending());
        let start = tokio::time::Instant::now();
        drop(other);
        assert!(pending.await.unwrap_err().to_string().contains("关闭"));
        assert_eq!(start.elapsed(), Duration::ZERO);
        drop(writing);
        assert_eq!(BUDGET.available(), 4);
        first.enqueue(WriteJob::new("next", "third"), &BUDGET).await.unwrap();
        assert_eq!(rx.recv().await.unwrap().job.sql, "next");
        assert_eq!(BUDGET.available(), 4);
    }

    async fn database(label: &str) -> Surreal<Any> {
        let db = surrealdb::engine::any::connect("mem://").await.unwrap();
        db.use_ns("persist_writer").use_db(label).await.unwrap();
        db
    }

    fn pe_job(dbnum: u32, n: usize) -> WriteJob {
        WriteJob::new(
            format!(
                "BEGIN TRANSACTION; INSERT IGNORE INTO pe [{{ id: pe:{dbnum}_{n}, dbnum: {dbnum} }}] RETURN NONE; COMMIT TRANSACTION;"
            ),
            format!("element batch #{n}"),
        )
    }

    #[test]
    fn a_clean_run_reports_nothing() {
        assert_eq!(WriterOutcome::default().failure("increment"), None);
    }

    #[test]
    fn the_account_keeps_at_most_three_samples() {
        let mut outcome = WriterOutcome::default();
        for index in 0..5 {
            outcome.record("element batch", anyhow::anyhow!("boom {index}"));
        }
        assert_eq!(outcome.errors, 5);
        assert_eq!(outcome.samples.len(), 3);
        let failure = outcome.failure("increment").expect("failure summary");
        assert!(failure.contains("failed 5 time(s)"), "{failure}");
    }

    #[test]
    fn the_transaction_timeout_grows_with_bytes_and_caps() {
        assert_eq!(transaction_timeout(0), Duration::from_secs(30));
        assert_eq!(transaction_timeout(2 * 1024 * 1024), Duration::from_secs(46));
        assert_eq!(transaction_timeout(64 * 1024 * 1024), Duration::from_secs(180));
    }

    #[tokio::test]
    async fn drain_writer_waits_for_the_writer_to_consume_everything() {
        const MESSAGES: usize = 8;
        let (sender, mut receiver) = mpsc::channel::<WriteJob>(MESSAGES);
        for i in 0..MESSAGES {
            sender.try_send(pe_job(1, i)).unwrap();
        }
        let consumed = Arc::new(AtomicUsize::new(0));
        let writer_consumed = consumed.clone();
        let writer = tokio::task::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            let mut seen = 0usize;
            while receiver.recv().await.is_some() {
                seen += 1;
            }
            writer_consumed.store(seen, Ordering::SeqCst);
            WriterOutcome::default()
        });
        let outcome = drain_writer(sender, writer).await;
        assert_eq!(outcome, WriterOutcome::default());
        assert_eq!(consumed.load(Ordering::SeqCst), MESSAGES, "写者必须被排空");
    }

    #[tokio::test]
    async fn drain_writer_reports_a_panicked_writer_as_a_failure() {
        let (sender, receiver) = mpsc::channel::<WriteJob>(1);
        let writer = tokio::task::spawn(async move {
            drop(receiver);
            panic!("writer died");
        });
        let outcome = drain_writer(sender, writer).await;
        assert_eq!(outcome.errors, 1);
        assert!(outcome.samples[0].contains("writer task join failed"), "{:?}", outcome.samples);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_lane_lands_every_job_and_keeps_the_account() {
        let db = database("lane").await;
        let lane = Lane::spawn_on(db.clone(), "element batch", 4, OnWriteError::Continue, LinkHandle::steady());
        let sender = lane.sender();
        let mut bytes = 0usize;
        for n in 0..10 {
            let job = pe_job(7, n);
            bytes += job.sql.len();
            sender.send_async(job).await.unwrap();
        }
        drop(sender);
        let outcome = lane.drain().await;
        assert_eq!(outcome.errors, 0, "{:?}", outcome.samples);
        assert_eq!(outcome.transactions, 10);
        assert_eq!(outcome.bytes, bytes);
        #[derive(serde::Deserialize)]
        struct Count {
            n: i64,
        }
        let rows: Vec<Count> = db
            .query("SELECT count() AS n FROM pe WHERE dbnum = 7 GROUP ALL;").await.unwrap().take(0).unwrap();
        assert_eq!(rows[0].n, 10);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_lane_account_stops_the_clock_at_the_last_write_not_at_drain() {
        #[derive(serde::Deserialize)]
        struct Count {
            n: i64,
        }
        let db = database("idle_tail").await;
        let spawned = Instant::now();
        let lane = Lane::spawn_on(db.clone(), "model slice", 2, OnWriteError::StopWriting, LinkHandle::steady());
        let sender = lane.sender();
        sender.send_async(pe_job(9, 0)).await.unwrap();
        sender.send_async(pe_job(9, 1)).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let rows: Vec<Count> = db
                .query("SELECT count() AS n FROM pe WHERE dbnum = 9 GROUP ALL;").await.unwrap().take(0).unwrap();
            if rows.first().is_some_and(|row| row.n == 2) {
                break;
            }
            assert!(Instant::now() < deadline, "两笔没有在 5 s 内落地");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        drop(sender);
        let outcome = lane.drain().await;
        let total_ms = spawned.elapsed().as_millis() as u64;
        assert_eq!(outcome.transactions, 2, "{:?}", outcome.samples);
        assert!(outcome.elapsed_ms + 300 <= total_ms, "耗时不该把空等的尾巴算进去: elapsed_ms={} 起到排空={total_ms}", outcome.elapsed_ms);
    }

    /// 两条 lane 并发往同一个库写不同的表，行都在、互不干扰（ADR-077 D2 / D3 的 mem 版）。
    #[tokio::test(flavor = "multi_thread")]
    async fn two_lanes_write_the_same_database_concurrently() {
        let db = database("two_lanes").await;
        let attributes = Lane::spawn_on(db.clone(), "element batch", 4, OnWriteError::Continue, LinkHandle::steady());
        let model = Lane::spawn_on(db.clone(), "model slice", 2, OnWriteError::StopWriting, LinkHandle::steady());
        let attribute_sender = attributes.sender();
        let model_sender = model.sender();
        let producers = tokio::join!(
            async move {
                for n in 0..20 {
                    attribute_sender.send_async(pe_job(9, n)).await.unwrap();
                }
            },
            async move {
                for n in 0..20 {
                    model_sender
                        .send_async(WriteJob::new(
                            format!(
                                "BEGIN TRANSACTION; INSERT RELATION IGNORE INTO inst_relate [{{ id: inst_relate:{n}, in: pe:9_{n}, out: inst_info:{n}, dbnum: 9 }}] RETURN NONE; COMMIT TRANSACTION;"
                            ),
                            format!("model slice roots=[9/{n}]"),
                        ))
                        .await.unwrap();
                }
            }
        );
        let _ = producers;
        let (attributes, model) = tokio::join!(attributes.drain(), model.drain());
        assert_eq!(attributes.errors, 0, "{:?}", attributes.samples);
        assert_eq!(model.errors, 0, "{:?}", model.samples);
        #[derive(serde::Deserialize)]
        struct Count {
            n: i64,
        }
        let mut response = db
            .query("SELECT count() AS n FROM pe WHERE dbnum = 9 GROUP ALL; SELECT count() AS n FROM inst_relate WHERE dbnum = 9 GROUP ALL;")
            .await.unwrap();
        let pe: Vec<Count> = response.take(0).unwrap();
        let relate: Vec<Count> = response.take(1).unwrap();
        assert_eq!(pe[0].n, 20);
        assert_eq!(relate[0].n, 20);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_statement_error_is_recorded_and_stop_writing_skips_the_rest() {
        let db = database("stop").await;
        let lane = Lane::spawn_on(db.clone(), "model slice", 2, OnWriteError::StopWriting, LinkHandle::steady());
        let sender = lane.sender();
        sender
            .send_async(WriteJob::new(
                "BEGIN TRANSACTION; INSERT IGNORE INTO pe [{ id: pe:3_0, dbnum: 3 }] RETURN NONE; THROW 'bad slice'; COMMIT TRANSACTION;",
                "model slice roots=[1/1]",
            ))
            .await.unwrap();
        sender.send_async(pe_job(3, 1)).await.unwrap();
        drop(sender);
        let outcome = lane.drain().await;
        assert_eq!(outcome.errors, 1, "{:?}", outcome.samples);
        assert!(
            outcome.samples[0].contains("roots=[1/1]") && outcome.samples[0].contains("bad slice"),
            "失败样例要带标签与原因: {:?}",
            outcome.samples
        );
        assert_eq!(outcome.transactions, 0, "StopWriting 之后的那一笔不许再发");
        assert_eq!(outcome.conflict_retries, 0);
        #[derive(serde::Deserialize)]
        struct Count {
            n: i64,
        }
        let rows: Vec<Count> = db
            .query("SELECT count() AS n FROM pe WHERE dbnum = 3 GROUP ALL;").await.unwrap().take(0).unwrap();
        assert!(rows.is_empty() || rows[0].n == 0, "{}", rows.len());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn continue_keeps_writing_after_a_failure() {
        let db = database("continue").await;
        let lane = Lane::spawn_on(db.clone(), "element batch", 2, OnWriteError::Continue, LinkHandle::steady());
        let sender = lane.sender();
        sender
            .send_async(WriteJob::new("BEGIN TRANSACTION; THROW 'bad batch'; COMMIT TRANSACTION;", "element batch #0"))
            .await.unwrap();
        sender.send_async(pe_job(4, 1)).await.unwrap();
        drop(sender);
        let outcome = lane.drain().await;
        assert_eq!(outcome.errors, 1);
        assert_eq!(outcome.transactions, 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_written_units_count_only_landed_jobs_while_the_lane_runs() {
        let db = database("units").await;
        let lane = Lane::spawn_on(db.clone(), "element batch", 2, OnWriteError::Continue, LinkHandle::steady());
        let written = lane.written_units();
        let sender = lane.sender();
        sender.send_async(pe_job(5, 0).with_units(3)).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while written.load(Ordering::Relaxed) < 3 {
            assert!(Instant::now() < deadline, "写成的那笔没有在排空之前计进去");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        sender
            .send_async(
                WriteJob::new("BEGIN TRANSACTION; THROW 'bad batch'; COMMIT TRANSACTION;", "element batch #1").with_units(5),
            )
            .await.unwrap();
        sender.send_async(pe_job(5, 2).with_units(2)).await.unwrap();
        sender.send_async(pe_job(5, 3)).await.unwrap();
        drop(sender);
        let outcome = lane.drain().await;
        assert_eq!(outcome.errors, 1);
        assert_eq!(outcome.transactions, 3);
        assert_eq!(written.load(Ordering::Relaxed), 5, "写失败的那笔带的 5 条不算，不带条数的那笔算 0");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stopped_lane_counts_nothing_after_the_failure() {
        let db = database("stopped-units").await;
        let lane = Lane::spawn_on(db.clone(), "model slice", 2, OnWriteError::StopWriting, LinkHandle::steady());
        let written = lane.written_units();
        let sender = lane.sender();
        sender.send_async(pe_job(6, 0).with_units(2)).await.unwrap();
        sender
            .send_async(
                WriteJob::new("BEGIN TRANSACTION; THROW 'database gone'; COMMIT TRANSACTION;", "model slice roots=[6/1]")
                .with_units(3),
            )
            .await.unwrap();
        sender.send_async(pe_job(6, 2).with_units(4)).await.unwrap();
        drop(sender);
        let outcome = lane.drain().await;
        assert_eq!((outcome.transactions, outcome.errors), (1, 1), "{:?}", outcome.samples);
        assert_eq!(written.load(Ordering::Relaxed), 2, "坏的那笔与它之后交进来的都不算");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_dependency_segment_counts_its_own_landed_jobs() {
        let db = database("dependency-units").await;
        let lane = Lane::spawn_on(db.clone(), "element batch", 4, OnWriteError::Continue, LinkHandle::steady());
        let (units, dependency) = (lane.written_units(), lane.written_dependency());
        let sender = lane.sender();
        sender.send_async(pe_job(7, 0).with_units(3)).await.unwrap();
        sender.send_async(pe_job(7, 1).in_segment(WriteSegment::Dependency)).await.unwrap();
        sender
            .send_async(
                WriteJob::new(
                    "BEGIN TRANSACTION; THROW 'bad dependency'; COMMIT TRANSACTION;",
                    "cata dependency dbnum=7 cata=1 tx#1",
                )
                .in_segment(WriteSegment::Dependency),
            )
            .await.unwrap();
        sender.send_async(pe_job(7, 2).in_segment(WriteSegment::Dependency)).await.unwrap();
        drop(sender);
        let outcome = lane.drain().await;
        assert_eq!((outcome.transactions, outcome.errors), (3, 1), "{:?}", outcome.samples);
        assert_eq!(dependency.load(Ordering::Relaxed), 2, "写失败的那笔不算");
        assert_eq!(units.load(Ordering::Relaxed), 3, "目录依赖的笔不动元素段的条数");
    }

    fn hanging_send(
        sent: &Arc<AtomicUsize>,
    ) -> impl Fn(String) -> std::future::Pending<anyhow::Result<()>> + Send + Sync + 'static {
        let sent = sent.clone();
        move |_sql| {
            sent.fetch_add(1, Ordering::SeqCst);
            std::future::pending()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_link_ends_the_lane_without_waiting_out_the_deadline() {
        for on_error in [OnWriteError::Continue, OnWriteError::StopWriting] {
            let (link, manual) = LinkHandle::manual(crate::sul_db_link::SETTLE);
            manual.up();
            let sent = Arc::new(AtomicUsize::new(0));
            let (sender, receiver) = mpsc::channel::<WriteJob>(4);
            let writer = spawn_writer_with(
                hanging_send(&sent),
                receiver,
                "element batch",
                on_error,
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                link,
            );
            for n in 0..3 {
                sender.send(pe_job(8, n)).await.unwrap();
            }
            while sent.load(Ordering::SeqCst) < 1 {
                tokio::task::yield_now().await;
            }
            let lost_at = tokio::time::Instant::now();
            manual.down();
            let outcome = tokio::time::timeout(Duration::from_secs(600), writer)
                .await
                .unwrap_or_else(|_| panic!("{on_error:?}: 断开之后写者没收工"))
                .expect("writer joins");
            assert!(lost_at.elapsed() < transaction_timeout(0), "{on_error:?}: 断开之后还等了 {:?}", lost_at.elapsed());
            assert!(outcome.link_lost.is_some(), "{on_error:?}");
            assert_eq!(outcome.errors, 1, "{on_error:?}: {:?}", outcome.samples);
            assert!(outcome.samples[0].contains("库连接已断") && outcome.samples[0].contains("#0 没写完"), "{:?}", outcome.samples);
            assert_eq!(outcome.abandoned, 2, "{on_error:?}");
            assert_eq!(outcome.transactions, 0);
            assert_eq!(sent.load(Ordering::SeqCst), 1, "排着的不许再发");
            assert!(sender.send(pe_job(8, 9)).await.is_err(), "{on_error:?}: 写者停收之后 send 要立刻报错");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_lane_on_a_lost_link_sends_nothing() {
        let (link, manual) = LinkHandle::manual(crate::sul_db_link::SETTLE);
        manual.down();
        let sent = Arc::new(AtomicUsize::new(0));
        let (sender, receiver) = mpsc::channel::<WriteJob>(4);
        let writer = spawn_writer_with(
            hanging_send(&sent),
            receiver,
            "model slice",
            OnWriteError::StopWriting,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            link,
        );
        let outcome = tokio::time::timeout(Duration::from_secs(600), writer)
            .await.expect("已经断着，写者立刻收工").expect("writer joins");
        assert!(outcome.link_lost.is_some());
        assert_eq!((outcome.errors, outcome.abandoned), (1, 0));
        assert_eq!(sent.load(Ordering::SeqCst), 0);
        assert!(sender.send(pe_job(8, 0)).await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_lane_stops_when_the_link_drops() {
        let (link, manual) = LinkHandle::manual(crate::sul_db_link::SETTLE);
        manual.up();
        let written = Arc::new(AtomicU64::new(0));
        let (sender, receiver) = mpsc::channel::<WriteJob>(4);
        let writer = spawn_writer_with(
            |_sql: String| std::future::ready(Ok::<(), anyhow::Error>(())),
            receiver,
            "element batch",
            OnWriteError::Continue,
            written.clone(),
            Arc::new(AtomicU64::new(0)),
            link,
        );
        sender.send(pe_job(8, 0).with_units(1)).await.unwrap();
        while written.load(Ordering::Relaxed) < 1 {
            tokio::task::yield_now().await;
        }
        manual.down();
        let outcome = tokio::time::timeout(Duration::from_secs(600), writer)
            .await.expect("空等时断开，写者自己收工").expect("writer joins");
        assert_eq!(outcome.transactions, 1);
        assert!(outcome.link_lost.is_some());
        assert!(sender.send(pe_job(8, 1)).await.is_err());
    }

    #[test]
    fn the_account_names_a_lost_link_and_the_jobs_left_behind() {
        let mut outcome = WriterOutcome::default();
        let lost = LinkLost { since: None, misses: 3, what: "element batch #2 没写完".to_string(), };
        outcome.record("element batch", anyhow::Error::new(lost.clone()));
        outcome.link_lost = Some(lost);
        outcome.abandoned = 7;
        let failure = outcome.failure("increment").expect("failure summary");
        assert!(failure.contains("库连接已断"), "{failure}");
        assert!(failure.ends_with("; 库连接已断，至少 7 笔排着没发"), "{failure}");
        let summary = outcome.summary("element batch");
        assert!(summary.ends_with("errors=1 link_lost=true abandoned=7"), "{summary}");
    }
}
