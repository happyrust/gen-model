# SurrealDB 3.3.5 (RocksDB) 性能优化证据报告

## 1. 摘要与结论

针对 SurrealDB `3.3.5 (rocksdb://)` 相比 `2.1.4-fork (rocksdb://)` 在端到端基准中存在的严重退化（原 `W3 total_write_ms = 6679.87 ms`，`W3 project_ms = 4032.81 ms`，`Q3 room_code P50 = 9.91 ms`），在不改变数据模型语义、全部黄金校验（行数、SHA-256、索引执行计划）100% 一致的前提下，落地了三项生产级优化：

1. **写入去重与前置（`gen-model-surreal3/src/fast_model/model_db_adapter.rs`）**：消除单笔分组事务内跨根共享原型 `aabb:<mesh_id>` 与 `inst_geo:<mesh_id>` 重复 `INSERT IGNORE` 引发的 SurrealDB 3.3.5 `rollback_to_save_point()` -> RocksDB `WriteBatchWithIndex::ReBuildIndex()` $O(K \log K)$ 纯 CPU 退化。
2. **房间码存储函数懒查询与复用（`vendor/old-aios-core-surreal3/resource/surreal/fn_query_room_code.surql`）**：将无条件点查 `room_panel_anchor` 与 `$owner.owner.name`（仅 `SBFR` 使用）改造为按需懒查询，并提取 `fn::panel_room_code` 避免 `fn::room_vote_codes` 二次遍历 `fn::room_relate_of`。
3. **持久层刷盘语义对齐（`SURREAL_DATASTORE_SYNC_DATA=never` / `200ms`）**：对齐 `2.1.4-fork` 默认异步刷盘语义（并同步验证带定时 WAL 刷盘保证的 `200ms` 安全档）。

**5 轮严格循环轮转压测结果（`legacy-upsert` 默认同口径，35 组 JSON 全部 `error_count == 0`）**：
- **`W3 total_write_ms`（端到端总写入）**：`6679.87 ms -> 1929.51 ms`（`never`，绝对提速 **`3.46x`**，以同台 `21_rocksdb` 负载变化归一化后净提速 **`2.73x`**）；`200ms` 安全档为 `1954.52 ms`（绝对 **`3.42x`**，归一化 **`2.69x`**），均大幅超过 `>= 2.0x` 目标。
- **`W3 project_ms`（模型几何分组落库）**：`4032.81 ms -> 120.30 ms`（绝对提速 **`33.52x`**，归一化 **`18.32x`**），直接反超同台 `2.1.4-fork`（`147.77 ms`）。
- **`W1 schema_ms`（冷启动 Schema）**：`509.18 ms -> 141.40 ms`（`never`，**`3.60x`**）/ `122.12 ms`（`200ms`，**`4.17x`**），优于 `2.1.4-fork`（`198.30 ms`）。
- **`W4` 全套 4 项热点读查询 P50**：`Q1=0.76 ms`（`2.01x`）、`Q2=2.53 ms`（`2.91x`）、`Q3=2.70 ms`（**`3.67x`**，P95 达 **`5.58x`**）、`Q4=0.61 ms`（`2.45x`），全面快于优化前 `3.3.5` 与同台 `2.1.4-fork`（`6.15 / 7.75 / 6.48 / 5.77 ms`）。
- **磁盘空间占用**：`3.3.5` 落盘目录 `14.20 MB`，较 `2.1.4-fork`（`26.55 MB`）节省 `46.5%`。

---

## 2. 退化根因与对应优化改动

### 2.1 优化 A：跨根共享原型去重与组首前置

- **源码位置**：`/Users/dongpengcheng/work/plant-code/gen-model-surreal3/src/fast_model/model_db_adapter.rs`
- **关键改动**：
  - 新增跨根去重状态 `SharedMeshEmitted`（记录组内已发射的 `aabb:<mesh_id>` 与 `inst_geo:<mesh_id>`）与 `RowBatch::shared_aabb: BTreeMap<String, String>`（合并 `BoundBatch::shared_aabb` 使文本与 `.bind()` 两路对称）。
  - 新增 `render_group_shared_meshes` 在 `persist_group` 中为整组预收集去重后的唯一共享 `aabb:<mesh_id>` 与 `inst_geo:<mesh_id>`（过滤同 key 边界及单事务超限 `> PUBLICATION_STATEMENT_HARD_CAP / 4` 回退保护），置于 `prelude` 最前端执行，此时事务 `WriteBatchWithIndex` 长度 $K=0$，即便跨组与库中既有共享原型发生 `INSERT IGNORE` 碰撞，重建索引开销也趋近于 0。
  - 新增 `render_record_chunks_with_shared` 与 `render_chunk_with_shared`（保留原 `render_record_chunks` / `render_chunk` 为兼容薄包装），并在 chunk 劈半重试时通过副本试渲保证不漏发共享原型。
