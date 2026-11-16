# 部署监控面板架构改进：单服务推送进任务表、驱动搬到代理一侧、问题规则只算一次（开发计划）

- 日期：2026-11-16
- 状态：已批准，尚未实施。第 1 轮的四个问题，用户都选了推荐答案；第 2 轮用户整体点了批准，没有逐题作答，也没有批注，三个问题按文稿里写明的约定算作推荐答案。开工等用户另外发话。
- 需求原话：「审核现在的部署监控面板功能，使用 improve architecture 的技能。」之后：「更新安装最新的plannatator ，使用 plannatator 制定开发计划。」
- 我的理解：给 11-15 那次架构审核的发现定一份开发计划：做哪几项，按什么顺序，每一期改哪些文件，怎么验收，出了问题怎么退。这份文档只是计划，不含代码改动。
- 范围：`tools/deploy-dash/` 下的协议、代理、桌面面板、网页面板、测试脚本和文档，加上 CI 里编译无界面代理的那一条命令。`scripts/stack/` 只读，不在本计划里改。
- 代码基线：`refactor` @ `67d7ddce4`。文中的行号按这个基线逐条对过；每一期开工前按最新的 `refactor` 重对一遍。
- 核对方式：文件路径用 `sigmap verify-plan` 核对过；行号和函数名是对着代码逐条核对的（sigmap 的符号索引不全，认不出其中一部分函数名）。第 10 节讲的是另外两个工作树里的内容，是比对时读到的，不在这次核对之内。
- 评审记录：分两轮在 Plannotator 里审过，文稿和结果在仓库根的 `.context/plan/` 目录下（不进版本库）。定下的点汇总在第 9 节。

## 1. 要达成什么

1. 网页上的单服务推送（推一个服务的新程序、回滚）和别的任务互斥，有任务记录和日志。
2. 真正管服务的驱动放到它实际运行的地方，也就是代理 crate。面板和代理之间只剩线上协议这一道边界；适配层和两套要求同名同序的枚举去掉；面板进程里不再有直接管服务的代码。
3. 任务的开始、结束、拒绝和结果，按代理的任务号直接回来，不再靠提示文字和超时来猜。
4. 「现在有什么问题、总体是什么状态」的规则只有一份。网页、桌面单机页面、桌面多机列表显示同一个结果。

这四条来自 11-15 架构审核的七个候选：

| 编号 | 候选 | 在本计划里 |
|---|---|---|
| 01 | Stack 驱动搬到代理这一侧 | 第 2 期 |
| 02 | 问题规则只算一次 | 第 3 期 |
| 03 | 单服务推送并进任务那一套 | 第 1 期，只进任务表 |
| 04 | 任务的结果直接回来 | 第 2 期最后一步 |
| 05 | 灰度和自动监视收进升级模块 | 不做 |
| 06 | 和代理的连接状态只留一份 | 不做 |
| 07 | 网页面板的文件之间加真的边界 | 不做 |

## 2. 现状（只读核对）

| 环节 | 现在的样子 | 位置 |
|---|---|---|
| 单服务推送 | 处理函数直接跑推送和回滚，做完才应答。它不看任务表，任务表也看不见它。只有网页面板在用 | `tools/deploy-dash/deploy-agent/src/server.rs:2108`、`:2145`；`tools/deploy-dash/deploy-agent/src/svc_upgrade.rs:660`、`:802`；`tools/deploy-dash/web/build/g3-upgrade-exec.js:229`、`:267` |
| 任务的互斥 | 提交任务时拿提交锁，任务表里有任务在跑就回 409。整包升级登记成「代理自己跑的任务」，跑和收尾都在执行线程里 | `tools/deploy-dash/deploy-agent/src/server.rs:1517`、`:1612`、`:859`、`:1704`；`tools/deploy-dash/deploy-agent/src/jobs.rs:192`、`:278` |
| 驱动的位置 | 真正管服务的驱动（2126 行）放在面板 crate 里，但只在代理进程里跑：面板 exe 以代理身份起来时，和无界面代理里。面板进程自己只有加了 `--direct` 才直接用它 | `tools/deploy-dash/deploy-dash/src/data/stack.rs`；`tools/deploy-dash/deploy-dash/src/main.rs:376`、`:287` |
| 适配层 | 面板的事件和命令、代理的事件和命令，是两套要求「同名同序」的枚举；适配层（567 行）逐个字段抄 | `tools/deploy-dash/deploy-dash/src/agent_adapter.rs`；`tools/deploy-dash/deploy-agent/src/backend.rs` 文件头 |
| 无界面代理 | 为了用这个驱动，把面板的 12 个模块重新编一遍，整个文件关掉了「没用到的代码」告警 | `tools/deploy-dash/deploy-dash/src/headless_agent.rs:11`、`:13` 起 |
| 代理入口 | 三个：面板 exe 的代理身份（`--agent`）、无界面代理 `deploy-dash-agent`、开发用的 `deploy-agent-dev`。清理旧 exe、开日志、规范化根路径、升级密钥子命令这四个函数，在前两个入口里各写了一遍 | `tools/deploy-dash/deploy-dash/src/main.rs`；`tools/deploy-dash/deploy-dash/src/headless_agent.rs`；`tools/deploy-dash/deploy-agent/src/bin/deploy-agent-dev.rs` |
| 不经代理的退路 | 启动参数 `--direct`；不带代理的编译方式（`remote` 特性开关，14 个文件里 121 行条件编译标注） | `tools/deploy-dash/deploy-dash/src/main.rs:180`、`:262`、`:276`、`:723`；`tools/deploy-dash/deploy-dash/Cargo.toml:38` |
| 任务结果怎么认 | 驱动说「有个任务开始了」，就当它是刚才那条；警告按文字判断是不是拒单；自检报告、「正忙」的原因、预览这些结果，挂到「正在跑的或者刚结束的那个」任务上；等太久没开始就当丢了 | `tools/deploy-dash/deploy-agent/src/jobs.rs:320`、`:383`、`:577`、`:462`、`:468` |
| 任务种类 | 三份枚举，两处转换。桌面遇到不认识的种类，是不显示这条任务 | `tools/deploy-dash/deploy-dash-proto/src/common.rs:210`；`tools/deploy-dash/deploy-agent/src/backend.rs:137`；`tools/deploy-dash/deploy-dash/src/model.rs:376`；`tools/deploy-dash/deploy-dash/src/agent_adapter.rs:186`；`tools/deploy-dash/deploy-dash/src/data/remote.rs:1478`、`:1494`、`:1190` |
| 问题规则 | 写了三份：桌面单机页面（9 类）、桌面多机列表（至少少了房间模型一类）、网页 | `tools/deploy-dash/deploy-dash/src/state.rs:577`、`:612`；`tools/deploy-dash/deploy-dash/src/fleet_state.rs:417`；`tools/deploy-dash/web/build/c2-status.js:231`、`:314` |
| 房间门禁 | 生成模型前的同一段判断写了三份 | `tools/deploy-dash/deploy-dash-proto/src/status.rs:206`；`tools/deploy-dash/deploy-dash/src/model.rs:170`；`tools/deploy-dash/web/build/d-dbnums.js:62` |
| 两份模拟后端 | 面板一份（1053 行），代理一份（1133 行），同样的场景写了两遍。网页测试现在跑的是面板那份 | `tools/deploy-dash/deploy-dash/src/data/mock.rs`；`tools/deploy-dash/deploy-agent/src/mock.rs` |
| 没提交的改动 | 两个工作树里各有一批改动没有并入 `refactor`，其中一批改的正是后面几期要动、要搬的文件 | 见第 10 节 |

