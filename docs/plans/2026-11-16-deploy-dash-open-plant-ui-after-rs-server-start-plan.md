# 部署监控面板：启动 rs-server 后打开它的 plant-ui（开发计划）

- 日期：2026-11-16
- 状态：已批准（plannotator 第 1 轮，Q1–Q4 都按推荐），已实施。实机结果见第 5 节。三个仓库的提交都留在本机，推不推由用户定。
- 需求原话：现在部署监控面板 启动rs-server 要能打开它对应的前端 plant-ui。
- 前一步：`2026-11-15-deploy-dash-rs-server-serves-plant-ui-plan.md`（rs-server 根路径就是 plant-ui，面板的「plant-ui」指向它）。这一步补上它留下的两件事，并加上自动打开。
- 范围：gen-model 的 `tools/deploy-dash/`；rs-server（`new_standard`）；plant-ui（从 `master` 新开 `feat/browser-assets-url`）。

## 1. 定下来的（第 1 轮四问）

| 问题 | 定的 |
|---|---|
| 要哪种 | 两样都要：起好后自动打开；并且让 rs-server 上那份 plant-ui 真正能用（rs-server 那部分进库、重编，三维网格补上） |
| 什么时候自动开 | 只在单击「启动 rs-server」的那一次。全部启动、重启不自动开，照旧只在提示里给「打开 plant-ui」 |
| 三维网格从哪取 | plant-ui 的资产根可配：rs-server 的 `/config.json` 多一格 `assets_url`（模型服务地址 + `/assets`），没有这格时仍用相对的 `assets` |
| 在哪验收 | 只在沙箱（`target\qh4-sandbox-rsui\`，另一组端口），不碰在跑的服务 |

不在这次里：从别的机器打开 plant-ui（rs-server 的 `/config.json` 只给本机来源发库账号，库和模型服务也是回环地址，要先定库的访问方式和鉴权）；推送。

## 2. 自动打开怎么开

两个面板规则一致：

- 只认单击「启动 rs-server」发出的那个启动任务；它做成了才开，只开一次。做成意味着 stack 已经等过 rs-server 的就绪检查（`Wait-ServiceReady`，期限 `timeouts.rs_server_sec`，缺省 120 秒），面板不另设启动期限。
- 没做成不开，失败另有提示。
- 只在本机那一台上开。rs-server 报的是它那台机器的本机地址，库账号也只发给本机来源，换台机器打开用不了；这时不开，在提示里说原因。

桌面面板（`deploy-dash/src/plant_ui_open.rs`，接在 `app.rs` 的 `cmd` 和 `on_events`）：

- 点「启动 rs-server」时记下服务器和它是不是本机（自检和演示数据不记）。
- 任务做成且快照里 rs-server 正常、有地址，就用系统浏览器打开 `urls.rs_server`。只看快照会被点之前的旧状态骗到，所以两样都要。
- 做成后一分钟内快照还没显示正常就不开了，提示「正常后点控制条上的 plant-ui」；切到别的服务器就作罢。
- 不是本机那一台：任务做成时弹提示「plant-ui 没有自动打开」并说原因。

网页面板（`web/build/f-svc.js` 的 `startSingleService`，`c2-status.js` 里的几个函数）：

- 浏览器只允许在点击的那一下开新标签，所以点「启动 rs-server」时先开一张等待页（「rs-server 正在启动……」）。
- 任务做成：等待页断开 `opener` 后导到 rs-server 根路径。没做成、被拒、取消：等待页上写原因。面板换到别的服务器：等待页上写「不再等」。
- 「本机」的判断：面板页面是从回环地址打开的，且当前看的是自己那台或另一个回环地址的代理。不满足就不开等待页，启动做成的提示里接一句原因。
- 浏览器拦了弹窗（`window.open` 返回空）就什么也不做，提示里的「打开 plant-ui」照旧在。

## 3. rs-server 上那份 plant-ui 怎么补全

- rs-server：根路径提供 plant-ui 的实现（ADR 0003）进库；`/config.json` 多一格 `assets_url` = `model_api_url` + `/assets`，模型服务地址为空时为 `null`。它自己的 `/assets` 归元数据网页，不动。
- plant-ui：启动配置读 `assets_url`（跟其它地址一样校验：只收 http/https、不带账号和查询串），有就拿它当 Bevy 的资产根，没有仍是 `assets`。后端那份 plant-ui 不给这格，行为不变。
- 模型服务（后端）的 `/assets/*` 先读磁盘资产目录（网格在 `meshes/`），再回落到内嵌的 plant-ui 资源；它的 CORS 层包着这条回落路由，缺省放行所有来源。配了 `cors_origins` 的站点要把 rs-server 的来源加进去。
- 老的 wasm 不认这格，对它无害；要看到三维，发布包里的网页包要换成带这次改动的 wasm。

## 4. 改动与提交

| 仓库 | 提交 | 改动 |
|---|---|---|
| rs-server `new_standard` | `a86a76e`、`2a0c5ed` | 「根路径同源提供 plant-ui 网页版（ADR 0003）」；「config.json 给 assets_url」 |
| plant-ui `feat/browser-assets-url` | `d2233caa6` | `startup.rs` 读并校验 `assets_url`；`main.rs` 拿它当资产根；CHANGELOG |
| gen-model `feat/deploy-dash-rsui-open` | `ec6b8a982`（桌面）、`2eff36a78`（网页）、文档一笔 | 桌面面板 `plant_ui_open.rs` + `app.rs` 接线；网页面板 `f-svc.js` / `c2-status.js` / `c3-actions.js` / `c0-servers.js`、重组的 `dashboard.html`、`tests/web-unit.js`；本文、`DASHBOARD-DESIGN.md`、11-15 计划里限制 1 的后续 |

## 5. 验证

自动：

- rs-server：`cargo test --release --bin rs-server -- plant_ui spec_dsaf_preservation_route_table`，13 条通过。
- plant-ui：`rs-plant` 的 wasm32 release 编译通过；`cargo test -p rs-plant --bin rs-plant -- startup`（本机）7 条通过，含新加的 `browser_startup_carries_the_optional_assets_url`。
- deploy-dash：`node tools/deploy-dash/tests/web-unit.js` 全过；`node tools/deploy-dash/web/build/build.js --check` 一致；`cargo test -p deploy-dash -p deploy-agent`（经编译锁）全过，其中 `plant_ui_open` 12 条。

实机（沙箱 `target\qh4-sandbox-rsui\`：库 18009、后端 18022、rs-server 19098；新编的 rs-server.exe 和新 wasm 换进去，原件留了备份）：

1. `/config.json`：`assets_url` = `http://127.0.0.1:18022/assets`，正是 `model_api_url` + `/assets`。以 rs-server 的来源跨源取后端的网格、字体、贴图都是 200，带 `access-control-allow-origin: *`；rs-server 自己的 `/assets/meshes/*` 是 404。
2. 旧 wasm（10-28 的网页包），无头 Edge 里右键 `/1RS-CIVI` →「显示模型」：后端先生成（5135 个元素、7323 个网格实例），之后网格全到 `http://127.0.0.1:19098/assets/meshes/*` 去取，全是 404，日志「mesh 文件加载失败：4187 个」，三维空白。
3. 新 wasm，同样的操作：网格请求全部发往 `127.0.0.1:18022`，2704 个 200，没有跨源错误，三维里出现模型。另有约 1480 个报 `net::ERR_INSUFFICIENT_RESOURCES`（日志「mesh 文件加载失败：1483 个」）：网页版一口气发出约 4000 个网格请求，超过浏览器同时挂起请求的上限，失败的不重试。这跟资产根无关（改的只是地址前缀），另开一项：给网格请求限并发或失败重试。
4. 网页面板：mock 代理（`--fixture stopped`，它报的 rs-server 地址 5393 用一个小代理转到沙箱 rs-server）+ `tests/web-walk.js`，5/5 通过：单击 rs-server 行的「启动」当下开出等待页（「rs-server 正在启动，起好后这页会自动打开 plant-ui……」）；启动做成后 rs-server 正常，等待页已导到 `http://127.0.0.1:5393/`，标题 rs-plant，plant-ui 连上库、列出 39 个 SITE；没有未捕获异常。
5. 桌面面板：`deploy-dash --selftest` 23 项通过、13 张截图（自检按设计不触发自动打开）。自动打开本身靠 `plant_ui_open` 的 12 条单元测试和 `app.rs` 的接线；没有在桌面窗口上真点一次（那要动真鼠标）。

踩过的坑：

- 无头 Edge 要带 `--disable-sync --disable-extensions`。不带时，就算给了单独的 `--user-data-dir`，Edge 也会用系统账号登录、把扩展同步进来（其中可能有放开跨域的插件），浏览器里的跨源结论就不干净了。
- plant-ui 工作树的 `vendor/registry` 只有入库的那部分，而且 git 换行转换会让校验和对不上；在工作树里编用 `--config` 把 `vendored-sources` 指到主检出的 `vendor/registry`（Cargo.lock 相同）。