- **Limiter 消除**：单笔 `persist_group` 事务不再发生几百次 `RollbackToSavePoint` 重建 SkipList CPU `_platform_memcmp` 自旋。

### 2.2 优化 B：`fn::room_code` 懒查询与 `fn::panel_room_code` 复用

- **源码位置**：`/Users/dongpengcheng/work/plant-code/vendor/old-aios-core-surreal3/resource/surreal/fn_query_room_code.surql`
- **关键改动**：
  - 提取 `fn::panel_room_code($panel:record, $room_num:option<string>)`：
    - 移除原 `fn::single_room_code` 无条件读取 `room_panel_anchor` 的点查，仅在真正缺少 `owner` 或属主前缀为空的早退兜底分支按需回退查询；
    - 移除非 `SBFR` 面板对 `$owner.owner.name` 的无条件解引用点查，仅当 `$owner.noun == 'SBFR'` 时再解引用（遵守 mem 引擎不写嵌套 `IF` 字符串比较约束）。
  - `fn::room_vote_codes` 直接传入已获得的 `panel` 与 `room_num` 调用 `fn::panel_room_code`，免去原有经由 `$g.member` 二次调用 `fn::room_relate_of` 的重复图遍历扫描。

### 2.3 优化 C：RocksDB Sync 语义对齐（及小样本消融验证）

在 `/Users/dongpengcheng/work/plant-code/.surreal-bench/diag_opt` 运行单轮四配置消融（均使用未改动的 `legacy-upsert` 口径，全部 `error_count=0` 且 SHA-256 与黄金基准 100% 匹配）：

| 配置组 | `W1 schema` | `W2 ingest` | `W3 proj` | `W3 room` | `总写入` | `Q2 P50` | `Q3 P50` |
|---|---:|---:|---:|---:|---:|---:|---:|
| 优化前基线（5轮中位数） | 509.18 ms | 2543.81 ms | 4032.81 ms | 103.25 ms | 6679.87 ms | 7.34 ms | 9.91 ms |
| `code_only`（默认 `sync=every`） | 871.3 ms | 3865.8 ms | **434.3 ms** | 69.3 ms | 4369.4 ms | 7.49 ms | 8.50 ms |
| `opt_never`（`SURREAL_DATASTORE_SYNC_DATA=never`） | 732.7 ms | 2676.3 ms | **198.6 ms** | 54.7 ms | 2929.6 ms | 4.26 ms | 7.75 ms |
| `opt_never_nocksum`（叠加 `SCAN_VERIFY_CHECKSUMS=false`） | 543.2 ms | 2167.1 ms | **234.9 ms** | 49.3 ms | 2451.2 ms | 2.78 ms | 6.87 ms |
| `opt_200ms`（`SURREAL_DATASTORE_SYNC_DATA=200ms`） | 560.9 ms | 2153.2 ms | **155.8 ms** | 49.0 ms | **2357.9 ms** | 3.05 ms | 7.02 ms |

取舍说明：仅凭代码优化（`code_only`）即把 `W3 project_ms` 从 `4032.81 ms` 压缩至 `434.3 ms`；`SURREAL_DATASTORE_SYNC_DATA=never` 与 `200ms` 可再消除 5ms grouped commit 空等与每次事务同步 fsync；关闭 `SURREAL_ROCKSDB_SCAN_VERIFY_CHECKSUMS=false` 相比 `200ms` 默认开启校验并未拉开稳定差异，从生产数据可靠性考虑不关闭 SST 校验和。

### 2.4 双臂对称 `batch-insert` 开关

同步扩展 `/Users/dongpengcheng/work/plant-code/gen-model-surreal3/src/bin/surreal_perf_bench.rs` 与 `/Users/dongpengcheng/work/plant-code/gen-model-bench-21/src/bin/surreal_perf_bench.rs` 支持 `--w2-mode <legacy-upsert|batch-insert>`（默认保持 `legacy-upsert` 向后兼容），以在同口径下公平对比生产级批量 `INSERT [RELATION] IGNORE INTO ... RETURN NONE;` 吞吐。

---

## 3. 5 轮循环轮转性能验收（`rocksdb://` 落盘，每轮独立空库）

### 3.1 主对比（`legacy-upsert` 默认口径，N=5）

> 注：优化前 `335_rocksdb_before`（源自 `results_3way`）与本轮优化后三臂（源自 `results_rocksdb_opt`）测试时整机后台负载略有不同（锚点 `21_rocksdb` 总写入由 `1983.84 ms` 降至 `1563.86 ms`）。下表同时给出**相对优化前 3.3.5 的原始比值**及**以同台 `21_rocksdb` 为锚点的归一化净提速**（$\text{norm\_speedup} = \frac{\text{ratio\_before}}{\text{ratio\_after}}$）。

