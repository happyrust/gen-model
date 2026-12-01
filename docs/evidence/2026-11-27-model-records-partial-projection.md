# `/model/records` 按上级节点问：名下只有一部分根有回执时的应答（GitHub #407）——验证记录

日期：2026-11-27。分支 `fix/model-records-partial-projection-407`，接在 PR #384 的 `fix/misc-74`（`56c475431`）上；
代码 `199a07ab0`，规格与 ADR `ba838f04b`。只在本机，没有推送。

## 1. 结论

同一个脚本、同一个库，改前改后各跑一遍。改后六段 71 项全部对上：按 SITE / ZONE 问到的记录与读库时逐条相同，不重复、
不缺；任务在跑时每一次都是。读库路由、单独按根问、批量按根问的应答前后一样。

## 2. 环境

- 隔离的测试站点：库端口 8610、后端端口 8623，只听本机。工程副本是必备数据的库文件加三个设计库（7353、7741、7330）。
- 库 ams7330：364 根（STRU 124、FRMW 124、SUBS 116），STRU 与它名下的 SUBS 都是生成根。读库时：

  | 问的节点 | 条数 |
  |---|---|
  | SITE `23714/1` | 72 |
  | ZONE `23714/2` | 6 |
  | 根 `23714/804`（STRU） | 4 |
  | 它里面的节点 `23714/812`（SUBS） | 1 |
  | 根 `23714/3`（STRU） | 3 |

- 被测程序都是 dev 版：
  - 改前：`0.1.55+ge626fba1f96f`。它是另一条分支编的，`model/records` 的展开与取数函数、读路上的四个文件与
    `origin/refactor`（`dcf7fda9d`）逐字相同。
  - 改后：`0.1.53+gba838f04b761`，干净树，280058368 字节，sha256 `8c960f93d2a0fc54…`。

## 3. 改前改后对照

### 3.1 投影是空的（#74 第 1 点，前后都对）

把测试库里 7330 的模型水位从 46 改成 45，关着增量同步冷重启。六种问法（两个单根、一个根里面的节点、ZONE、SITE、
批量按根）都是 `model_lagging`、`source = model-memory+rocksdb-fallback`、点名问的节点，与读库时逐条相同；SITE 一页 20 条
翻四页合起来也一样。打开增量同步、模型追平后回到 `model-database`。

### 3.2 进程里只有一部分根有回执

| 情形 | 问的节点 | 改前 | 改后 | 读库时 |
|---|---|---|---|---|
| 模型落后，强制重新生成了一根 `23714/804` | SITE | 4 条 | 72 条 | 72 |
| 同上 | 根里面的节点 `23714/812` | 4 条，是整根 804 的 | 1 条 | 1 |
| 模型落后，进程内整库即时生成，测试钩让 4 根失败，其余 360 根都有回执 | SITE | 138 条：69 条每条两遍，另 3 条没有 | 72 条 | 72 |
| 同上 | ZONE | 6 条：3 条每条两遍，另 3 条没有 | 6 条 | 6 |
| 不改水位、不带测试钩，正常跑一次整库模型重建，任务跑着时反复问 | SITE | 65 次里 62 次不是 72 条：从 9 条涨到 144 条 | 52 次都是 72 条 | 72 |
| 设计库不自动初始化、只按需生成：生成 `23714/3`，重启，再生成 `23714/804` | SITE | 4 条，只有后一根的 | 7 条 | 两根合起来 7 |

改后这几种的应答都是 `source = model-memory+rocksdb-fallback`，`durable_fallback_roots` 点名问的那个上级节点；记录除 `owner`
外与读库时逐格相同（从投影读出来的 `owner` 是生成根，从库里读出来的是问的那个节点）。

翻页：表里前两种模型落后的情形（只有一根有回执；360 根有回执、4 根没有），改后按 SITE 一页 20 条翻四页，合起来都与读库时
一样，不重复、不缺。

### 3.3 前后都不变的

- 单独问有回执的根：读投影。单独问没有回执的根（包括失败的那一根）：回读库里的行。
- 批量按根问：逐根条数与读库时一样，只点名回读的那一根。
- 名下一条回执都没有的 ZONE：整个回读。
- 任务跑完、模型追平之后：回到读库，与基线逐条相同。

改前那一趟分三次跑（前四段、任务在跑、只按需生成），共 68 项，记下的是当时的表现；改后一次跑完，71 项（多出来的是改后才核对的
两项翻页与一项来源点名），用时 235 秒。

## 4. 用例

都经构建锁，`--offline --locked`。

- 读路上五个模块（`fast_model::model_memory_store`、`model_record_reader`、`model_read_pool`、
  `data_interface::model_read_route`、`web_service::handlers`）：189 过 / 0 失败 / 7 忽略。忽略的 7 条要连配置好的库或本机的
  APS 源文件。
- 读源码的两组守卫（`refno_native_api_contract`、`refno_native_guards`）：4 + 12 过。
- 新增 5 条，改 1 条：
  - `receipt_roots_under_lists_only_the_outermost_roots_and_never_a_root_that_encloses_the_node`
  - `telling_rows_apart_by_root_only_adds_the_anc_column`
  - `rows_under_shadowed_roots_are_left_out_of_a_durable_read`（连内存库：整读，几行一页、按窗口翻）
  - `a_node_inside_a_receipted_root_reads_only_what_is_under_it`
  - `a_node_with_some_receipted_roots_reads_the_rest_from_durable_rows`
  - `lagging_model_records_fall_back_to_durable_rows_per_root` 改成新的展开形状

带测试的库第一次编到一半被内存护栏停掉，第二次编过；这一步只给主包去掉了调试信息。

## 5. 没有验证的

- **读透形态**：「只列最外层的根」「节点在根里面时只回它名下的」对读透形态同样生效，只有用例，没有在读透的站点上试。
- **真有根失败的增量窗口**：7330 留着的会话里没有动到模型的改动，造不出来。模型落后是改水位造的，根失败是测试钩造的。
- **翻页中途有根新拿到回执**：两页之间要让开的根变了，后一页按新的序列取，这一根的记录可能在后面的页里再出现一次。
  没有专门试：翻页那两项是在回执不再变化时核对的，任务在跑那一段是一页取完的。
- **大库上的开销**：按上级节点问现在要读一遍库，应当与读库路由按同一个节点问相当，没有量。
- **新用例没有在改之前的代码上跑**：改前的表现由真机那一趟记下。
- release 版、前端联调（plant3d-web、plant-ui）没有跑，只看了接口的应答。

## 6. 证据在哪

脚本与证据都在本机的任务临时目录 `D:\work\plant-code\old\_scratch\essential-must\`，不在仓库里：

- 脚本：`e2e\i74.ps1`（六段 A–F）、`e2e\i74-records.ps1`、`e2e\i74-analyze.ps1`。
- 报告：`i74\evidence\after-report.txt`；改前是 `before-report.txt`（前四段）、`before-report-e.txt`、`before-report-f.txt`。
- 每一步的应答：`i74\evidence\{before,after}-<段>-<问法>.json`；任务在跑时逐次问到的条数：`{before,after}-e-inflight-samples.json`。
- 启动日志：`i74\evidence\{before,after}-<段>-backend.log`。
- 用例日志：`i74\evidence\i407-cargo-test.log`、`i407-cargo-test-guards.log`。
