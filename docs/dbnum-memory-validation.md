# 逐库初始化内存验收

## 测量点

对外部持久 RocksDB 串行执行初始化。只测初始化客户端，数据库服务进程须单独监控。探针先初始化 SYS 元数据和房间参照，再逐库记录任务开始、输入就绪、释放前后、写入排空、空间树同步和任务返回后的进程读数。失败、取消也会触发释放守卫，不能据此认定初始化成功，验收还要核对结果和水位。

macOS 的 private 是物理足迹，另有系统分配器统计的在用堆和分配区总量。Linux 优先用 smaps_rollup 私有页，Windows 用私有提交量。整组缺少稳定的 private 读数时统一回退到 RSS。不同指标不能直接比较。健康页 model_cache 下的 initialization_memory 只保留最近 32 轮，released_inputs_still_live 用弱引用检查已经移出缓存但仍有读者的输入。并发时这些读数只反映整个进程。

## 复测

在独立的运行目录配置持久 RocksDB 和 AMS 数据副本，每组使用新建的空存储。只在运行环境注入连接凭据。先在项目根目录构建。

```sh
forge build --locked -p aios-probes --bin initialize_ams_dbnums --bin dbnum_tree_memory
python3 scripts/test_check_dbnum_memory.py
```

在独立运行目录运行探针。库序可从 [样本](dbnum-memory-samples.csv) 第一组的 dbnum 列取得。这里的 REPO 指向项目根目录。

```sh
set -- $(awk -F, '$1=="heap-a" {print $3}' "$REPO/docs/dbnum-memory-samples.csv")
"$REPO/target/debug/initialize_ams_dbnums" --with-model --memory-detail --idle-seconds=60 "$@" >init.log 2>&1 || exit 1
for i in 1 2 3 4 5; do
  "$REPO/target/debug/dbnum_tree_memory" 2 96 1688 1688 1520 2128 1924 2633 8242 7650
done
```

按实际新增条目分批标定，取五个独立进程的每条字节数中位数。合成树只能估算空间树占用。换平台、换构建或换数据集须重新标定。本轮为 27,571 条，中位数 380.319 字节。

```sh
python3 "$REPO/scripts/check_dbnum_memory.py" init.log --mode distinct --tree-bytes 380.319
```

不同库须有 50 个，预热 10 个，剩余 40 个及最后 10 个的校正斜率都须 ≤ 2 MiB/库。同库模式用 --mode repeat，须同一进程执行 20 次实际重建，预热 5 次后斜率 ≤ 1 MiB/轮。普通探针不会清理已有库，需在独立夹具另行恢复待初始化状态。脚本退出码 0、1、2 分别表示达标、增长超标、输入无效。斜率使用最小二乘，空闲采样不参与评分。

## 默认预算和回退

- 初始化根集只写磁盘。可复用根集的内存缓存上限为 2 库、64 MiB，每文件 4 版本。model_root_set_cache_max_dbnums 或 model_root_set_cache_max_mb 设为 0 即关闭内存复用。
- 生成输入最多 2 库，每份元素缓存 100,000 条。持久模式 overlay 上限 10,000 根，空闲时收至 2,000 根，AIOS_MODEL_IDLE_OVERLAY_ROOTS=0 可关闭空闲收缩。
- AIOS_CATA_CACHE_MB 控制目录解析缓存的估算字节预算，默认 4 MiB，0 关闭，256 恢复原值。目录条目数量仍受 200,000 条上限约束。逐出后后续请求可能需要重解析。
- 两条写入通道共享 64 MiB SQL 容量许可，超大单笔可以独占，生产者尚未入队的内容及执行期副本不在此限额内。
- AIOS_MEMORY_BUDGET_MB 默认 4096。服务默认只监测，AIOS_MEMORY_ENFORCE=1 才启用压力分级清理、减少后续生成并发及暂停新批次派发。不能限制单个正在运行的任务或替代操作系统的进程内存上限。

## AMS 实测记录

macOS，Forge dev 构建，独立 RocksDB，10 个 DESI 库与 40 个属性库交错。每组 50 个库，9,069 个根全部生成，8000 库均有 3 条目录依赖缺失警告。各组只跑了一轮。表中耗时累加逐库 wall_ms，不含系统预热、末尾空闲和探针额外采样。前两组在调整目录预算前运行，后两组通过环境变量显式指定 4 MiB，随后将该值设为默认。

| 组别 | 目录预算及进程设置 | 末库在用堆 MiB | 末库物理足迹 MiB | 校正 MiB/库 | 末 10 库校正 MiB/库 | 耗时秒 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| heap-a | 256 MiB | 182.4 | 448.1 | 3.66 | -44.35 | 92.0 |
| heap-b | 256 MiB，逐库 --pressure-relief | 180.7 | 520.3 | 7.11 | 36.31 | 95.7 |
| heap-c | 4 MiB | 155.6 | 756.5 | 11.68 | 26.32 | 91.3 |
| heap-d | 4 MiB，启动前设置 MallocSpaceEfficient=1 | 144.6 | 217.8 | 3.25 | 7.53 | 94.6 |

四组均未达标。heap-d 单独标定为 270.977 字节/条，只在 macOS 探针进程设置该环境变量，服务未自动开启。heap-b 在 task_released 后请求回收，50 次 API 返回值均为 0。前两组运行期间有部分构建活动，系统压力可能影响回收时机，不能从单次物理足迹差值推断收益。

heap-a 中 8000 库释放输入前后在用堆为 333.1 和 146.8 MiB，物理足迹两次都是 621.6 MiB。末库结束 60 秒后物理足迹为 279.2 MiB。各组任务结束时输入缓存、已移出但仍有读者的输入、根集内存缓存和 SQL 写入计费都为零。降低目录预算后在用堆仍有增长，仍需按分配栈定位存活对象。空间树在本批次只能解释约 7 至 10 MiB，暂不改造。

直连探针没有经过服务的任务注册表，registry_units 为零不能证明服务不保留已完成任务的明细。服务验收还要通过真实批次调用检查该项，并在相同负载下重复比较。每个模式都应在无其他构建压力的环境复测。