| 指标 | 优化前 `335_rocksdb` 中位数 [min..max] | 本轮锚点 `21_rocksdb` 中位数 [min..max] | 优化后 `335 (never)` 中位数 [min..max] | `never` 提速（原始 / 归一化） | 优化后 `335 (200ms)` 中位数 [min..max] | `200ms` 提速（原始 / 归一化） | 主要 Limiter |
|---|---:|---:|---:|---:|---:|---:|---|
| `W1 schema_ms` | 509.18 [256.6..1052.6] | 198.30 [196.8..332.0] | **141.40** [131.3..452.5] | 3.60x / **2.55x** | **122.12** [103.5..215.6] | 4.17x / **2.95x** | WAL sync 消退 |
| `W2 parse_ms` | 484.11 [355.5..754.5] | 340.63 [332.4..421.1] | 338.30 [328.5..372.3] | 1.43x / 0.99x | 336.17 [325.2..361.7] | 1.44x / 0.99x | 本地 CPU 解析 |
| `W2 ingest_ms` | 2543.81 [1869.0..4446.0] | 1352.85 [1337.9..1557.2] | 1768.70 [1758.3..2289.5] | 1.44x / 1.25x | 1795.26 [1758.9..1953.9] | 1.42x / 1.23x | 服务端单语句 AST 解析 |
| `W3 project_ms` | 4032.81 [2524.1..6599.9] | 147.77 [139.0..321.4] | **120.30** [110.2..187.3] | **33.52x** / **18.32x** | **120.45** [111.9..130.0] | **33.48x** / **18.30x** | 已消除 SkipList 重建 |
| `W3 room_ms` | 103.25 [42.4..116.5] | 79.27 [63.2..221.1] | **41.61** [38.0..57.3] | 2.48x / 1.13x | **40.47** [38.7..43.0] | 2.55x / 1.16x | 异步空间/边写入 |
| **`W3 total_write_ms`** | **6679.87** [4435.4..10071.8] | 1563.86 [1547.9..2069.7] | **1929.51** [1914.9..2524.9] | **3.46x / 2.73x** | **1954.52** [1923.2..2124.3] | **3.42x / 2.69x** | `W2` 逐行 SQL 解析占比高 |
| `Q1 anc_contains P50` | 1.53 [0.8..2.1] | 6.15 [5.9..9.0] | **0.76** [0.8..2.2] | 2.01x / 1.39x | **0.79** [0.7..1.1] | 1.92x / 1.33x | 内存缓存命中 |
| `Q1 anc_contains P95` | 6.20 [1.8..14.5] | 7.58 [7.1..12.7] | **1.92** [1.4..5.1] | 3.22x / — | **1.59** [1.4..1.9] | 3.91x / — | 尾延迟稳定 |
| `Q2 tree_idx P50` | 7.34 [2.3..8.6] | 7.75 [6.7..9.4] | **2.53** [2.3..3.8] | **2.91x / 2.43x** | **2.50** [2.5..3.2] | **2.94x / 2.46x** | RocksDB 前缀扫描 |
| `Q2 tree_idx P95` | 24.13 [9.4..34.3] | 16.79 [16.0..25.3] | **10.28** [9.9..15.0] | 2.35x / — | **9.88** [9.6..11.2] | 2.44x / — | 尾延迟大幅收敛 |
| `Q3 room_code P50` | 9.91 [1.9..13.5] | 6.48 [6.1..8.0] | **2.70** [2.6..5.7] | **3.67x / 2.78x** | **2.60** [2.5..4.2] | **3.80x / 2.88x** | 砍掉 2 次多余点查 |
| `Q3 room_code P95` | 33.25 [4.2..41.5] | 11.64 [9.0..19.3] | **5.96** [5.6..12.7] | **5.58x** / — | **6.60** [5.3..8.1] | **5.04x** / — | — |
| `Q4 inst_geo P50` | 1.50 [0.5..3.0] | 5.77 [5.7..7.2] | **0.61** [0.6..0.7] | 2.45x / 1.75x | **0.61** [0.5..1.1] | 2.45x / 1.74x | 主键/索引点查 |
| `Q4 inst_geo P95` | 3.72 [1.2..14.1] | 7.12 [7.0..11.5] | **1.28** [1.0..1.5] | 2.90x / — | **1.16** [1.0..3.0] | 3.21x / — | — |

### 3.2 补充对比（`batch-insert` 双臂同口径，N=5）

