# 首次初始化「部分失败」取证链修复计划：失败记录点名失败根，Hex 不再把文件头当现场

> 状态：待评审（plannotator 批注 / 批准）。评审通过前不改代码、不跑 cargo。
>
> 来源：Factory Droid 会话 `2a81e949-985e-4773-9a4f-46f36f6314be`（标题「分析问题出现的原因」，2026-12-11）给出了根因分析但没有动代码；本文在主检出逐条复核它的结论，补上它没覆盖的部分，并给出解决方案。
>
> 复核基线：主检出工作区（`refactor @ 9fdef446c` 加未提交改动），行号按工作区当前文件。发布线 `release/0.1.68-r29` 有同一段逻辑，目录是 `src/runtime_exec/`。

## 0. 结论

1. **库文件没坏。** 截图里的 256 字节是健康的文件头。
2. **真正的问题是库 30511 首次初始化时，模型 25 根里有 2 根没生成出来。** 属性面已落库，模型水位没盖。
3. **面板之所以看不懂，是取证链断了两处：** 失败记录的「原因」用的是成功回执的模板，只有「失败 2」，没有根号和错因；Hex 抓取从这句话里解析不出页坐标，就退回文件头。
4. **解决分两层：** 现场按第 3 节查出那 2 根并补跑（不用改代码）；代码按第 4 节修两处小改动，让以后同类失败直接说出「哪几根、什么错」。

## 1. 现象

监控面板失败清单里库 `30511` 有一条失败，点「查看 Hex」看到：

- 错误信息：`首次按需初始化完成：解析 353595 个元素、整库模型 25 根已直写（失败 2），水位与写入标记一笔收口`
- 数据来源：失败时保存的字节，失败记录 `bf-20261211T143243.398-30511-1`
- 文件 `JE30511_0001`（67,395,584 B，32908 页，页大小 2048 B），诊断码 `HX1 db30511 e1 p0 @00000000+0100`，页类型 0（文件头）

「完成」和「失败」写在同一句里，配上一屏十六进制，看上去像库文件坏了。

## 2. 根因（已核对代码）

### 2.1 为什么说文件没坏

- 67,395,584 ÷ 2048 = 32,908 页，与界面的页数一致。
- 页头 `+0x34 page_size_words = 0x200 = 512` 字，即 2048 B，自洽。
- 页头 `+0x28 latest_session_page = 0x0000808b = 32907`，正好是最后一页的页号。
- 前 4 个字里的 `0x0000772f = 30511` 是本库库号。

（droid 的回答把 `+0x28` 的值写成了 `0x0000088d`，是笔误；截图字节是 `00 00 80 8b`，十进制 32907 和它的判断都没错。）

### 2.2 这条失败记录是怎么来的

| # | 位置 | 事实 |
|---|---|---|
| 1 | `src/data_interface/manual_update.rs:3239-3261` | 首次初始化成功返回时，回执文案是固定模板，批次状态 `BatchStatus::Applied`；`failed = units.len() - generated`，只有个数 |
| 2 | `src/data_interface/manual_update/types.rs:404-418` | `aggregate_manual_status`：有成有败就是 `Partial` |
| 3 | `src/data_interface/batch_worker/runner.rs:823-874` | `Failed` 和 `Partial` 都落失败记录，原因来自 `failure_reason(batch_message, &result.units, &result.warnings)` |
| 4 | `src/data_interface/batch_worker.rs:3420-3442` | `failure_reason`：`batch_message` 存在就直接返回它，不看 `units`。能点名根的 `failed_roots_summary`（`:3453`）在这条路上用不到 |
| 5 | `src/data_interface/batch_failure_log.rs:280-287`，`crates/aios-db-hex/src/lib.rs:854-877` | 落记录时拿这句原因去抓 Hex 现场。`parse_error_location`（`:171-226`）只认 `extent N page N`、`page N`、`offset`、文件头类字样，这句话一个都不命中，于是 extent 1、无 page、无 offset；`inspect_file_hex`（`:612-661`）从 0 起读 `FAILURE_CONTEXT_BYTES = 256` 字节（`:27`） |
| 6 | `src/data_interface/dbnum_initialize.rs:866-873`、`:891-907` | 失败根的真实原因只进 `log::error!` 和单元自己的 `message`。`log::` 默认不落盘，所以它只活在任务回执（进程内存）里 |