桌面单机页面那份规则的 9 类：服务异常、服务等待过久、后端降级、磁盘、内存、后端内存超线、房间模型、后端任务近 24 小时失败、自检不过。

## 3. 已知限制（影响取舍，先说清）

1. **那两批没提交的改动，只比过「内容在不在」。** 没有编译，没有跑测试，也没有审过改动本身；它们是做完了没提交，还是做到一半停下的，看不出来。所以第 0 期有多大，现在估不准。
2. **两份模拟后端的场景有多少出入，没有比过。** 网页测试现在跑的是面板那一份，2.3 之后换成代理那一份。
3. **代理记不记「服务从什么时候开始等」，没有找到。** 「服务等待过久」这一类规则要用它，3.1 先查清。
4. **真实模式没有自动测试能覆盖全。** 起停服务要真的起停，所以第 2 期的验收里有实机一项。
5. **网页上「正忙」的提示只读过代码，没跑过。** 第 1 期实际点一次确认。
6. **CI 上有一条用例本来就不过。** 11-15 那份计划记着：代理 crate 的 `token_file_acl_is_current_account_only`（`tools/deploy-dash/deploy-agent/src/token.rs:306`）在 CI 机器上本来就失败。它现在的状态这次没有重新核对；如果还不过，各期在 CI 上的结果要把这一条单独看。
7. **05、06、07 三个候选没有按新基线重新核对。** 以后要做，先重新核对。

## 4. 方案

| 期 | 做什么 | 先做完什么 | 改动面 |
|---|---|---|---|
| 0 | 把两个工作树里没提交的改动并进 `refactor` | — | 那两批自己的 38 个文件 |
| 1 | 单服务推送进任务表（候选 03） | 第 0 期 | 代理 2 个源文件，协议 1 个枚举，网页 1 张名称表 |
| 2 | 驱动搬到代理这一侧（候选 01），任务结果直接回来（候选 04） | 第 1 期 | 面板约 4,500 行搬走或删掉；两个正式的代理入口共用一份命令行处理 |
| 3 | 问题规则只算一次（候选 02） | 第 2 期 | 协议加规则和结果类型；代理、网页、桌面两处改成用它 |

### 4.0 第 0 期：把两个工作树里没提交的改动并进 `refactor`

两批改动的逐个文件清单见第 10 节。排在最前面的理由：

- 评审修复那一批改的正是后面要动、要搬的文件。第 1 期改单服务推送的处理函数；第 2 期要把驱动整个搬走，这批在驱动里加了 275 行。搬完家再并，等于对着搬过的文件手工重做一遍。
- 从注释看，里面有几条和安全有关：调试输出里遮住令牌和签名，单服务推送不往联接点里写，网页回跳地址的校验。
- 测试脚本那一批里的 `tools/deploy-dash/tests/run-all.ps1`，以后每一期的验收都用得上。

做法：

1. **先保住，不动工作树。** 在每个工作树里用 `git stash create` 生成一个快照提交（它不改工作树，也不改暂存区），再给快照起分支名。没进版本库的新文件 `tools/deploy-dash/tests/run-all.ps1` 不在快照里，另外拷一份。
2. **挪到 `refactor` 上。** 从 `refactor` 开新分支，把快照三方合并进来。先评审修复那一批（27 个文件，其中 6 个 `refactor` 在基点之后也改过，要人工对），再测试脚本那一批（10 个文件 `refactor` 都改过，改动小，逐个对）。
3. **编译，跑测试。** 跑 7.1 的门禁，再把并进来的整套测试脚本自己跑一遍。哪里编不过、哪条不过，先停下来报告。只让现有的改动编得过、测得过，不替它补做没做完的功能；缺什么列出来由用户定。
4. **并入 `refactor`。** 两个工作树和备份分支留着，清不清由用户定。