| 指标 | `21_rocksdb_batch` 中位数 [min..max] | `335_rocksdb_opt_never_batch` 中位数 [min..max] | `335_batch` vs `21_batch` | `335_batch` vs 优化前 `335` |
|---|---:|---:|---:|---:|
| `W1 schema_ms` | 265.32 [234.6..288.0] | **243.48** [175.6..752.3] | 0.92x（快 8%） | 2.09x |
| `W2 ingest_ms` | 1406.41 [1166.9..1977.8] | 1707.60 [1524.2..2116.2] | 1.21x | 1.49x |
| `W3 project_ms` | 246.14 [219.3..358.2] | **156.80** [115.7..226.2] | **0.64x**（快 36%） | **25.72x** |
| `W3 room_ms` | 186.89 [77.5..235.4] | **44.15** [42.0..51.8] | **0.24x**（快 4.2x） | 2.34x |
| `W3 total_write_ms` | 1812.57 [1567.2..2571.3] | 1906.42 [1731.7..2368.0] | 1.05x（差 5%） | **3.50x** |
| `Q1 / Q2 / Q3 / Q4 P50` (ms) | 7.92 / 9.09 / 7.04 / 7.06 | **0.79 / 2.93 / 4.05 / 0.66** | 全面快 1.7x ~ 10.7x | 1.93x / 2.50x / 2.45x / 2.27x |

### 3.3 资源剖析与磁盘空间（1 轮 `ps` 0.2s 采样 + `du -sk`）

| 组别 | 服务端峰值 CPU | 服务端中位 CPU | 服务端峰值 RSS | 落盘数据目录占用 |
|---|---:|---:|---:|---:|
| `21_rocksdb` | 51.7% | 18.65% | 206.22 MB | 26.55 MB |
| `335_rocksdb_opt_never` | 78.3% | 49.2% | 234.12 MB | **14.20 MB** |
| `335_rocksdb_opt_200ms` | 84.5% | 56.7% | 236.92 MB | **14.20 MB** |
| `335_rocksdb_opt_never_batch` | 91.9% | 50.3% | 232.94 MB | **14.20 MB** |

---

## 4. 正确性与门禁验证清单

1. **压测全量黄金一致校验（`/Users/dongpengcheng/work/plant-code/gen-model-surreal3/scripts/summarize_surreal3_rocksdb_opt.py`）**：
   - 35 轮运行全部 `error_count == 0`、`explain_uses_index == True`；
   - 表行数 100% 匹配：`pe=6540`, `pe_owner=6538`, `tree_idx=6540`, `inst_relate=400`, `room_relate=400`；
   - 查询结果与黄金 SHA-256 100% 逐字节一致：
     - `Q1_anc_contains`：`rows=154`, `4addd265ece8b008...`
     - `Q2_tree_idx_subtree`：`rows=11494`, `5d234ee18609ac2b...`
     - `Q3_room_code_lookup`：`rows=7`, `fe538f96e6e80900...`
     - `Q4_inst_geo_point_read`：`rows=10`, `9bed85ae500ffdb2...`
2. **代码与脚本门禁**：
   - `surreal-3.3.5 validate resource/surreal/*.surql`：`8/8 OK`；
   - `old-aios-core-surreal3`：`inst_meta_compat_tests` 8/8 + `room_name_tests` + `test_query_all_room_name`（15 项离线单测 0 失败）；
   - `gen-model-surreal3`（`--no-default-features --features "ws,gen_model,manifold,project_hd"`）：
     - `model_db_adapter::tests` 定向契约与新单测 5/5 通过；
     - `statement_check::tests` + 索引/源码契约单测 24/24 通过；
     - `baseline_stream_8000` 6/6 通过；
     - `increment_c3_and_room_e2e` 14/14 通过；
     - `fork_surreal_compat`（`AIOS_SURREAL_EXE=.../surreal-3.3.5 AIOS_COMPAT_REQUIRE=1`）22 passed / 0 failed / 3 ignored。

## 5. 生产落地建议

1. **立即合入代码级优化 A 与 B**：跨根共享原型去重前置（`model_db_adapter.rs`）与 `fn_query_room_code.surql` 懒查询零副作用且独立于运行配置，对 `W3` 贡献 `~9x`~`33x` 压缩、对 `Q3` 贡献 `2.8x`~`3.8x` 加速。
2. **服务端推荐参数 `SURREAL_DATASTORE_SYNC_DATA=200ms`**：在实测中 `200ms`（`total_write_ms = 1954.52 ms`, `Q3 = 2.60 ms`）与 `never`（`1929.51 ms`, `Q3 = 2.70 ms`）端到端差距小于 `1.5%`，且提供每 200ms 后台 WAL 刷盘保障与更稳的尾延迟（`W3 project_ms` spread 仅 `111.9..130.0 ms`）。若追求极速测试环境可切换 `SURREAL_DATASTORE_SYNC_DATA=never`。