### 2.3 复核时补充的四点（droid 会话没有覆盖）

1. **只有首次初始化这一条路会被模板盖住。** 增量窗口成功时 `batch.message` 是 `None`（`manual_update.rs:3400`、`:3495`），只跑模型的任务没有 `batch`，两者都会落到 `failed_roots_summary`，原因里本来就点名根。「成功的批次带文案」同时「单元里有失败」只在首次初始化出现。
2. **这条失败不记连败、不停跑。** `Partial` 加批次 `Applied` 得到 `DataFailureBooking::Clear`（`crates/aios-increment/src/failure.rs:514-531`）。属性水位已盖，模型水位没盖（`dbnum_initialize.rs:129-150`，收尾那行控制台日志会写 `失败根=2 … model_sesno=未盖`）。
3. **之后会自动补，而且后续记录是点名的。** 失败根进进程内账本按退避重试（30 s 起逐次翻倍、10 min 封顶，同一错误连败 5 次判死）。模型水位从没盖过，所以每次补都是整库重排，默认连续失败 3 次停下等人（`runner.rs:673-735`，`failure.rs:533-557`）。这些记录的原因来自单元清单，会写「N 根没生成成：根（noun）：错因」。这一点是按代码推断的，没有在现场验证。
4. **面板没有任何「未定位」提示。** Hex 弹窗只在定位成功时显示「已自动定位」徽标（`tools/deploy-dash/web-vue/src/modals/BinaryHexModal.vue:70`）；「查看 Hex」入口只排除了队列停滞（`tools/deploy-dash/web-vue/src/domain/status.js:297-299`）。

## 3. 现场现在怎么查、怎么补（不用改代码）

在跑服务的那台机器上做，`<服务地址>` 用现场的。

1. **先看 30511 更晚的失败记录。** 面板失败清单，或 `GET <服务地址>/api/v1/batch-failures?dbnum=30511&limit=50`。
   - `reason_from` 是 `result.units（没生成成的根）` 的：`reason` 就是「N 根没生成成：根（noun）：错因」。
   - 写着「整库模型重排已连续失败 3 次 … 最近一次：…」的：自动重排已封顶停下，里面同样有根和错因。
   - 一条更晚的都没有：要么后面的整库重排已经成功（看第 3 步），要么增量同步被暂停或服务重启过，自动补还没跑。
2. **任务回执**（进程没重启才有）。失败记录里有 `task_id`，`GET <服务地址>/api/v1/tasks/<task_id>`，看 `result.units` 里 `status` 为 `failed` 的两条：`root_refno`、`noun`、`message`。
3. **模型水位盖没盖。** `/health` 里的 `whole_library_retries.30511` 和 `batch_failures.30511`。两格都没有、且该库模型水位（`model_sesno`）已盖，说明后来的重排已补齐 25 根，这条记录只是历史。
4. **控制台。** 搜 `dbnum=30511 初始化完成`（带 `失败根=2 … model_sesno=未盖`）。逐根原因 `dbnum=30511 初始化根 … 失败：…` 走的是 `log::error!`，没开日志落盘就看不到。
5. **按错因处理。**

| 单元 `message` 的样子 | 含义 | 处理方向 |
|---|---|---|
| 生成器自己的报错（缺目录引用、布尔运算失败、索引里没有某元素等） | 这一根的数据或生成代码有问题 | 按具体错因修数据或修代码 |
| `room membership of root … could not be computed` | 这一根的房间归属算不出 | 查房间计算 |
| `root … renders to N bytes, over the … byte transaction cap` | 单根体量超过单笔事务上限 | 评估上限或该根的写法 |
| `root was neither generated nor reported` | 生成端提前停了，这根没轮到 | 看更早的报错 |
| `carries no receipt`、`carries … removal(s)` | 引擎缺陷 | 带走 `logs/` 报缺陷 |

