# 部署监控面板：rs-server 启动时带上 plant-ui 作为它的前端（开发计划）

- 日期：2026-11-15
- 状态：已批准（第 9 节五点都按推荐 A），已按第 6 节顺序实施。发布包开关实际叫 `rs_server_plant_ui`。第 7 节的实机验证已在沙箱做过（结果见第 7 节末尾；桌面界面和登录后的提资没看），走查断言在 `tools/deploy-dash/tests/walk-plantui.json`。
- 需求原话：在部署监控面板的功能里，对于 rs-server，它的启动需要打开 plant-ui 作为它的前端。
- 我的理解：rs-server 起来时要把 plant-ui 一起带上——rs-server 的根路径就是能用的 plant-ui 网页版，面板上的「plant-ui」按钮打开的是 rs-server 上的这一份。理解不对请直接在这里批注。
- 范围：gen-model 的 `scripts/stack/`（stack.ps1、发布包脚本、示例配置、用例）与 `tools/deploy-dash/`（网页面板、桌面面板、文档）。rs-server、plant-ui 两个仓库只读，不在本计划里改。

## 1. 要达成什么

1. 从部署监控面板（网页面板、桌面面板）或 `stack up` 启动 rs-server 后，rs-server 的根路径 `/` 就是能用的 plant-ui 网页版。
2. 面板上的「plant-ui」按钮打开 rs-server 上的这一份；rs-server 没在跑时按钮置灰并说明原因。
3. 后端自带的那份 plant-ui（含配置向导）照旧可用，入口不丢。

## 2. 现状（只读核对）