### 4.1 第 1 期：单服务推送进任务表（候选 03）

做完以后：

- 推送和回滚各登记成一个由代理自己跑的任务，新任务种类 `service_upgrade`、`service_rollback`。
- 有任务在跑时，推送回 409「正忙」；推送在跑时，别的任务也回 409。
- 输出进任务日志，任务列表里有记录。代理中途退出，重起后这条任务标成 `lost`；现在是什么都不留。
- 接口不变：`POST /v1/services/upgrade` 和 `/v1/services/rollback` 仍然做完才应答，应答内容不变。

怎么改：

- **协议**（`tools/deploy-dash/deploy-dash-proto/src/common.rs:210` 的 `JobKindName`）：加两个种类和它们的线上名字。不算起停类，也不算升级类：`is_upgrade` 只在提交任务的函数里用（`tools/deploy-dash/deploy-agent/src/server.rs:1583`、`:1613`），管的是 `POST /v1/jobs` 的签名检查。文档写明这两种任务只由推送接口产生，`POST /v1/jobs` 不收。
- **代理**（`tools/deploy-dash/deploy-agent/src/server.rs`）：两个处理函数照 `submit_job`（`:1517`）的做法：拿提交锁（`:1612`），有任务在跑就回 409（`busy`，`:859`），用 `create_local`（`tools/deploy-dash/deploy-agent/src/jobs.rs:192`）登记，跑，用 `finish_local`（`:278`）收尾，发布状态。输出用 `push_job_line`（`tools/deploy-dash/deploy-agent/src/server.rs:272`）写进任务日志。`plan`（`:1477`）和 `needs_confirm`（`:1463`）给新种类加分支：经 `POST /v1/jobs` 提交时拒绝。两个种类的中文名加在 `label_for`（`tools/deploy-dash/deploy-agent/src/jobs.rs:656`）。
- **网页**：任务种类的名称表（`tools/deploy-dash/web/build/c3-actions.js:289`）加两项，任务列表里显示「推送升级」「推送回滚」；重新拼出 `tools/deploy-dash/deploy-agent/src/dashboard.html`。
- **桌面**（`tools/deploy-dash/deploy-dash/src/data/remote.rs:1478`）：新种类明确写成不显示，和不认识的种类同样处理；到 2.5 再显示。

三个要点：

1. **收尾放在执行的线程里。** 照整包升级的做法（`tools/deploy-dash/deploy-agent/src/server.rs:1704`）：跑和收尾都在执行线程里做，处理函数只等结果来应答。这样浏览器中途断开，任务也会正常收尾，不会把任务表卡在「正忙」。执行线程异常退出时，任务记成失败。
2. **回滚没有可回的版本，先判再登记。** 现在这种情况回 409 `nothing_to_rollback`（用例在 `tools/deploy-dash/deploy-agent/tests/http_api.rs:942`）。先判，判过了再登记任务，免得留下一条空任务。
3. **桌面面板这一期不显示这两种任务。** 桌面的任务种类是另一份枚举，加一种要连着改代理里的镜像枚举和两处转换，而适配层正是第 2 期要删的。这一期桌面只做到：被互斥保护，收到「正忙」时提示读得懂。桌面本来也不发起单服务推送，只有网页在用。

这一期不做：停、换、起仍是 `tools/deploy-dash/deploy-agent/src/svc_upgrade.rs` 自己那一套。

### 4.2 第 2 期：驱动搬到代理这一侧（候选 01），任务结果直接回来（候选 04）

做完以后：

- 驱动在代理 crate 里，直接实现代理的后端接口；适配层没有了，「同名同序」的要求也没有了。
- 面板进程里没有直接管服务的代码。`--direct` 和不带代理的编译方式都删掉。
- 无界面代理挪到代理 crate，不再编面板的源文件，也不再依赖界面库。exe 的名字和输出位置不变，发布包脚本 `scripts/stack/New-StackRelease.ps1` 不用改。
- 两个正式入口（面板 exe 的代理身份、无界面代理）共用代理 crate 里的一份命令行处理；开发用的 `deploy-agent-dev` 不动。
- 任务的开始、结束、拒绝和结果，都带着代理的任务号回来，不再靠文字和时间猜。

分 6 步，每步单独提交，前一步过了门禁再做下一步：

