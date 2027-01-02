# 旧面板的改动与发现（Spec 048，方案 D2）

M6 切换之前，旧面板（`tools/deploy-dash/web/build/` 和 `deploy-agent/src/dashboard.html`）只收缺陷修复。
每一处改动记在这里，并在对应的里程碑移植到新页面。改了「照搬」类函数或样式的，同一个提交里运行
`npm.cmd run domain:sync`、`npm.cmd run styles:sync` 同步过来（不同步 CI 会失败）。

## 已做的改动

| 日期 | 提交 | 改了什么 | 移植到新页面 |
|---|---|---|---|
| — | — | 截至 M2 出口（2026-11-25），旧面板没有任何改动 | — |

`tools/deploy-dash/tests/` 下的改动（对拍工具、场景）不是旧面板的改动，记在 `plan.md` 和 `tasks.md`。

## 切换后的修复记录

2026-12-16 在 Vue 面板修复了以下四项。下方的旧问题表保留迁移验收时的表现。

| 编号 | 当前行为 | 验证 |
|---|---|---|
| L1 | 顶栏按宽度换行，页签可在导航栏内横向滚动。 | 手机视口 320、390 像素下，协同页面不再撑宽整个文档。 |
| L10 | 拓扑实况按服务器与站点的组合键匹配上一轮快照，各成员独立选择实况或收件箱接口。 | `tests/stores/collabStore.test.ts` 覆盖混合能力、暂停、切组和慢响应。 |
| L11 | 刷新结束后立即恢复按钮，刷新中合并重复请求。 | `tests/components/collabWizard.test.ts` 验证按钮可以连续使用。 |
| L12 | 设计库读取失败时，可只重读失败站点。清单缺项时保留原分配并标记「清单未返回」。 | `tests/components/collabWizard.test.ts` 验证重试范围与已有勾选。 |

## 迁移时发现但没有改的问题

移植时逐行读旧代码、录基线时发现的。2026-11-24 已定：移植期间不修，新页面和旧页面保持一样的表现（L4 除外，见表里），
最后的验收报告里单列出来，切换以后要不要修由你定。以后如果决定在切换前修某一个，先在旧面板上修并记到上面的表里，再同步到新页面。