| 环节 | 现在的样子 | 位置 |
|---|---|---|
| rs-server 本身 | 已能同源提供 plant-ui：`/` 是它自己的入口页（编进二进制），`/config.json` 现算（数据库口令只给本机来源），`/pkg/*` 是 wasm 包，`/virtual-hole/*` 是孔洞预览 Worker。网页包目录取环境变量 `PLANT_UI_WEB_ROOT`，缺省是运行目录下的 `web`。包不在时首页能打开但 wasm 加载失败，启动日志里有一句提示。 | rs-server 仓库 `src/plant_ui.rs`、`docs/adr/0003-plant-ui-served-by-rs-server.md`（new_standard 分支） |
| stack 启动 rs-server | 运行目录 `work\rs-server`，只拷模板里的 `resource\`、`assets\`；环境变量里没有 `PLANT_UI_WEB_ROOT`，运行目录下也没有 `web\`。**结果：从 rs-server 打开 plant-ui 是加载失败的空页。** | `scripts/stack/stack.ps1`：Initialize-RsServerFiles（约 1519 行）、服务启动参数的 rs_server 分支（约 1877 行） |
| 后端那份 plant-ui | `[backend] plant_ui_web_root`（发布包里的 `web\`）给后端用，后端根路径就是 plant-ui。Update-PlantUiWebConfig 往这份目录写 `config.json`，把 rs-server 地址填进 `data_api_url`，让它跨域去调 rs-server 的提资接口。 | stack.ps1 约 1579 行 |
| 发布包 | `web\` 只有一份（给后端）；`rs-server\` 下只有 `resource\`、`assets\`。 | `scripts/stack/New-StackRelease.ps1` 约 266、294 行 |
| 网页面板 | 「plant-ui」链接 = `urls.backend`，只要有地址就可点，不看服务状态。后端根路径在别处只出现在「后端降级」告警的「打开后端设置页」里。代理状态里已经有 `urls.rs_server`（缺省按端口补，远程访问时按 `Host` 改写回环地址）。 | `tools/deploy-dash/web/build/c2-status.js`（约 569 行），拼成 `deploy-agent/src/dashboard.html`；代理 `deploy-agent/src/state.rs` |
| 桌面面板 | `open-plant-ui` = `Urls.backend`，以后端健康为开关。桌面的 `model::Urls` 没有 `rs_server` 字段，远程模式转换时把代理给的值丢了。 | `deploy-dash/src/ui/controls.rs:83`、`model.rs`、`data/remote.rs:1510` |
| 命令行汇总 | `stack up` 结尾打印「plant-ui 网页版 = 后端根路径」「rs-server = /metadata（元数据网页）」。 | stack.ps1 Show-Urls（约 3140 行） |
| 面板上点「启动 rs-server」 | 代理（以及桌面本地模式）点源 stack.ps1，调同一组函数：Initialize-RsServerFiles → Start-StackService → Wait-ServiceReady → Update-PlantUiWebConfig。**所以改 stack.ps1 就同时覆盖 `stack up` 和面板上的单独启动。** | `deploy-agent/src/svc_upgrade.rs` 约 975–1012 行；`deploy-dash/src/data/stack.rs` 约 863 行 |

plant-ui 网页包（本机 plant-ui 检出的 `web/public`）共 19 个文件、约 116 MB：`pkg\` 约 91 MB，`virtual-hole\` 约 0.6 MB，`assets\` 约 25 MB。rs-server 只从网页根提供 `pkg\` 和 `virtual-hole\`（它的 `/assets` 归元数据网页），所以给它的那份只需要这两个目录。

## 3. 已知限制（影响取舍，先说清）

1. **三维网格会缺。** plant-ui 的 wasm 把资产根写死成 `assets`（本机 plant-ui 检出 `crates/plant-ui-app/src/main.rs:145`，分支 feat/model-load-parity），浏览器会到 rs-server 的 `/assets/meshes/*` 取网格，而那里是元数据网页的目录。结果：由 rs-server 提供的 plant-ui 能打开，树、属性、提资可用，三维网格缺。rs-server 的 ADR 0003 把正解记为「已定、尚未实施」：让 plant-ui 的资产根可配，指到后端的 `/assets`。
   - 2026-11-16 已补上：rs-server 的 `/config.json` 多给一格 `assets_url`（模型服务的 `/assets`），plant-ui 拿它当资产根，沙箱实测网格从后端取到。见 `2026-11-16-deploy-dash-open-plant-ui-after-rs-server-start-plan.md`。
2. **远程浏览器拿到的模型服务地址不对。** rs-server 的 `/config.json` 里 `model_api_url` 取环境变量 `AIOS_DATABASE_URL`，stack 把它设成回环地址加后端端口（rs-server 自己调后端也用这个值）。从别的机器打开时，浏览器拿到的是回环地址，调不到后端的模型接口。`data_api_url` 按请求来源现算，没有这个问题。只许本机访问（`loopback_only`）的站点不受影响。
   - 2026-11-16 已补上：rs-server 的 `/config.json` 遇到非本机请求时，把 `model_api_url`、`assets_url` 里的回环或通配主机换成浏览器访问 rs-server 用的主机名，端口不变；本机请求不变。见 rs-server `b30b473` 和 ADR 0003「远程浏览器拿它自己用的主机名」（远程能用的范围在 `dfc5c02` 更正）。房间树走模型服务，远程能用；房间归属、房间详情（房间历史）和管段直连数据库，远程仍用不了，对应面板报取数失败、可重试（2026-11-16 封掉回环实测）。
3. **跨域应当没问题，实施时实测。** 按代码看，后端缺省放行所有来源（`src/web_service/mod.rs` 的 build_cors 收到 None 时用 permissive），stack 也没给后端配白名单，所以 rs-server 来源的页面调后端接口不会被拦。

## 4. 方案

### 4.1 stack.ps1：起 rs-server 前把 plant-ui 网页包备好（核心）

- **新键** `[rs_server] plant_ui_web_root`（可选，字符串；加进已知键和类型检查）：rs-server 用的 plant-ui 网页包从哪来。取值顺序：
  1. 配置里写了就用它；写成 `""` 表示不给 rs-server 备网页包（回退开关）；
  2. 没写：用 `<template_dir>\web`（发布包的新布局，见 4.2）；
  3. 还没有：用 `[backend] plant_ui_web_root`（兼容老发布包），并打一句提示；
  4. 都没有：不备，rs-server 照常起，打黄字说明 plant-ui 打不开。
- **Initialize-RsServerFiles**：用现有的 Copy-TreeIfChanged 把来源下的 `pkg\`、`virtual-hole\` 拷进 `work\rs-server\web\`。拷一份而不直接指过去，有两个原因：ADR 0003 要求两边互不影响、可以单独热替换；也不会把入口写进后端目录的 `config.json` 带过去（rs-server 本来也不读它）。
- **启动参数**：rs-server 的环境变量加 `PLANT_UI_WEB_ROOT = work\rs-server\web`，放在合并 `[rs_server.env]` 之前，用户显式给的照样优先。
- **就绪检查**：rs-server 现有的就绪探测（`/api/metadata/meta`，约 2093 行）通过之后，加一步**只告警、不判失败**的前端检查：`/pkg/rs-plant.js` 应返回 200，`/config.json` 应是带 `db`、`data_api_url` 的 JSON。不通过时分两种情况说清：是缺包，还是拷错了一层（与 rs-server 启动日志里的两种提示一致）。不判失败的理由：元数据、提资这些接口不依赖网页包，不能因为前端缺包就把 rs-server 判成坏的、连带停掉。
- **体检**：在已有的「plant-ui 网页目录不在」那条检查（约 2428 行）旁边加一条：启用了 rs-server，而它的网页包来源里没有 `pkg\rs-plant.js`。
- **Show-Urls**：启用 rs-server 时打印「plant-ui 网页版 = rs-server 根路径（提资可用；三维网格见限制 1）」，后端根路径改称「后端界面（配置向导；运维页 ops.html）」；没启用 rs-server 时保持现状。
- **不动**：Update-PlantUiWebConfig、CORS 白名单、后端那份网页目录。
- **示例配置**：`stack.example.toml`、`stack.dev-live.example.toml` 的 `[rs_server]` 一节补 `plant_ui_web_root` 的说明。

### 4.2 发布包：给 rs-server 单独带一份网页包

- `New-StackRelease.ps1`：带 rs-server 时，从同一个来源（`plant_ui_web`）把 `pkg\`、`virtual-hole\` 拷到 `rs-server\web\`，并校验 `rs-server\web\pkg\rs-plant.js` 存在，不在就失败。文件头的布局说明补一行。
- 代价：发布包多约 91 MB。说明文件可以加一个开关（例如 `rs_server_web: false`）不带这一份，这时 stack 按 4.1 的第 3 步回退用后端那份。

### 4.3 网页面板（deploy-agent 内嵌）

- **「plant-ui」链接**：启用了 rs-server 的站点指向 `urls.rs_server`（根路径），以 rs-server 状态为 ok 作开关；没在跑时置灰，并在提示里说明原因（没在跑 / 等库版本一致 / 已停用）。没启用 rs-server 的站点继续指向 `urls.backend`。
- **后端根路径单独给一个入口**：在「plant3d-web」「plant-ui」旁边加「后端界面」链接（`urls.backend`），配置向导不丢。
- **启动成功提示**：rs-server 的启动任务结束、状态转为 ok 时，在任务通知里带一条可点的「plant-ui 已就绪」链接。不自动弹新标签页：异步任务结束时浏览器会把它当弹窗拦掉，远程面板也不该替人开页面。
- **怎么改**：改 `web/build/c2-status.js`、`b-body.html`，再用 `node tools/deploy-dash/web/build/build.js` 重新拼出 `dashboard.html`。`tests/web-unit.js` 给「选链接目标和开关」的纯函数补单测，`tests/web-walk.js` 补走查断言，`tests/fixtures/fake-stack.ps1` 按需补 rs-server 的状态。

### 4.4 桌面面板（deploy-dash）

- `model::Urls` 加 `rs_server`。`data/remote.rs` 转换时保留代理给的值；本地模式下 `data/stack.rs` 按 rs-server 端口补（与代理 `state.rs` 同一口径）；`agent_adapter.rs` 透传；`data/mock.rs` 补值。
- `ui/controls.rs`：`open-plant-ui` 按 4.3 的同一规则选目标和开关（启用了 rs-server 就指 rs-server 根路径、以 rs-server 健康为开关，否则指后端）；加「后端界面」入口。
- 协议不变：`proto::Urls` 已经有 `rs_server`，PROTOCOL.md 第 19 项已经写明，不升 schema。

### 4.5 不在本计划里（依赖 / 后续）

- 三维网格（限制 1）：改 plant-ui，让 wasm 资产根可配、指到后端 `/assets`；或者让 rs-server 把 `/assets/meshes/*` 转给后端。这属于 plant-ui / rs-server 仓库。2026-11-16 已按前一种做法改好（rs-server `2a0c5ed` 给 `assets_url`），见限制 1。
- 远程浏览器的模型服务地址（限制 2）：推荐在 rs-server 修，让 `/config.json` 像 `data_api_url` 一样按请求来源换掉 `model_api_url` 里的回环主机名（rs-server 仓库小改）。见待定点 3。2026-11-16 已按这个做法改好，见限制 2。
- 在面板的「升级」里单独更换 plant-ui 网页包：以后再议。

## 5. 改动清单

| 文件 | 改什么 |
|---|---|
| `scripts/stack/stack.ps1` | 4.1 全部 |
| `scripts/stack/stack.example.toml`、`stack.dev-live.example.toml` | 新键说明 |
| `scripts/stack/New-StackRelease.ps1`（需要开关时连带 `package/release-spec.example.json`） | 4.2 |
| `scripts/stack/tests/`（Run-StackTests.ps1 下的用例） | 网页包取值顺序、拷贝范围、环境变量、就绪告警、体检 |
| `tools/deploy-dash/web/build/c2-status.js`、`b-body.html`，拼成 `deploy-agent/src/dashboard.html` | 4.3 |
| `tools/deploy-dash/tests/web-unit.js`、`web-walk.js`、`fixtures/fake-stack.ps1` | 面板测试 |
| `tools/deploy-dash/deploy-dash/src/model.rs`、`data/remote.rs`、`data/stack.rs`、`data/mock.rs`、`agent_adapter.rs`、`ui/controls.rs` | 4.4 |
| `tools/deploy-dash/docs/DASHBOARD-DESIGN.md`、`INSTALL-remote.zh.md` | 链接口径、部署说明 |

## 6. 实施顺序（每步单独提交）

1. stack.ps1 和用例：不碰面板，就能用 `stack up` 验证 rs-server 带出 plant-ui。
2. 发布包。
3. 网页面板。
4. 桌面面板。
5. 文档。

## 7. 验证

自动（与 CI 相同）：

- `pwsh -NoProfile -File scripts\stack\tests\Run-StackTests.ps1`，再用 Windows PowerShell 5.1 跑一遍；
- `node --check tools/deploy-dash/tests/web-walk.js`、`node tools/deploy-dash/web/build/build.js --check`、`node tools/deploy-dash/tests/web-unit.js`；
- `cargo test --locked --manifest-path tools\deploy-dash\Cargo.toml --workspace`（经 `output\ops\with-build-lock.ps1`）。注意：`deploy-agent` 的 `token_file_acl_is_current_account_only` 在 CI 机器上本来就失败（上一次 refactor 的 CI 就是这样），与本计划无关，另行处理。

实机（按 `stack.sandbox.example.toml` 另起一套沙箱栈，不碰在跑的服务、端口和进程）：

1. 起带 rs-server 的栈：rs-server 启动日志出现「plant-ui 网页包：…\work\rs-server\web」，stack 的前端检查通过；
2. 浏览器打开 rs-server 根路径：plant-ui 能加载，树和属性可用，登录后提资可用；三维网格缺（限制 1，预期内；2026-11-16 补上 `assets_url` 后网格从后端取到）；
3. 删掉 `work\rs-server\web\pkg` 再起：rs-server 照常起，stack 打黄字告警；
4. 网页面板：停掉 rs-server，「plant-ui」置灰并说明原因；再起，可点、指向 rs-server；「后端界面」始终可点；
5. 桌面面板：同第 4 条；
6. 老布局（`rs-server\` 下没有 `web\`）：回退用后端那份，并有提示。

实机结果（2026-11-15，沙箱栈：另一组端口，rs-server 按新发布包布局摆，库 7352）：

1. 通过。`stack up` 先初始化，库版本对上后补起 rs-server；日志有「rs-server 的 plant-ui 网页包已更新…（发布包里给它的那份）」「✓ plant-ui 网页版由 rs-server 提供」，rs-server 自己的日志有「plant-ui 网页包：…\work\rs-server\web」，地址表是「plant-ui 网页版」「后端界面」两行。rs-server 的 `/config.json` 里数据库、模型接口都指本套，数据服务同源。
2. 页面部分通过。无头 Edge 打开 rs-server 根路径：模型树出来、数据源就绪。登录和提资没测：沙箱里布置平台库连不上。
3. 通过。起之前、起之后各一条黄字，rs-server 照常起。只删 `work\rs-server\web\pkg` 不够：起之前会从发布包那份拷回来，要连 `rs-server\web\pkg` 一起拿掉。网页包缺的时候，地址表和面板仍指 rs-server（第 9 节选了 A，不探测网页包），靠黄字说明。
4. 通过（mock 代理）。`deploy-agent-dev --mock --fixture running_healthy` 加 `node tests/web-walk.js <调试端口> tests/walk-plantui.json --agent-port <端口> --mock-root <目录>`，6/6。
5. 只验了动作：面板的单服务停、起脚本（照 `deploy-dash/src/data/stack.rs` 原样生成）在沙箱上停、起 rs-server 正常；桌面界面没看。
6. 通过。用面板的单服务启动脚本起 rs-server：「…（借用后端那份；发布包里没有 rs-server\web\）」，起后检查通过。

顺带看到的（不在本计划里）：后端自己现算的 `/config.json` 里 `model_api_url` 是缺省端口，不是它自己的端口（沙箱后端不在缺省端口上）；入口生成的 config.json 会盖掉它，所以平时不显。

沙箱踩过的坑：`[backend] plant_ui_web_root` 别直接指 plant-ui 仓库的 `web/public`，入口会往那里写 config.json；要拷一份。`web/public/assets/meshes` 是指回 gen-model 网格目录的链接，整个拷要排除链接（robocopy `/XJ`）。

## 8. 风险与回退

- 只增不删：后端那份 plant-ui、Update-PlantUiWebConfig、CORS 都不动。回退办法：写 `[rs_server] plant_ui_web_root = ""`，或撤掉面板链接那一步的提交。
- 早于 ADR 0003 的 rs-server.exe 没有 `/pkg`：4.1 的前端检查只告警，不影响 rs-server 起停；面板链接怎么处理，见待定点 5。
- 发布包变大约 91 MB（可以用开关不带）。

## 9. 需要你在批注里定的点

1. **「plant-ui」按钮改指 rs-server 后，三维网格暂时会缺（限制 1）。** 2026-11-16 已补上，网格从后端取到，见限制 1。
   - A（推荐）直接改指 rs-server，另给「后端界面」入口：符合需求和 ADR 0003，提资同源可用；三维要等 plant-ui 改资产根。
   - B 两个都留：「plant-ui（rs-server）」和「plant-ui（后端，含三维）」，等网格缺口补上再合并。
   - C 这次只做 stack 和发布包，面板链接先不动。
2. **rs-server 用的网页包从哪来。**
   - A（推荐）单独一份（`rs-server\web\`）：ADR 0003 的口径，两边可以单独热替换；发布包多约 91 MB。
   - B 直接复用后端那份目录：发布包不变大，但两边绑在一起，换一边等于换两边。
3. **远程浏览器的模型服务地址（限制 2）。** 已定 A：2026-11-16 在 rs-server `b30b473` 改好，见限制 2。
   - A（推荐）记为 rs-server 仓库的后续：在 `/config.json` 里按请求来源改写回环主机名，修在根上。
   - B 在本计划里由 stack 在非仅本机模式下把 `AIOS_DATABASE_URL` 换成机器名地址：gen-model 里就能做，但 rs-server 自己调后端也会改走机器名。
   - C 暂不处理（现场多在服务器本机打开）。
4. **启动成功后要不要自动打开。**
   - A（推荐）只在任务通知里给可点的链接。
   - B 桌面面板本地模式下，rs-server 启动成功后用系统浏览器自动打开一次。
5. **rs-server 启用了，但网页包缺或 rs-server 版本太旧时，「plant-ui」按钮怎么办。**
   - A（推荐）面板不额外探测，按钮照常指 rs-server；靠 stack 的告警和 rs-server 的启动日志说明原因。4.1 自动备包之后，这种情况只在配置写错或用了老包时出现。
   - B 代理额外探测 `/pkg/rs-plant.js`，不通就退回后端那份并提示：体验更好，但要多一处探测和一个状态字段。