| 步 | 做什么 | 行为变不变 |
|---|---|---|
| 2.1 | **删退路。** 删 `--direct`：参数、选驱动的函数里直接模式的分支、横幅上的提示、直接模式的互斥量处理。去掉 `remote` 特性开关：协议 crate 和代理 crate 变成面板的固定依赖，14 个文件里 121 行条件编译标注拿掉。安装文档里的应急入口改成命令行的 stack 脚本 | 只少了 `--direct` |
| 2.2 | **搬辅助代码。** JSON 解析（`tools/deploy-dash/deploy-dash/src/json.rs`，467 行，只有驱动、只看的 watch 驱动和 HTTP 客户端在用）整个搬到代理 crate。HTTP 客户端（`tools/deploy-dash/deploy-dash/src/http.rs`，388 行，驱动在用，面板连代理也在用）搬到代理 crate 并公开，面板改从代理 crate 引用；代理 crate 里已经有一个同名的 `tools/deploy-dash/deploy-agent/src/http.rs`（服务端那一半），搬过去的要另起名。系统调用（`tools/deploy-dash/deploy-dash/src/winsys.rs`，618 行，10 个文件在用）按用途拆开：进程、端口、磁盘、内存这些搬过去，窗口、控制台、单实例这些留在面板 | 不变 |
| 2.3 | **搬驱动，照搬。** 驱动和只看的 watch 驱动搬进代理 crate，包成代理后端接口的实现。适配层里换类型的函数、驱动用到的那部分面板类型和事件定义，先原样带一份过去，放在驱动模块内部。面板 exe 的代理身份改用它；带 `--mock` 的代理身份改用代理自己的模拟后端。删掉适配层 | 真实模式不变；代理用的模拟数据换成代理那一份 |
| 2.4 | **搬入口。** 无界面代理这个 bin 挪到代理 crate。代理的命令行处理（参数、子命令、日志、清理旧 exe）在代理 crate 里只留一份，两个正式入口都调它。`headless-agent`、`watch-driver` 两个特性开关跟着挪或去掉。CI 和测试脚本里的编译命令跟着改 | 不变 |
| 2.5 | **去掉中间那套类型。** 驱动直接产出代理的类型和事件；2.3 带过去的那份面板类型、事件定义和换类型函数删掉。顺带让桌面显示第 1 期新增的两种任务，这时只用改桌面一侧 | 不变；桌面多显示两种任务 |
| 2.6 | **任务结果直接回来（候选 04）。** 代理给驱动发命令时带上自己的任务号；开始、结束、拒绝、自检报告、「正忙」的原因、预览，这些事件都带着任务号回来。删掉「按文字认拒单」和「挂到正在跑或刚结束的那个」这两处猜测；「太久没开始」只留作兜底 | 拒单和结果归属更准；线上协议不变 |

2.3 到 2.5 之间，驱动用到的那部分类型有两份：面板一份，代理的驱动模块里一份。这是为了让 2.3 只搬不改、方便对着看；2.5 删掉代理里那一份。

面板自己那份模拟后端（`tools/deploy-dash/deploy-dash/src/data/mock.rs`）这次不动，留给界面的模拟模式和桌面自检（`tools/deploy-dash/deploy-dash/src/selftest.rs`）。

### 4.3 第 3 期：问题规则只算一次（候选 02）

做完以后：

- 规则只有一份，用 Rust 写，放在协议 crate 里。输入是一份不带界面类型的数据；输出是问题列表（严重程度、排序、文字、建议的操作）和总体状态。
- 代理用它算好，随状态和多机摘要一起发出。网页只管显示。
- 桌面优先用代理算好的。连着老代理（状态里没有这个字段），或者用面板自己的模拟数据时，在本地调同一份规则。
- 多机列表自动补上房间模型这一类。房间门禁收成协议里那一份。

分 5 步：

| 步 | 做什么 |
|---|---|
| 3.1 | **列清输入。** 规则除了快照，还用到带时间的量：服务等了多久、磁盘剩余空间的走势（多少分钟到红线）、近 24 小时的失败、最近一次自检。代理现在有历史数据和失败记录（`tools/deploy-dash/deploy-agent/src/state.rs:28`、`:162`）；它记不记「服务从什么时候开始等」，写计划时没有找到。这一步把每个输入在代理一侧从哪来定下来，缺的补上 |
| 3.2 | **写规则。** 协议 crate 新增规则模块和结果类型，只增不减。桌面单机页面那份的用例、网页那份的用例，都搬成它的单测。三份规则有出入的地方，以桌面单机页面那份为准，出入列成清单写在提交说明里 |
| 3.3 | **代理算，网页显示。** 代理把问题列表和总体状态放进状态和多机摘要。网页删掉自己那份规则，只留显示；房间门禁网页那份改用代理给的结论 |
| 3.4 | **桌面单机页面改用它。** 有代理给的就用，没有就在本地调同一份。桌面单机页面自己那份规则删掉；面板里的房间门禁改调协议里那份 |
| 3.5 | **桌面多机列表改用它。** 多机列表自己那份删掉 |

### 4.4 不在本计划里

- 候选 05、06、07。
- 单服务推送的停、换、起并到整包升级那一套。
- 两份模拟后端并成一份。要并的话，界面的模拟模式得改成在进程里起一个代理，桌面自检要跟着改；以后可以单独做。
- stack 脚本一侧的任何改动。

## 5. 改动清单