| 编号 | 现象 | 位置 | 迁移时新页面的行为 |
|---|---|---|---|
| L1 | 手机宽度下页面横向溢出：视口 390，页面宽 400 | `walk.json` 第 132 步（T403 拆开第 102 步以前是第 131 步），基线里唯一没过的一条。撑宽的是顶栏页签行 `nav#view-tabs`：7 个页签共要 388 像素，这一行只有 366 宽，不换行也不裁，最后一个「任务记录」的右边到了 400。2026-11-25 M4 出口时实测：同一份 `walk.json` 走到这一步，旧页面临时藏掉「异地协同」页签就不溢出（390） | 页签行的样式照搬，表现一样。M5 做「异地协同」页签之前新页面只有 6 个页签，放得下，这一条在新页面上通过（390 / 390）；临时插上这个页签同样是 400 / 390，M5 以后和旧页面一样不通过。2026-11-25 M5 出口实测：页签做完以后 `walk.json` 这一条和基线一样不通过，`w15-phone.png` 回到容差内（`acceptance/m5-2026-11-25.md`） |
| L2 | 已保存服务器的账号名存了读不回来：登录框和「编辑服务器」框里预填的账号总是本页所在那台用过的，或者 `admin` | `c0-servers.js` 的 `loadSavedServers()` 读列表时没有带出 `username` 字段；`saveServerEntry()` 写回时别的条目的 `username` 也就丢了。由 `a33eb9254`（改成账号密码登录）带入 | `fleetStore.loginNameHint()` 保持同样的表现 |
| L3 | 页面开着时地址栏带来新令牌（`#token=`），如果状态轮询已经因为 401 停了，换上令牌以后不会自己重起，要点「重试」或刷新 | `i-init.js` 的 `hashchange` 监听只调了 `refreshNow()`，没有调 `restartStatusPoll()` | `stores/boot.ts` 保持同样的表现 |
| L4 | 换了服务器或站点、新状态还没到时，顶栏站点名上的提示还是上一个站点的 | `c2-status.js` 的 `renderEmpty()` 没有清 `#top-host` 的 `data-tip` | 这时不显示提示（有意的差别，记在 `dom-contract.md`） |
| L5 | 日志来源选「全部」时往上翻不住：每来一批新行，日志区整段重画并滚回底部，「回到最新」按钮也就不会出现。单个来源没有这个问题 | `c3-actions.js` 的 `pollAllLogSources()` 有新行时调 `renderLogs(false)`（合并后行的次序会变，所以整段重画），整段重画时 `logFollow` 被置回 `true`。2026-11-25 写 `walk-overview.json` 时发现 | `stores/logStore.ts` 保持同样的表现；场景里「往上翻以后不再自动滚到底」改在单个来源（后端）上测 |
| L6 | 问题清单（点结论栏的「另 N 项」）打开以后，点清单里的按钮是按「第几项」去取此刻的问题来执行：清单开着的这几秒里问题变了（排在前面的好了、或新来了一个），点到的按钮执行的可能是另一项的动作 | `c2-status.js` 的 `openProblemList()` 在按钮上写 `data-idx`，`runProblemAct(i)` 读的是每次重画都会换掉的 `curProblems[i]`。2026-11-25 读代码时发现 | `components/pops/ProblemListPop.vue` 保持同样的表现 |
| L7 | 和 L4 同一类：换了服务器或站点、新状态还没到时，概览页四张卡（后端任务、磁盘、内存）上有几处提示还是上一个目标的 | `c2-status.js` 的 `renderEmpty()` 只把数字换成占位，没有清这几处的 `data-tip`。2026-11-25 移植四张卡时发现 | 这时不显示提示（有意的差别，记在 `dom-contract.md`）。同一个目标上读到过状态以后，旧页面「提示没清」的地方（后端停了、代理没报磁盘或内存）`KpiCardsGrid.vue` 照样留着，走查的结构对拍要求两边一样 |
| L8 | 连接服务器的框里地址填「主机名:端口」不带 `http://`（如 `server01:8600`），报「地址格式不对」：开头那一段被当成了协议名。只填 IP（带不带端口）、只填主机名不带端口、或者写全 `http://` 都正常。用主机名连上的服务器，点「编辑服务器」时框里预填的就是「主机名:端口」，不改成带 `http://` 的写法就保存不了；正看着这样一台时顶栏「+ 指定服务器 IP…」预填的也一样 | `c0-servers.js` 的 `normalizeServerBase()` 用 `/^[a-z][a-z0-9+.-]*:/i` 挡 `javascript:` 这类协议，「主机名:」也匹配上；`openEditServerModal()`、`promptAddServer()` 用 `hostOf()` 预填，去掉了协议。2026-11-25 写 `walk-servers.json` 时发现 | `normalizeServerBase` 在 domain 层逐字节照搬，表现自然一样。场景里连接和编辑各测一次这种写法被拒，再用带 `http://` 的写法继续 |
| L9 | 分享框里「代理只听回环地址」的提醒，在代理听的是 `0.0.0.0`（所有网卡，正式部署的常见写法）时也会出：写着「当前本机代理仅监听 0.0.0.0:8600（回环模式），……请确保服务端以 --listen 0.0.0.0:8600 启动」，前后矛盾。只在页面从本机回环地址打开、又勾了本页这台时出现 | `c0-servers.js` 的 `renderShareLoopbackHelper()` 用 `isLoopbackOriginOrHost(info.listen)` 判断，这个函数把 `0.0.0.0` 也算作回环（它本来是给「分享出去的地址不能是回环地址」用的）。2026-11-25 写 fleetStore 的分享用例时发现 | `fleetStore` 的 `renderShareLoopbackHelper` 保持同样的表现；`tests/stores/fleetShare.test.ts` 有一条用例按这个表现写 |
| L10 | 异地协同组状态切到拓扑视图以后，每 2 秒的实况刷新把第一个成员的状态、对端清单和收件箱套到了所有成员上：拓扑里其余成员显示的是第一个成员的连接状态；第一个成员所在的代理没报 `collab.activity.v1` 时，其余成员也都当作降级改读收件箱、不显示实况。下一次全量刷新（每 10 秒）才改回来 | `j-collab.js` 的 `collabRefreshLiveOnly()` 按 `key` 或 `location` 找上一轮的行。成员是在列表里找到的站点时（`collabCandidateSite()` 的结果）没有 `location`，上一轮的行的 `location` 也是空的，`undefined === undefined` 先命中第一行。2026-11-25 写 collabStore 的用例时发现 | `stores/collabStore.ts` 的 `refreshLiveOnly()` 保持同样的表现；`tests/stores/collabStore.test.ts` 有一条用例按这个表现写 |
| L11 | 异地协同工程列表的「刷新」按钮在刷新做完以后一直是灰的（点了不起作用），要等页面上别的操作引起重画才恢复；列表每分钟自己刷新一次时也一样 | `j-collab.js` 的 `collabRefreshFleet()` 在还标着 `collabFleetBusy` 时调 `renderCollab()`，`finally` 里放下标记以后没有再重画；`collabToolsHtml()` 按重画那一刻的标记把按钮画成灰的。2026-11-24 录 M5 基线时看到（场景里等列表刷新时补点「刷新」因此不起作用），2026-11-25 读代码确认 | `stores/collabStore.ts` 的 `render()` 记下重画那一刻的标记（`painted.fleetBusy`），按钮按它画，表现一样；`tests/stores/collabStore.test.ts` 有一条用例按这个表现写 |
| L12 | 异地协同向导「分库与地址」里，某个成员的设计库清单读取出错时出现的「再读一次」点了没有反应：不重新读，也不提示，只能退回上一步再进来 | `j-collab.js` 的 `collabOnAct('reload-dbs')` 先取按钮自己的 `data-member`，没有再取外层最近的 `[data-member]`；`collabDbsHtml()` 拼的按钮不带 `data-member`，它外面的 `[data-collab-dbs]`、卡片也都没有，取到的成员键是空的，找不到成员就直接返回。2026-11-25 写协同页组件时读代码发现 | `stores/collabStore.ts` 的 `onAct` 和 `views/collab/CollabDbs.vue` 保持同样的表现；`tests/components/collabWizard.test.ts` 有一条用例按这个表现写 |
| L13 | 整包升级、整包回滚提交的任务在服务端没做成时（做完了但退出码不是 0，或者后端没接 `rejected`、取消了 `cancelled`、代理重启过结果不明 `lost`），网页不报任务自己说的原因：每 1.2 秒问一次任务，问满 10 分钟才报「等待整包升级任务超时」（回滚也是这一句），这 10 分钟里升级弹窗一直是忙的。服务端该换回的照样换回，只是网页说得晚、说得不对 | `g3-upgrade-exec.js` 的 `waitUpgradeJobResilient()` 在 `try` 里对「任务结束了但退出码不是 0」抛错，被同一个 `catch` 当成临时错误重试；每读到一次任务状态又把临时错误的次数清零，到不了 25 次的上限，只能等 10 分钟期满。2026-11-26 独立审核给整包回滚补用例时发现 | `stores/upgradeStore.ts` 的 `waitUpgradeJobResilient()` 保持同样的表现；`tests/stores/upgradeStore.test.ts` 有一条用例按这个表现写 |