6. **补跑。** 原因修好后 `POST <服务地址>/api/v1/dbnums/30511/model/rebuild`（人工整库重排，成了账就清），或 `POST <服务地址>/api/v1/update/execute`。保存新会话或重启服务也会从头再数。

## 4. 代码改动方案

目标：再出现「初始化缺根」时，失败记录、控制台、面板三处都直接说出哪几根、什么错；Hex 面板不再把健康的文件头当成出错现场。

不做的事：不改 `Partial` 的判定，不改失败记账，不改水位，不改 `failure_reason` 的优先级。

### 4.1 首次初始化的回执文案点名失败根（P1，核心）

- 文件：`src/data_interface/manual_update.rs:3239-3247`（发布线在 `src/runtime_exec/manual_update.rs:3150` 附近）。
- 做法：把文案抽成一个纯函数，按模型结论分三种。
  - 全成：保持现状「首次按需初始化完成：… 水位与写入标记一笔收口」。
  - 缺根（`failed > 0`）：`首次按需初始化部分完成：解析 {count} 个元素、属性面已落库；整库模型 {generated} 根已直写、{failed} 根没生成成，模型水位未盖（留给整库重排）。` 后面接现成的 `failed_roots_summary`（点名前 3 根，每根错因最多 200 字）。「模型水位盖没盖」直接取 `InitializationOutcome.model_stamped`。
  - 模型半边自己报错、一根都没有（`all_roots_ok == false` 且没有失败单元）：按代码推断，现在会写成「整库模型 0 根已直写（失败 0），水位与写入标记一笔收口」。改成「模型半边没跑成，原因见 warnings，模型水位未盖」。实施时先确认这条推断。
- 效果：任务回执的 `result.batch.message`、控制台「失败原因」行、失败记录 `reason`、`/api/v1/error-log`、面板失败清单、Hex 弹窗的错误信息，全部自动带上根和错因。单元错因里如果本身带页坐标（读库类错误），Hex 抓取也会定位到那一页。已有测试都不用改。
- 备选（不推荐）：改 `failure_reason`，批次成功且有失败根时把根摘要拼进去。`src/data_interface/batch_worker/tests/part2.rs:642-643` 钉着「批次文案优先」，`:709` 钉着调用原文，都要跟着改。

### 4.2 失败记录带上完整的失败根清单（P2，可选）

- 文件：`src/data_interface/batch_failure_log.rs`（`BatchFailure` 与 `to_record`），`src/data_interface/batch_worker/runner.rs:845-873`。
- 做法：记录里加一格 `failed_roots: [{ root, noun, message }]`，放全部失败根和完整错因。
- 理由：4.1 的摘要只点名 3 根、每根 200 字；任务回执重启即丢；逐根的 `log::error!` 默认不落盘。加这一格之后，落盘记录本身就是完整证据。只加字段，现有读取方不受影响。

### 4.3 Hex 抓取：没定位到就明说（P1）

- 文件：`crates/aios-db-hex/src/lib.rs`（`captured_dump_from_record`，`:905` 起），必要时 `crates/aios-server/src/db_hex.rs:75-102`。
- 做法：记录里的 `auto_located_from` 为空时，给还原出来的快照加一句说明：「原因里没有页坐标，没法定位出错位置；下面是文件头（page 0），只能说明文件头本身完好。模型生成类失败请看任务回执 units 里的根和错因」。文字版诊断的第一行同样标「未定位」。
- 抓取本身不变（256 字节文件头仍是有用的文件身份证据），记录格式不变，所以对已经落盘的老记录同样生效，包括这次截图里的那一条。
- 面板不用改：`BinaryHexModal.vue` 已经有「说明」一行显示 `dump.note`，复制完整诊断时也带上。
- 备选：没定位到就不抓。缺点是弹窗会改读当前文件，并提示「这条记录没有保存失败时的字节」，说法不准，还少一份证据。