| 期 / 步 | 文件 | 改什么 |
|---|---|---|
| 0 | 第 10 节两张表里的 38 个文件 | 把工作树里的改动并进来 |
| 1 | `tools/deploy-dash/deploy-dash-proto/src/common.rs`、`tools/deploy-dash/deploy-dash-proto/tests/fixtures.rs` | 两个新任务种类和用例 |
| 1 | `tools/deploy-dash/deploy-dash-proto/PROTOCOL.md`（任务一节，`:225` 起）、`tools/deploy-dash/docs/UPGRADE-API.md` | 文档 |
| 1 | `tools/deploy-dash/deploy-agent/src/server.rs`、`tools/deploy-dash/deploy-agent/src/jobs.rs` | 推送和回滚登记成任务；新种类的名字和拒收分支 |
| 1 | `tools/deploy-dash/deploy-agent/tests/http_api.rs` | 新用例 |
| 1 | `tools/deploy-dash/web/build/c3-actions.js`、`tools/deploy-dash/deploy-agent/src/dashboard.html` | 任务种类名称表；重新拼出的网页 |
| 1 | `tools/deploy-dash/deploy-dash/src/data/remote.rs` | 新种类明确不显示 |
| 2.1 | `tools/deploy-dash/deploy-dash/src/main.rs`、`tools/deploy-dash/deploy-dash/Cargo.toml`、带 `remote` 开关标注的 14 个文件、`tools/deploy-dash/docs/INSTALL-remote.zh.md`（`:15`、`:18`） | 删退路 |
| 2.2 | `tools/deploy-dash/deploy-dash/src/json.rs`、`tools/deploy-dash/deploy-dash/src/http.rs`、`tools/deploy-dash/deploy-dash/src/winsys.rs` 和引用它们的地方 | 搬到代理 crate 或拆开 |
| 2.3 | `tools/deploy-dash/deploy-dash/src/data/stack.rs`、`tools/deploy-dash/deploy-dash/src/watch.rs`、`tools/deploy-dash/deploy-dash/src/agent_adapter.rs`、`tools/deploy-dash/deploy-dash/src/data/mod.rs`、`tools/deploy-dash/deploy-dash/src/main.rs`；代理 crate 新增驱动模块 | 搬驱动，删适配层 |
| 2.4 | `tools/deploy-dash/deploy-dash/src/headless_agent.rs`、`tools/deploy-dash/deploy-dash/src/main.rs`、`tools/deploy-dash/deploy-dash/Cargo.toml`、`tools/deploy-dash/deploy-agent/Cargo.toml` | 搬入口，命令行处理只留一份 |
| 2.4 | `.github/workflows/windows-tests.yml:653`、`tools/deploy-dash/tests/mock-root.ps1:90`、`tools/deploy-dash/tests/upgrade-e2e.ps1:27`、`tools/deploy-dash/Cargo.toml:4` | 编译命令和说明跟着改 |
| 2.5 | 代理 crate 的驱动模块、`tools/deploy-dash/deploy-agent/src/backend.rs`；`tools/deploy-dash/deploy-dash/src/model.rs`、`tools/deploy-dash/deploy-dash/src/data/remote.rs` | 去掉中间类型；桌面显示两种新任务 |
| 2.6 | `tools/deploy-dash/deploy-agent/src/backend.rs`、`tools/deploy-dash/deploy-agent/src/jobs.rs`、`tools/deploy-dash/deploy-agent/src/server.rs`、`tools/deploy-dash/deploy-agent/src/mock.rs`、驱动模块 | 事件带任务号；删掉两处猜测 |
| 3.1 | `tools/deploy-dash/deploy-agent/src/state.rs`、`tools/deploy-dash/deploy-agent/src/server.rs` | 补齐规则要的输入 |
| 3.2 | 协议 crate 新增规则模块；`tools/deploy-dash/deploy-dash-proto/PROTOCOL.md`、`tools/deploy-dash/deploy-dash-proto/tests/fixtures.rs` | 规则、结果类型、单测 |
| 3.3 | `tools/deploy-dash/deploy-agent/src/state.rs`、`tools/deploy-dash/deploy-agent/src/server.rs`；`tools/deploy-dash/web/build/c2-status.js`、`tools/deploy-dash/web/build/d-dbnums.js`、`tools/deploy-dash/deploy-agent/src/dashboard.html`；`tools/deploy-dash/tests/web-unit.js` | 代理算，网页显示 |
| 3.4 | `tools/deploy-dash/deploy-dash/src/state.rs`、`tools/deploy-dash/deploy-dash/src/model.rs`、`tools/deploy-dash/deploy-dash/src/data/remote.rs` | 桌面单机页面改用它 |
| 3.5 | `tools/deploy-dash/deploy-dash/src/fleet_state.rs`、`tools/deploy-dash/deploy-dash/src/ui/fleet.rs` | 桌面多机列表改用它 |

新增模块的文件名（代理 crate 里的驱动模块和 HTTP 客户端、协议 crate 里的规则模块）实施时定。

## 6. 实施顺序（每步单独提交）

每一期单独一个分支，在单独的工作树里做，不占用现在的 `refactor` 工作树；过了门禁并入 `refactor`，再开下一期。后一期依赖前一期。每一期从最新的 `refactor` 开分支，先把这一期提到的行号重对一遍。

1. **第 0 期**：保住两批改动；评审修复那一批并进新分支；测试脚本那一批并进来；编译、跑测试；并入 `refactor`。
2. **第 1 期**，三次提交：
   1. 协议加两个种类；代理和桌面里为了编得过必须跟着加的分支（中文名、经 `POST /v1/jobs` 拒收、桌面不显示）；协议的用例和文档。
   2. 推送和回滚登记成任务，连同新用例。
   3. 网页的名称表，重新拼出网页。
3. **第 2 期**：2.1 → 2.2 → 2.3 → 2.4 → 2.5 → 2.6，一步一个提交。
4. **第 3 期**：3.1 → 3.2 → 3.3 → 3.4 → 3.5，一步一个提交。

## 7. 验证

### 7.1 自动：每一步都跑的门禁（与 CI 相同）

CI 的 `deploy-dash-checks`（`.github/workflows/windows-tests.yml:597`）跑的就是这几条，从仓库根执行：

- `node --check tools/deploy-dash/tests/web-walk.js`
- `node tools/deploy-dash/web/build/build.js --check`
- `node tools/deploy-dash/tests/web-unit.js`
- `cargo check --locked --manifest-path tools/deploy-dash/Cargo.toml --workspace --all-targets`
- `cargo check --locked --manifest-path tools/deploy-dash/Cargo.toml -p deploy-dash --bin deploy-dash-agent --features headless-agent`（2.4 之后改成编代理 crate 里的那个）
- `cargo test --locked --manifest-path tools/deploy-dash/Cargo.toml --workspace`
- `tools/deploy-dash/tests/` 下每个 PowerShell 脚本过一遍语法检查
- `pwsh -NoProfile -File scripts/stack/tests/Run-StackTests.ps1`，再用 Windows PowerShell 5.1 跑一遍

