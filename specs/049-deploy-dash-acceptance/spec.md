# Spec 049：部署面板全功能自动化验收规格与验收清单

**Input**：gen-model #173（deploy-dash：部署监控面板全功能自动化验收规格与验收清单，ready-for-agent）。
**状态**：已落地——规格、机器可读矩阵、单一总控入口和它自己的检查都在本分支；基线里还没有自动用例的项如实登记为缺口（见第 6 节），不算通过。

## 1. 要解决什么

面板的验证分散在协议夹具、代理集成测试、网页纯函数单测、mock 代理接口脚本、升级端到端脚本、无头浏览器走查和桌面自检里。以前跑一遍要手工备沙箱、起停 mock 代理、管浏览器调试端口、逐个看退出码，漏一步就放过回归。另外，已批准但没合入的「架构收敛」和「外部数据库」两组能力，混进门禁会常红，不记又会在落地时没有验收靶标。

本规格给出：

1. 一份对齐当前已落地能力的验收清单（`AC-01` ～ `AC-11`）和一份分期扩展清单（`AC-EXT-01` ～ `AC-EXT-02`）；
2. 一个单一总控入口 `tools/deploy-dash/tests/acceptance.ps1`：在沙箱目录和高位端口上按顺序跑完全部子套件，输出 `acceptance-summary.json` / `acceptance-summary.md`，用一个退出码说成败；
3. 基线轨与扩展轨分开：扩展项以 `staged` 登记，永远不进门禁，直到对应分期合入时显式转成 `baseline`。

## 2. 文件

| 文件 | 作用 |
| --- | --- |
| `tools/deploy-dash/tests/acceptance-matrix.json` | 机器可读矩阵：子套件（id、接缝、在哪些模式跑）与每个验收编号（stage、接缝、挂哪些子套件、覆盖程度、缺口）。**清单的唯一来源** |
| `tools/deploy-dash/tests/acceptance.ps1` | 总控入口：排计划、备沙箱、探端口、起停进程、跑子套件、写报告、给退出码 |
| `tools/deploy-dash/tests/acceptance-lib.ps1` | 纯逻辑：矩阵校验、按模式排计划、汇总、Markdown、退出码 |
| `tools/deploy-dash/tests/acceptance-selftest.ps1` | 总控自己的检查：汇总与门禁规则、仓库矩阵校验、矩阵与本文第 5 节清单编号一一对应。CI `deploy-dash-checks` 里跑 |

改矩阵要同步改第 5 节的表；`acceptance-selftest.ps1` 会核对两边的编号，谁多谁少都失败。

## 3. 总控入口怎么用

```powershell
# 快速门禁：和 CI deploy-dash-checks 同一层（不起进程、不要浏览器）
pwsh -NoProfile -File tools\deploy-dash\tests\acceptance.ps1 -Mode fast

# 全量：再编出三个 exe，跑 mock 代理接口、上传验签、升级端到端、无头浏览器走查、桌面三种自检
pwsh -NoProfile -File tools\deploy-dash\tests\acceptance.ps1 -Mode full `
    -BuildLock D:\work\plant-code\old\gen-model\output\ops\with-build-lock.ps1

