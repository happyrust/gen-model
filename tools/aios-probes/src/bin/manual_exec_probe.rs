use std::sync::Arc;
use std::time::Duration;

use aios_database::data_interface::batch_scheduler::BatchScheduler;
use aios_database::data_interface::batch_worker::drain_queue_until_empty;
use aios_database::data_interface::task_registry::TaskRegistry;
use aios_database::data_interface::tidb_manager::AiosDBManager;

/// CLI twin of the frontend "更新模型 → 执行" button（合流后为「扫描 + 入队 →
/// 等队空」，rollout 第九节第 6 条）: enqueues the pending batches for
/// `<project>` against the SurrealDB configured in the current working
/// directory's `DbOption.toml`, drains the queue with the same consumer loop
/// the batch worker uses, then prints the receipt and每个批次的终态 JSON
/// (for E2E evidence and idempotency/recovery checks).
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let project = std::env::args()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("usage: manual_exec_probe <project> [mdb] [dbnum]"))?;
    // 第二个参数是本期执行范围照哪个 MDB 解，省略则用 DbOption.toml 的 mdb_name。
    let mdb = std::env::args().nth(2);
    // Optional single-dbnum selector keeps destructive E2E probes isolated
    // from unrelated pending files in the same MDB.
    let selected_dbnums = std::env::args()
        .nth(3)
        .map(|arg| arg.parse::<u32>().map(|dbnum| vec![dbnum]))
        .transpose()?;

    aios_database::attach_store_connected().await?;
    let manager = Arc::new(AiosDBManager::init_form_config().await?);

    let receipt = manager
        .enqueue_manual_update(&project, mdb.as_deref(), selected_dbnums.as_deref())
        .await;
    println!("ENQUEUE-RECEIPT-JSON|{}", serde_json::to_string(&receipt)?);

    // 派发门（Spec 043）：库连接不是「连着并已落定」一条不出，进程刚起时探活还没回过。
    if let Some(wait) = BatchScheduler::global()
        .wait_for_link(Duration::from_secs(30))
        .await
    {
        println!("LINK-GATE-CLOSED|{wait}");
    }
    let ran = drain_queue_until_empty(&manager).await;
    println!("RAN-BATCHES|{ran}");

    let registry = TaskRegistry::global();
    for info in receipt.enqueued.iter().chain(receipt.merged.iter()) {
        match registry.get(&info.task_id) {
            Some(entry) => {
                println!("BATCH-TASK-JSON|{}", serde_json::to_string(&entry)?);
            }
            None => println!("BATCH-TASK-MISSING|{}", info.task_id),
        }
    }
    Ok(())
}