本机跑 cargo 照旧经编译锁脚本 `output/ops/with-build-lock.ps1`。

动到升级和推送的步骤（第 0 期、第 1 期、2.3 到 2.6）加跑 `tools/deploy-dash/tests/upgrade-e2e.ps1`、`tools/deploy-dash/tests/upload-check.ps1`、`tools/deploy-dash/tests/webcheck.ps1`。第 0 期并入之后，这三个改由 `tools/deploy-dash/tests/run-all.ps1` 一条命令跑（它还带网页走查和桌面自检）。

### 7.2 各期的验收

**第 0 期。** 按第 10 节的两张表逐个文件核对，改动都在 `refactor` 里；门禁全过；整套测试脚本能跑完并写出汇总。

**第 1 期。**

- `tools/deploy-dash/deploy-agent/tests/http_api.rs` 新用例：
  - 有任务在跑时推送，回 409，文件没动；
  - 推送在跑时提交别的任务，回 409（测试里要让推送停在半路，给测试用的假 stack 加一个等待点）；
  - 推送成功后，任务列表里有一条 `service_upgrade`，状态、退出码对，任务日志的行数和应答里日志的行数一致；
  - 推送失败，任务记成失败并带原因；
  - 回滚没有可回的版本，回 409，不留任务；
  - 新种类经 `POST /v1/jobs` 提交，被拒。
- `tools/deploy-dash/deploy-agent/src/jobs.rs` 单测：推送任务在跑时代理重起，这条任务变成 `lost`。
- 现有的推送用例 `old_service_push_routes_need_upgrade_enabled`（`tools/deploy-dash/deploy-agent/tests/http_api.rs:854`）、`tools/deploy-dash/tests/upload-check.ps1`、`tools/deploy-dash/tests/webcheck.ps1` 不改就过。
- 第 0 期并进来的用例 `unfinished_journal_rejects_upgrade_rollback_and_service_push` 不改就过：有没收尾的升级日志时，推送和回滚照样被拒。
- 网页：正忙时的提示是读得懂的一句。读代码是这样（`tools/deploy-dash/web/build/g3-upgrade-exec.js:229` 这一段把接口返回的原因显示成「升级失败: …」），写计划时没跑过，这一期实际点一次确认。

**第 2 期。**

- 每一步：门禁全过。2.3 到 2.5，现有测试不改断言就过（补模拟数据的除外，见第 8 节风险 2）。
- 搜索核对：2.1 之后源码里没有 `--direct` 和 `remote` 特性开关；2.3 之后没有 `agent_adapter`；2.4 之后无界面代理的依赖里没有界面库（用 `cargo tree` 看）；2.5 之后 `tools/deploy-dash/deploy-agent/src/backend.rs` 文件头不再有「同名同序」的对照说明。
- 实机：照 `scripts/stack/stack.sandbox.example.toml` 另起一套沙箱栈，不碰在跑的服务、端口和进程。网页和桌面各走一遍启动、停止、单个服务起停、重启、初始化、自检、改工程配置；桌面连本机代理、连远程代理各一遍。2.3、2.5、2.6 各做完后走一遍。
- 2.6：任务表的单测改成按任务号的用例。新增两条：驱动拒单，任务记成 `rejected`，原因原样带回；自检报告挂到发起它的那个任务上。

**第 3 期。**

- 协议 crate 的规则单测覆盖 9 类，每类至少一条触发、一条不触发。
- 同一个模拟场景下四处一致：代理状态里的问题列表、网页显示的、桌面单机页面显示的、多机列表显示的。网页走查加断言；桌面用单测对列表。
- 多机列表在「房间模型未通过」的场景下显示这一条。
- 桌面连老代理时照样有问题列表：单测喂一份没有这个字段的状态。
- 搜索核对：网页源码里没有按服务状态拼问题文字的代码；桌面单机页面和多机列表的状态文件里没有规则本体。

## 8. 风险与回退

风险：

1. **第 0 期可能比看上去大。** 那两批改动如果是做到一半停下的，编译和测试时会暴露出来。应对：先停下来报告，不替它补做。
2. **两份模拟数据对不上。** 网页测试（`tools/deploy-dash/tests/webcheck.ps1`、`tools/deploy-dash/tests/mock-root.ps1`）现在跑的是面板那份模拟数据，2.3 之后换成代理那份。两份场景有出入的地方会在网页测试里暴露，按用例把代理那份补齐。
3. **进程自己的日志进代理日志这条线。** 现在经适配层接过去（`tools/deploy-dash/deploy-dash/src/agent_adapter.rs:30` 和 `tools/deploy-dash/deploy-dash/src/ui_layer.rs`）。适配层删掉后要在代理 crate 里接上，不然代理日志里少了这一路。
4. **搬家期间别的分支改驱动。** 2.3 是纯搬家，挑没有别的分支在改 `tools/deploy-dash/deploy-dash/src/data/stack.rs` 的时候做，提交里不夹带逻辑改动。
5. **规则的输入在代理一侧不全。** 「服务等了多久」代理现在可能没有记，3.1 先查清再动手。

回退：