### 4.4 面板「查看 Hex」入口（P2，可选）

- 现状：只要 `dbnum > 0` 且不是队列停滞就给按钮。
- 方案 A：不动，靠 4.3 的说明。
- 方案 B：代理把「是否定位到」透传给前端，未定位的失败不显示「查看 Hex」。要动 `deploy-dash-proto`、`tools/deploy-dash/deploy-dash/src/data/stack.rs` 的 `failure_rows`、`web-vue`，并重建内嵌面板。`stack.rs` 现在有较大的未提交改动，要先和那份改动对齐。

### 4.5 测试

- 新增：文案函数的三种情形；把缺根文案交给 `failure_reason` 之后，原因里含根号、noun、错因。
- 新增：`aios-db-hex` 未定位的记录还原后带说明；带 `extent N page N` 的原因照旧定位。
- 新增：`aios-server` 的 `db_hex` 按 `failure_id` 打开未定位记录时 `note` 有说明。
- 选了 4.2 的话：`to_record` 带 `failed_roots`，没有失败根时是空数组。
- 不受影响、不应改动：`part2.rs:567`、`:642-646`、`:709`；`batch_failure_log.rs` 里对 `reason_from` 的断言；`crates/aios-db-hex/src/lib.rs:1501-1519`；`scripts/stack/tests/storage-version.tests.ps1:154`（它钉的是「首次按需初始化失败」，不是「完成」）。

## 5. 验证

1. 单测。所有 cargo 经 `output/ops/with-build-lock.ps1` 跑（写这份文档时 `build.lock` 有人占着，排队即可）。范围：`test --lib -- data_interface::batch_worker`、`test -p aios-db-hex`、`test -p aios-server db_hex`。
2. 老记录回放。拿现场这条 `bf-20261211T143243.398-30511-1`（或拷回来的当天 `logs/batch-failures-*.jsonl`）按 `failure_id` 打开 Hex，应看到「未定位」说明。
3. 端到端。首次初始化路径看起来不认 `AIOS_TEST_FAIL_ROOTS`（钩子在 `model_refresh.rs`，`dbnum_initialize.rs` 没有引用），实施时确认；不认的话缺根的首次初始化靠单测覆盖，现场再出现时看失败清单是否直接点名根。

## 6. 落地方式与风险

- 在哪改：主检出有 166 个未提交改动，其中 `manual_update.rs`、`batch_worker.rs`、`runner.rs`、`deploy-dash/src/data/stack.rs` 都有改动在途（前三个文件的改动没有碰到本方案涉及的函数）。按 AGENTS.md 另开 `git worktree`，从 `refactor` 拉分支做。
- 进哪条线：`refactor`（`src/data_interface/…`）和发布线 r29（`src/runtime_exec/…`）目录不同、逻辑相同。现场跑的是发布线的话，要再挑一份到发布线。
- 风险：失败原因变长（最多 3 根，每根 200 字）。`failed_roots_summary` 的措辞已经被 `/health` 和面板在用，不引入新格式；新协议字段只有 4.2 和 4.4 方案 B 会加。

## 7. 需要你定的

1. 4.1 用「改文案」（推荐），还是「改 `failure_reason`」。
2. 4.2 失败记录加完整失败根清单：做还是不做。
3. 4.3 未定位时「保留文件头并加说明」（推荐），还是「不抓」。
4. 4.4 面板入口：方案 A（不动）还是方案 B（透传并隐藏按钮）。
5. 进哪条线：只进 `refactor`，还是同时挑到发布线；现场跑的是哪个版本。
6. 现场那 2 根的错因查出来之后，要不要接着分析它们的具体根因。