# 只跑点名的子套件（调试用）；已经编好 exe 时跳过编译
pwsh -NoProfile -File tools\deploy-dash\tests\acceptance.ps1 -Mode full -Only web-walk -SkipBuild
```

| 参数 | 说明 |
| --- | --- |
| `-Mode fast\|full\|real-sandbox` | 缺省 `full`。模式逐级包含：`fast` ⊂ `full` ⊂ `real-sandbox` |
| `-OutDir` | 报告、日志、截图和沙箱的根，缺省 `tools/deploy-dash/target/acceptance/<时刻>`（`target` 不进库） |
| `-BuildLock` | 编译锁脚本 `with-build-lock.ps1` 的路径。给了就经它跑 cargo（本机必须这样）；不给就直接跑 cargo（CI） |
| `-Jobs` | 经编译锁时的并行度，缺省 2 |
| `-SkipBuild` | 不编 exe，用 `tools/deploy-dash/target/debug` 里现有的；缺 exe 时进程级子套件记 `blocked` |
| `-Only` | 只跑这些子套件 id（逗号分隔），顺序仍照矩阵 |
| `-StrictCoverage` | 基线里没有自动用例的项（`uncovered`）也算失败 |
| `-BrowserExe` | 无头浏览器路径；缺省自动找 Edge，再找 Chrome |
| `-RealWorkDir` | `real-sandbox` 用的、带真实工程数据的桌面工作目录；不给时 `real-sandbox` 子套件记 `blocked` |

退出码：`0` 计划内子套件全过、基线没有失败项；`1` 有失败、前置条件缺失或没跑完；`2` 参数或矩阵本身有错。

## 4. 规则

### 4.1 三道接缝

- **A 代理 HTTP 协议与升级 CLI**：协议夹具、代理集成测试、mock 代理接口脚本、上传验签、升级端到端、stack 脚本契约。
- **B 内嵌网页控制台**：拼装一致性、网页纯函数单测、无头浏览器走查。
- **C 桌面面板自检**：`--selftest`、`--selftest-via-agent`、`--selftest-fleet`，以及可选的 `--real --selftest`。

只断言外部看得见的东西：状态码、响应头、JSON 字段、磁盘上的文件与哈希、CLI 输出与退出码、页面 DOM 与零未捕获异常、桌面派生状态与截图。不断言私有结构和调用次数。

### 4.2 子套件与模式

| 子套件 | 接缝 | fast | full | real-sandbox |
| --- | --- | --- | --- | --- |
| `web-build-check` | B | ✓ | ✓ | ✓ |
| `web-unit` | B | ✓ | ✓ | ✓ |
| `ps-syntax` | A | ✓ | ✓ | ✓ |
| `acceptance-selftest` | A | ✓ | ✓ | ✓ |
| `stack-tests` | A | ✓ | ✓ | ✓ |
| `cargo-test` | A | ✓ | ✓ | ✓ |
| `cargo-build` | A |  | ✓ | ✓ |
| `mock-webcheck` | A |  | ✓ | ✓ |
| `mock-upload` | A |  | ✓ | ✓ |
| `upgrade-e2e` | A |  | ✓ | ✓ |
| `web-walk` | B |  | ✓ | ✓ |
| `desktop-selftest` | C |  | ✓ | ✓ |
| `desktop-selftest-agent` | C |  | ✓ | ✓ |
| `desktop-selftest-fleet` | C |  | ✓ | ✓ |
| `real-sandbox` | C |  |  | ✓ |

一个子套件失败不打断后面的：全部跑完再汇总，一次暴露所有问题。依赖编译产物的子套件在 `cargo-build` 失败或缺 exe 时记 `blocked`（照失败算），不静默跳过。

### 4.3 每项结论与门禁

| 结论 | 含义 | 挡不挡门禁 |
| --- | --- | --- |
| `passed` | 它挂的、本模式要跑的子套件全部通过 | — |
| `failed` | 它挂的、本模式要跑的子套件有一个没过（含 `blocked`、没跑完） | 挡 |
| `not_in_mode` | 它挂的子套件本模式一个都不跑 | 不挡 |
| `uncovered` | 基线项还没有自动用例 | 缺省不挡，`-StrictCoverage` 时挡 |
| `staged` | 分期扩展项，只登记 | 永远不挡 |

另外：计划内任何子套件没过都挡，不管它挂的是不是扩展项——跑了就得过。

### 4.4 扩展项转必绿

对应分期合入时，在同一个提交里：给扩展项挂上新的子套件、把 `stage` 改成 `baseline`、写 `enabled_by`（哪一次合入让它转必绿），并把第 5.2 节那一行挪到 5.1 节或注明已转。矩阵校验会拒绝没写 `enabled_by` 的转正；基线编号（`AC-0x`、`AC-1x`）也不能改回 `staged`。

### 4.5 沙箱、端口与清理

- 全部产物落在 `-OutDir`（缺省在 `tools/deploy-dash/target/` 下），每轮一个新目录；不写仓库跟踪的文件。
- 只用 `18600..18699` 的高位端口：mock 代理 18691、无头浏览器调试端口 18695、升级端到端 18681–18682、桌面多机自检固定的 18601/18602/18609。开跑前逐个探测，被占就把用到它的子套件记 `blocked` 并写明端口，**不杀任何不是自己起的进程**，不碰 8009 / 8022 / 9098 / 3100 / 8600 上的真实服务。
- 自己起的代理、浏览器、桌面自检进程都放进一个 Windows Job Object（关闭句柄即杀整棵进程树），`finally` 里先按 PID 收、再关 Job，超时或异常也能收干净。
- 无头浏览器固定带独立 `--user-data-dir`、`--no-first-run`、`--disable-sync`、`--disable-extensions`，不受宿主浏览器插件和登录态影响。
- 本机 cargo 一律经编译锁 `output\ops\with-build-lock.ps1`（`-BuildLock`），在仓库目录树之外起、用 stable 工具链。

### 4.6 报告

`acceptance-summary.json` 的顶层字段：`suite`、`mode`、`only`、`strict_coverage`、`started_at`、`elapsed_secs`、`overall`（`passed`/`failed`）、`counts`（`passed`、`failed`、`uncovered`、`not_in_mode`、`staged_extension`、`suites_failed`）、`seams`（每道接缝的 `ok`、子套件、基线项通过/失败数）、`suites`（每个子套件的结果、退出码、用时、日志路径）、`items`（每个验收编号的结论、挂的子套件、本模式没跑的子套件、覆盖程度、缺口）、`failures`。`acceptance-summary.md` 是同一份内容给人看的版本。

## 5. 验收清单

票面表格本身是基线 57 行、扩展 8 行（票里说的 68 / 12 是按行内子断言数的口径）；这里一行对一个编号，详细的激励与期望照 #173 票面。`覆盖` 一栏：`full` 挂的子套件里有对应断言；`partial` 有一部分，缺的写在缺口里；`none` 还没有自动用例。

### 5.1 必过基线（AC-01 ～ AC-11）

| 编号 | 验收项 | 接缝 | 子套件 | 覆盖 | 缺口 |
| --- | --- | --- | --- | --- | --- |
| AC-01.1 | 一键面板启动器自动选端口与带令牌拉起 | A | `cargo-test` `web-unit` | partial | 端口顺延与 #token= 拼装只有单测；还没有在沙箱里拉起启动器、拦截打开浏览器的进程级用例 |
| AC-01.2 | 一键启动器前置清理残留进程 | A |  | none | 没有自动用例：需要在沙箱端口放受控假残留进程，再断言只清受管进程 |
| AC-01.3 | 代理单实例互斥与保护端口拦截 | A | `cargo-test` | partial | 保护端口、端口 0 的拒绝有单测；同根第二个代理进程退出码 2 没有进程级断言 |
| AC-01.4 | 令牌生成、ACL 权限与热轮换 | A | `cargo-test` `mock-webcheck` | partial | 令牌格式、ACL、轮换由 token.rs 单测与 http_api 覆盖；icacls 外部核对没有自动用例 |
| AC-01.5 | 升级密钥全生命周期子命令 | A | `upgrade-e2e` | full |  |
| AC-01.6 | 防火墙与登录自启子命令预览保护及网段护栏 | A | `cargo-test` | full |  |
| AC-01.7 | 桌面面板本机自动附着与静默连接 | C | `desktop-selftest-agent` `cargo-test` | partial | 关窗后代理与业务服务保留只有单测，没有进程级断言 |
| AC-02.1 | 协议夹具双向往返与前向兼容容错 | A | `cargo-test` | full |  |
| AC-02.2 | 探活免鉴权与协议版本不兼容识别 | A,B,C | `cargo-test` `web-unit` `desktop-selftest-fleet` | full |  |
| AC-02.3 | Bearer 鉴权拦截与 401 洪泛限流 | A | `cargo-test` | full |  |
| AC-02.4 | 免令牌模式读写隔离与禁 CORS | A | `cargo-test` | full |  |
| AC-02.5 | 令牌模式 CORS 白名单与预检 | A | `cargo-test` `mock-webcheck` | full |  |
| AC-02.6 | 请求体大小、禁止分块与畸形头护栏 | A | `cargo-test` `mock-upload` | partial | 413 有进程级断言；411 分块与重复 Content-Length 只在 http.rs 单测里 |
| AC-02.7 | 安全审计日志记录、轮转与零明文秘密 | A | `cargo-test` | partial | 审计记录与 10 MB 轮转有集成测试；跑完后全目录扫描零明文令牌/密钥还没有自动用例 |
| AC-03.1 | 刚启动未就绪保护与长轮询实时唤醒 | A | `cargo-test` | full |  |
| AC-03.2 | 轻量摘要字段完备性 | A | `cargo-test` | full |  |
| AC-03.3 | 全状态机流转与顶栏首屏三问已知答案 | B,C | `desktop-selftest` `web-unit` `web-walk` | full |  |
| AC-03.4 | 四磁贴数值同源与磁盘红线预测 | B,C | `desktop-selftest` `web-unit` | full |  |
| AC-03.5 | 代理断连计时定格与恢复重连 | B,C | `desktop-selftest-agent` `web-unit` | partial | 桌面经代理自检覆盖断连定格与恢复；网页端只有纯函数单测，没有走查里真杀代理的场景 |
| AC-04.1 | 一键启动依赖顺序与进度推算 | A,B,C | `cargo-test` `mock-webcheck` `desktop-selftest` | full |  |
| AC-04.2 | 全部停止确认门禁与后端正忙强制停止 | A,B,C | `cargo-test` `web-walk` `desktop-selftest` | full |  |
| AC-04.3 | 单服务启停、依赖保护与按健康态确认 | A,B | `cargo-test` `mock-webcheck` `web-unit` | full |  |
| AC-04.4 | 快照业务 URL 主机名重写规则 | A | `cargo-test` | full |  |
| AC-04.5 | plant-ui / 后端界面 / plant3d-web 状态联动 | B,C | `web-walk` `web-unit` `cargo-test` | full |  |
| AC-04.6 | 单击启动 rs-server 自动打开 plant-ui | A,B | `web-unit` `cargo-test` | partial | 网页等待页与桌面打开状态机只有单测；走查里没有点「启动 rs-server」后跟到跳转的场景 |
| AC-05.1 | 日志增量游标、容量淘汰重置与重启识别 | A | `cargo-test` | full |  |
| AC-05.2 | 文件尾增量追踪、编码回退与 ANSI 剥离 | A | `cargo-test` | full |  |
| AC-05.3 | 日志与任务输出敏感词强制脱敏 | A | `cargo-test` | full |  |
| AC-05.4 | 前端日志多源切换、级别过滤、搜索高亮与联动 | B,C | `web-unit` `cargo-test` | partial | 级别识别、高亮、跟随暂停由网页与桌面单测覆盖；走查里没有逐个切 8 个来源 |
| AC-06.1 | 增量同步队列暂停与恢复开关 | A,B,C | `cargo-test` `web-unit` `desktop-selftest` | full |  |
| AC-06.2 | 设计库列表加载、搜索筛选与 200 库上限护栏 | A,B | `cargo-test` `web-unit` | full |  |
| AC-06.3 | 房间参照模型门禁拦截与缺口显式放行 | A,B | `cargo-test` `web-unit` | full |  |
| AC-06.4 | 重新初始化房间模型任务闭环 | A,B | `cargo-test` `web-unit` | full |  |
| AC-07.1 | 自检任务与字段级问题回填 | A,C | `cargo-test` `desktop-selftest` | full |  |
| AC-07.2 | 设置页五分组导航与服务行菜单「设置…」精准跳转 | B | `web-unit` | partial | 分组定位纯函数有单测；走查里没有从服务菜单点「设置…」后核对滚动、高亮、聚焦 |
| AC-07.3 | 远程数据库连接配置与密码留空保留 | A,B | `cargo-test` `web-unit` | full |  |
| AC-07.4 | 配置漂移与护栏线可视化 | B | `web-unit` `cargo-test` | full |  |
| AC-07.5 | 表单与接口防注入校验及端口冲突拦截 | A,B | `cargo-test` `web-unit` | full |  |
| AC-07.6 | 运行中「只保存」拦截与「保存并重新部署」全链路 | A,B | `cargo-test` `web-unit` | full |  |
| AC-07.7 | 创建站点弹窗、远程连接预读与路径安全探测 | A,B,C | `cargo-test` `web-unit` `web-walk` `mock-webcheck` | full |  |
| AC-08.1 | 全局单任务互斥与拒单通知去重 | A | `cargo-test` | full |  |
| AC-08.2 | 任务落盘、重启后 lost 标记与历史读取 | A,B | `cargo-test` `web-unit` | full |  |
| AC-08.3 | 任务取消的安全阶段限制 | A | `cargo-test` | full |  |
| AC-09.1 | 只读版本扫描与本地包/服务端路径对比 | A,B | `cargo-test` `mock-upload` `web-walk` | full |  |
| AC-09.2 | svc_push HMAC-SHA256 路由参数绑定验签 | A | `cargo-test` `mock-upload` | full |  |
| AC-09.3 | 免升级密钥缺省模式直推与 require_key 强制门禁 | A,B | `cargo-test` `upgrade-e2e` `web-unit` | full |  |
| AC-09.4 | 单服务多块上传、暂存清理、应用升级与回滚闭环 | A,B | `mock-upload` `web-walk` `cargo-test` | full |  |
| AC-10.1 | 来源包加载校验与留空默认扫描本机运行根 | A | `cargo-test` `upgrade-e2e` | full |  |
| AC-10.2 | 清单安全护栏、渠道策略与本机修改冲突保护 | A | `cargo-test` | full |  |
| AC-10.3 | 8 MiB 分块去重传输、断点续传与损坏重传 | A | `cargo-test` | full |  |
| AC-10.4 | 多机正常升级、NothingToDo 续推与首台失败熔断自动换回 | A | `upgrade-e2e` | partial | ①②③ 三个场景进程级覆盖；④ 只改 www/ 不停服只有 upgrade_api 单测 |
| AC-10.5 | 升级各阶段失败处置 | A | `cargo-test` | full |  |
| AC-10.6 | 代理崩溃重启自愈、整包回滚与二次回滚保护 | A | `cargo-test` `upgrade-e2e` | full |  |
| AC-10.7 | 代理平滑自更新与历史合并 | A | `cargo-test` | full |  |
| AC-11.1 | 多服务器添加、四种连接探测区分与 DPAPI 加密存档 | C | `desktop-selftest-fleet` `cargo-test` | full |  |
| AC-11.2 | 前后台分级轮询、汇总条最差节点点名与 100ms 极速切换 | B,C | `desktop-selftest-fleet` `web-unit` | full |  |
| AC-11.3 | 快捷键、深浅色主题与多分辨率/移动端布局自适应 | B,C | `desktop-selftest-fleet` `web-walk` | full |  |

### 5.2 分期扩展（AC-EXT，staged，不挡门禁）

| 编号 | 验收项 | 接缝 | 子套件 | 覆盖 | 转必绿的条件 |
| --- | --- | --- | --- | --- | --- |
| AC-EXT-01.1 | 单服务推送与回滚纳入统一任务表互斥 | A,B |  | none | 架构收敛分期合入后补用例并转 baseline（写 enabled_by） |
| AC-EXT-01.2 | 无界面代理零 GUI 库依赖与移除 --direct | A |  | none | 架构收敛分期合入后转 baseline |
| AC-EXT-01.3 | 任务事件按 job_id 精确归属 | A |  | none | 架构收敛分期合入后转 baseline |
| AC-EXT-01.4 | 协议层唯一问题规则与四处结论一致 | A,B,C |  | none | 架构收敛分期合入后转 baseline |
| AC-EXT-02.1 | 保存工程参数不写多余 dir 键且启动器令牌不外露 | A |  | none | 外部数据库分期合入后转 baseline |
| AC-EXT-02.2 | [database] mode = external 栈启停契约 | A |  | none | 外部数据库分期合入后转 baseline |
| AC-EXT-02.3 | 外部数据库模式下驱动与推包保护 | A,B,C |  | none | 外部数据库分期合入后转 baseline |
| AC-EXT-02.4 | 数据库连接两路合判与告警落盘 | A,B,C |  | none | 外部数据库分期合入后转 baseline |

## 6. 已知缺口（后续补用例）

基线 57 项里：`full` 45 项，`partial` 11 项，`none` 1 项（AC-01.2）。缺口逐项写在 5.1 节「缺口」一栏，集中在三类：

1. 一键启动器（AC-01.1、AC-01.2）还没有沙箱可测模式；
2. 一些只有单测、没有进程级或走查断言的点（AC-01.3、AC-01.7、AC-02.6、AC-03.5、AC-04.6、AC-05.4、AC-07.2、AC-10.4 ④）；
3. 跑完后的全目录零明文秘密扫描（AC-02.7）与 icacls 外部核对（AC-01.4）。

补上一项就把它挂的子套件和 `coverage` 改掉，并同步本文的表；全部补齐以后可以把 `-StrictCoverage` 加进门禁。

## 7. 不在范围

照 #173 的 Out of Scope：业务引擎与几何正确性、第三方基础设施真实连通性作为离线必绿门禁、未立项的远期设想、桌面像素级 OCR 与抢焦点点击。