- **第 0 期**：并入 `refactor` 之前随时可以停；两个工作树原样不动。
- **第 1 期**：整期回退。协议只多了两个任务种类；网页面板内嵌在代理里，永远和代理同版本；老的桌面面板连新代理时看不见这两种任务（不认识的种类它不显示），它自己提交任务时会收到「正忙」和原因。
- **第 2 期**：每一步一个提交，哪一步出问题退哪一步。2.1 退回来就是恢复 `--direct`；2.3 是纯搬家，退回来不丢逻辑。
- **第 3 期**：3.3、3.4、3.5 各自独立，可以单独退。协议只多了字段，老面板不受影响。

## 9. 评审里定下的点

用户在两轮评审里定的。第 1 轮的四题是逐题选的；第 2 轮是整体批准，三题按推荐答案算：

| 轮 | 问题 | 结论 |
|---|---|---|
| 1 | 做哪几项 | 03、01（连同 04）、02。05、06、07 不做 |
| 1 | 单服务推送做到哪一步 | 只进任务表。停、换、起仍是它自己那一套 |
| 1 | 「不经代理」的退路 | `--direct` 和不带代理的编译方式都删掉。代理起不来时，用命令行的 `scripts/stack/stack.ps1` 救急 |
| 1 | 两个工作树里没提交的改动 | 先逐个文件比对再定（比对结果见第 10 节） |
| 2 | 评审修复那一批 | 排成第 0 期，先并进 `refactor` |
| 2 | 测试脚本那一批 | 一起并进来 |
| 2 | 两份模拟后端 | 这次不并。面板那份留给界面的模拟模式和桌面自检 |

写计划时定、评审时没有异议的：

1. **顺序。** 先做 03 的「进任务表」（独立、最小，堵的是现在就有的口子），再做 01 连同 04，最后做 02。02 放在 01 后面，是因为 01 做完以后桌面拿到的全是代理发来的数据，面板也要到那时才固定依赖协议 crate。
2. **协议只增不减。** 沿用现行约定。
3. **新任务种类的线上名字**：`service_upgrade`、`service_rollback`。名字发出去就不好改。
4. **stack 脚本一侧不改。** 它的 `__lib` 入口有契约测试（`scripts/stack/tests/lib-contract.tests.ps1`），搬驱动时内嵌的 PowerShell 原样跟着走。
5. **只看的 watch 驱动跟着一起搬**（`tools/deploy-dash/deploy-dash/src/watch.rs`，566 行，由 `tools/deploy-dash/deploy-dash/Cargo.toml:42` 的 `watch-driver` 开关控制，缺省不编），仍然缺省不编。
6. **开发用的 `deploy-agent-dev` 不动。**
7. **问题的文字由代理给**（中文），同时带一个稳定的代码，测试按代码断言。
8. **连接状态不进问题规则。** 连不上、还在加载这些，留在各个客户端；那是候选 06。
9. **每一期单独一个分支，在单独的工作树里做。** 不放长分支。

## 10. 附：两个工作树里没提交的改动（第 0 期的清单）

只读比对的结论：两批改动都没有并入 `refactor`。比的是「内容在不在」：对每个改过的文件，取它相对自己分支新增的行（去掉空行和只有括号的行），到 `refactor` 的同名文件里逐行找；再抽 10 个只在这批改动里出现的函数名，到 `refactor` 里找；最后和 138 个本地分支比，看哪里有同样的内容。比对是在 `refactor` @ `14b526a73` 上做的。

### 10.1 评审修复那一批

工作树 `D:/work/plant-code/old/gen-model-dd-fix`，分支 `deploy-dash/review-fixes`，基点 `51d638358`，比对时落后 `refactor` 45 个提交，最后改于 11-15 04:04。

- 27 个文件，合计新增 2,500 行。其中 323 行（13%）能在 `refactor` 的同名文件里找到，多是碰巧相同的短行。
- 抽的 10 个函数名，`refactor` 里一个都没有。它删掉的 305 行，`refactor` 里全都还在。
- 19 个文件的现状，在备份分支 `wip/raw-worktree-backup-20261115` 里有一模一样的一份；另外 8 个在备份之后又改过，后改的部分只在工作树里。

「备份」一列：「同」是和备份分支里的一模一样；「又改过」括号里是（备份里独有的行数 / 工作树里独有的行数）。带 ★ 的，`refactor` 在基点之后也改过，并的时候要人工对。

