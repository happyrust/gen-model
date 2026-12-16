//! 使用内嵌数据库的诊断程序共用的运行时。

/// 4.0.2 在调试构建下执行 kv-mem 查询可能超过 Tokio 默认工作线程栈。
pub fn run_with_store(task: impl std::future::Future<Output = anyhow::Result<()>>) -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_stack_size(16 * 1024 * 1024)
        .enable_all()
        .build()?;
    runtime.block_on(task)
}