| 文件 | 新增行 | `refactor` 里已有 | 备份 | 改的是什么（据新增的注释和函数名） |
|---|---|---|---|---|
| `tools/deploy-dash/deploy-agent/src/bin/deploy-agent-dev.rs` | 28 | 1 | 同 | `--self-test` 只能单独用 |
| ★ `tools/deploy-dash/deploy-agent/src/dashboard.html` | 6 | 0 | 同 | 拼出来的网页，跟着网页源码变 |
| `tools/deploy-dash/deploy-agent/src/http.rs` | 42 | 0 | 同 | 请求的调试输出里遮住令牌和签名（`header_is_secret`） |
| `tools/deploy-dash/deploy-agent/src/lib.rs` | 20 | 0 | 同 | `--self-test`（`run_self_test`） |
| ★ `tools/deploy-dash/deploy-agent/src/server.rs` | 64 | 9 | 同 | 删旧 exe 之前再确认交接成功；内嵌页面给自检用 |
| `tools/deploy-dash/deploy-agent/src/svc_upgrade.rs` | 95 | 34 | 同 | 单服务推送：不往联接点里写，备份不跟随联接点，服务起来了才把备份标成用过 |
| `tools/deploy-dash/deploy-agent/src/upgrade_apply.rs` | 67 | 13 | 同 | 同一条报告编号盖掉历史里的旧记录；认出没收尾的升级日志（`recovery_pending`） |
| `tools/deploy-dash/deploy-agent/src/upgrade_http.rs` | 183 | 15 | 同 | 代理交接的结果落盘（`judge_handover` 等 14 个函数） |
| `tools/deploy-dash/deploy-agent/src/upgrade_key.rs` | 26 | 3 | 同 | 调试输出不打印密钥、随机数和签名 |
| `tools/deploy-dash/deploy-agent/tests/upgrade_api.rs` | 85 | 26 | 同 | 两个新用例：包任务不再自己换代理；有没收尾的升级日志时，升级、回滚、单服务推送都拒绝 |
| `tools/deploy-dash/deploy-dash-proto/PROTOCOL.md` | 2 | 0 | 同 | 文档 |
| `tools/deploy-dash/deploy-dash-proto/src/upgrade.rs` | 17 | 0 | 同 | 调试输出不打印一次性随机数 |
| `tools/deploy-dash/deploy-dash/Cargo.toml` | 0 | — | 又改过（1 / 0） | 只删了 1 行 |
| ★ `tools/deploy-dash/deploy-dash/src/app.rs` | 49 | 11 | 同 | 关窗口的判断（`should_close_window_local_only`） |
| `tools/deploy-dash/deploy-dash/src/client_store.rs` | 102 | 8 | 又改过（0 / 2） | 监视状态存盘（`load_watch_state`、`save_watch_state`） |
| ★ `tools/deploy-dash/deploy-dash/src/data/remote.rs` | 32 | 5 | 又改过（19 / 2） | 本机代理端点的调试输出不打印令牌 |
| ★ `tools/deploy-dash/deploy-dash/src/data/stack.rs` | 275 | 25 | 又改过（6 / 6） | 改 stack 的配置文件时只动 `[project]` 一节的几个键，保留注释和别的行（`validate_project_code` 等 9 个函数） |
| `tools/deploy-dash/deploy-dash/src/data/upgrade.rs` | 990 | 118 | 又改过（57 / 50） | 上传的重试上限和退避（37 个新函数） |
| `tools/deploy-dash/deploy-dash/src/fleet_state.rs` | 11 | 6 | 同 | 小改 |
| `tools/deploy-dash/deploy-dash/src/headless_agent.rs` | 29 | 3 | 又改过（28 / 12） | `--self-test` |
| `tools/deploy-dash/deploy-dash/src/main.rs` | 42 | 1 | 又改过（41 / 10） | `--self-test` 只能单独用 |
| `tools/deploy-dash/deploy-dash/src/ui/upgrade.rs` | 173 | 21 | 同 | 删、改服务器时清掉它的预览、勾选、缓存和退避（`purge_server`） |
| `tools/deploy-dash/deploy-dash/src/upgrade_cli.rs` | 95 | 15 | 又改过（1 / 1） | `--all` 下缺升级密钥时的处理 |
| `tools/deploy-dash/docs/UPGRADE-DESIGN.md` | 3 | 0 | 同 | 文档 |
| `tools/deploy-dash/tests/upgrade-e2e.ps1` | 51 | 9 | 同 | 新场景 `agent-self`、`suite` |
| ★ `tools/deploy-dash/tests/web-unit.js` | 7 | 0 | 同 | 回跳地址校验的用例 |
| `tools/deploy-dash/web/build/c1-core.js` | 6 | 0 | 同 | 回跳地址校验：带用户名口令的地址不收，相对路径解析后必须还在本页这个源上 |

### 10.2 测试脚本那一批

工作树 `D:/work/plant-code/old/gen-model-deploy-dash`，分支 `deploy-dash/p0b`，基点 `6e5b274fb`，比对时落后 `refactor` 84 个提交，最后改于 11-13 22:37。内容是让整套测试能用一条命令跑、用退出码判成败。它不在任何提交里，备份分支和别的分支里也没有，只在工作树里。改过的 10 个文件，`refactor` 在基点之后全都改过；这批的改动都小，并的时候逐个对。

| 文件 | 增 / 删 | 改的是什么 |
|---|---|---|
| `tools/deploy-dash/deploy-dash/src/selftest.rs` | +137 / −5 | 桌面自检边跑边写一份报告；退出码分三种：全过 0，有不符或截图没截成 1，没跑完 3 |
| `tools/deploy-dash/deploy-dash/src/app.rs` | +9 / −13 | 把报告接上：开始、每一行、收尾；有人中途关窗时记下原因 |
| `tools/deploy-dash/deploy-dash/src/main.rs` | +14 / −1 | panic 的信息记进日志和报告 |
| `tools/deploy-dash/docs/DASHBOARD-DESIGN.md` | +2 / −0 | 上面这些的说明 |
| `tools/deploy-dash/tests/upgrade-e2e.ps1` | +2 / −1 | 核对有不符时以 1 退出 |
| `tools/deploy-dash/tests/upload-check.ps1` | +1 / −0 | 同上 |
| `tools/deploy-dash/tests/webcheck.ps1` | +1 / −0 | 同上 |
| `tools/deploy-dash/tests/webcheck-running.ps1` | +1 / −0 | 一行，没细看 |
| `tools/deploy-dash/tests/web-walk.js` | +3 / −2 | 单步出错不中断，走完后有不符就以 1 退出 |
| `tools/deploy-dash/tests/walk2.json` | +3 / −3 | 升级、回滚前后核对服务器上的版本 |
| `tools/deploy-dash/tests/run-all.ps1`（新文件，197 行） | — | 一条命令跑完整套：cargo test、编两个 exe、端到端两个场景、网页接口检查、网页走查、三种桌面自检，最后写一份汇总 |
