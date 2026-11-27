# 单测迁移台账（Spec 048）

由 `web-vue/scripts/inventory.mjs --write` 生成骨架，之后手工维护。重新生成会覆盖手工填的内容，所以默认不覆盖已有文件。

`tests/web-unit.js` 运行时共 1265 条断言：照搬 570 条，改签名 69 条，改写 548 条，文本 78 条。处置规则见 plan.md §4.2。

- **类别**按这条断言实际调用到的旧函数来定。只调用照搬类的算「照搬」；调用了改签名类的算「改签名」；调用了重写类的算「改写」；没调用函数、查的是标记、样式、源码或文档文本的算「文本」。
- 类别后面带 `*` 的，是本身没调用函数、按前一条归类的，处置时核对一下。
- **去向**：照搬类留在 `web-unit.js`；其余填新测试的文件和用例名，或者填删除理由。
- **状态**：`不动`、`未处置`、`已移植`、`已删除`。M6 的出口要求没有 `未处置`。

## 汇总

| 段 | 里程碑 | 照搬 | 改签名 | 改写 | 文本 | 小标题 |
|---:|---|---:|---:|---:|---:|---|
| 1 | M1 | 0 | 11 | 0 | 0 | safeUrl：只放行 http(s) 和落在本页这个源上的相对路径 |
| 2 | — | 5 | 0 | 0 | 0 | svcPushUse：和代理那头 deploy_dash_proto::svc_push_use 的单测是同一组期望值 |
| 3 | — | 4 | 0 | 0 | 0 | 纯 JS 的 HMAC-SHA256 和 Node 自带的对一下（内网 http 页面用不了 crypto.subtle，所以面板自己算） |
| 4 | M2 | 0 | 11 | 0 | 0 | plant-ui 链接：启用了 rs-server 就指它的根路径（没起好时置灰说原因），后端另列「后端界面」；没启用还是后端那份 |
| 5 | M2 | 4 | 0 | 5 | 0 | 后端有应答、只是连不上数据库（Spec 043）：原因短语，以及该写「后端连不上数据库」的判断 |
| 6 | M2 | 12 | 15 | 0 | 1 | 单击「启动 rs-server」自动打开 plant-ui |
| 7 | M2 | 0 | 2 | 3 | 0 | 服务行直达 rs-plant（使用 rs-server 自身地址，而非外层/后端） |
| 8 | M2–M4 | 59 | 3 | 69 | 39 | 服务菜单「设置…」→ 设置页里对应的服务分组 |
| 9 | M2 | 64 | 0 | 34 | 0 | 房间卡片（c2-status.js 的 room* 一组）：和桌面版 deploy-dash/src/model.rs 里 room_tests 是同一组期望值 |
| 10 | M3 | 105 | 0 | 106 | 3 | 「房间」页（d2-rooms.js，Spec 038）：整份文件载进来。纯函数直接测；取数、过期与自动重读用假的请求和假的页面元素测 |
| 11 | M4 | 0 | 0 | 35 | 0 | 创建站点：「工程名称」「MDB 名称」右边的下拉框（GET /v1/e3d/projects、/v1/e3d/mdbs） |
| 12 | M4 | 17 | 0 | 0 | 0 | 创建站点向导的闸门：还没配置过 → 首次配置；已有站点、那台的代理会管多个站点 → 新建站点；其余一律拦下 |
| 13 | M4 | 4 | 0 | 96 | 2 | 创建站点向导按闸门分流：已有站点、代理又不会管多个站点的服务器，一个写请求都不发；会管的走新建站点（api 是假的，每个请求都记下来） |
| 14 | M1 | 16 | 0 | 17 | 1 | 站点维度（Spec 042）：sitePath 怎么改写路径，api() 什么时候改写（fetch 是假的，发出去的地址都记下来） |
| 15 | M1 | 0 | 0 | 3 | 0 | 下任务收到 401：带了令牌是令牌不对，没带是没填令牌（免令牌模式下的写操作），两种说法不混 |
| 16 | — | 3 | 0 | 0 | 0 | 站点叫什么（Spec 042）：站点名就是工程名，顶栏、侧栏和站点清单一个口径；还没有工程名才用 [stack] name |
| 17 | M1 | 4 | 23 | 53 | 0 | 站点这一层（Spec 042）：每台服务器记住当前站点、读站点清单、侧栏和下拉框怎么画、站点打不开了回到默认站点 |
| 18 | M3 | 14 | 0 | 25 | 2 | 设置页（Spec 042）：工程名锁着时只读；保存前对照别的站点的端口；被别的站点挡住时说清这次做到了哪一步 |
| 19 | M4 | 0 | 2 | 19 | 8 | 升级只对默认站点（Spec 042）：版本对比和升级的请求不带站点；看着别的站点时入口置灰、不去读读不到的版本；弹窗里写明换的是谁的程序 |
| 20 | M2 | 69 | 0 | 51 | 6 | 增量任务页（Spec 041）：样例就是 deploy-dash-proto 的 jobs-summary-progress.json，代理发什么网页就读什么 |
| 21 | M2 | 30 | 0 | 16 | 4 | 服务守护（规范 045）：开关出不出、为什么置灰、每个服务的一句、菜单里的「恢复自动重启」、开关和恢复发什么请求 |
| 22 | M5 | 100 | 0 | 4 | 9 | 异地协同（规范 046）：校验、成员匹配、下发编排、密钥只在内存 |
| 23 | M5 | 31 | 0 | 0 | 0 | 异地协同拓扑（规范 047）：布局、连线、边状态 |
| 24 | M5 | 23 | 0 | 5 | 1 | 异地协同拓扑实况（规范 047 M3 + M4）：livePollMs / liveFallback / liveMerge / liveEvents / 4步向导 |
| 25 | M3 | 6 | 2 | 7 | 2 | 设计库表头排序：按库号、类型、名称、文件大小、模型升/降序排，相同值按库号升序稳定兜底 |

## 段 1（M1）safeUrl：只放行 http(s) 和落在本页这个源上的相对路径

`web-unit.js` 第 40 行起，11 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 1 | safeUrl 反斜杠相对路径（浏览器会当成 //evil.com） | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 2 | safeUrl 两个反斜杠 | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 3 | safeUrl 协议相对地址 | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 4 | safeUrl javascript: | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 5 | safeUrl 协议名里夹制表符 | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 6 | safeUrl data: | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 7 | safeUrl 绝对地址里带反斜杠 | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 8 | safeUrl 空 | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 9 | safeUrl 正常相对路径 | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 10 | safeUrl 相对路径按解析后的写法给 | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 11 | safeUrl 正常绝对地址 | 改签名 | `safeUrl` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |

## 段 2（—）svcPushUse：和代理那头 deploy_dash_proto::svc_push_use 的单测是同一组期望值

`web-unit.js` 第 53 行起，5 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 12 | svcPushUse 没有查询串 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 13 | svcPushUse 排序并重新编码 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 14 | svcPushUse 参数顺序不影响 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 15 | svcPushUse 中文、& = 换行 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 16 | svcPushUse encodeURIComponent 不转的 !*'() 也要转 | 照搬 |  | 留在 `web-unit.js` | 不动 |

## 段 3（—）纯 JS 的 HMAC-SHA256 和 Node 自带的对一下（内网 http 页面用不了 crypto.subtle，所以面板自己算）

`web-unit.js` 第 76 行起，4 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 17 | hmacSha256 32 字节密钥 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 18 | hmacSha256 空消息 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 19 | hmacSha256 恰好 64 字节密钥 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 20 | hmacSha256 超过 64 字节的密钥 | 照搬 |  | 留在 `web-unit.js` | 不动 |

## 段 4（M2）plant-ui 链接：启用了 rs-server 就指它的根路径（没起好时置灰说原因），后端另列「后端界面」；没启用还是后端那份

`web-unit.js` 第 88 行起，11 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 21 | plantUiLinks rs-server 起好了：plant-ui 指它 | 改签名 | `plantUiLinks` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 22 | plantUiLinks rs-server 起好了：后端另列 | 改签名* | `plantUiLinks` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 23 | plantUiLinks rs-server 起好了：不带原因 | 改签名* | `plantUiLinks` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 24 | plantUiLinks rs-server 没起好：plant-ui 置灰 | 改签名 | `plantUiLinks` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 25 | plantUiLinks rs-server 等库版本：说原因 | 改签名* | `plantUiLinks` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 26 | plantUiLinks rs-server 没起好：后端界面照样给 | 改签名* | `plantUiLinks` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 27 | plantUiLinks rs-server 没在跑：说原因 | 改签名 | `plantUiLinks` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 28 | plantUiLinks rs-server 异常：说原因 | 改签名 | `plantUiLinks` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 29 | plantUiLinks rs-server 没启用：plant-ui 指后端 | 改签名 | `plantUiLinks` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 30 | plantUiLinks rs-server 地址不安全：退回后端 | 改签名 | `plantUiLinks` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 31 | plantUiLinks 没有状态 | 改签名 | `plantUiLinks` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |

## 段 5（M2）后端有应答、只是连不上数据库（Spec 043）：原因短语，以及该写「后端连不上数据库」的判断

`web-unit.js` 第 113 行起，9 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 32 | reasonPhrase 连不上数据库 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 33 | backendNoDb 后端连不上数据库 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 34 | backendNoDb 别的检查没通过不算 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 35 | backendNoDb 没有状态 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 36 | startedPlantUiAct 全部启动做成：给按钮 | 改写 | `startedPlantUiAct` `safeUrl` | `web-vue/tests/stores/jobsStore.test.ts`（同名用例） | 已移植 |
| 37 | startedPlantUiAct 单独起 rs-server：给按钮 | 改写 | `startedPlantUiAct` `safeUrl` | `web-vue/tests/stores/jobsStore.test.ts`（同名用例） | 已移植 |
| 38 | startedPlantUiAct 单独起后端：不给 | 改写 | `startedPlantUiAct` | `web-vue/tests/stores/jobsStore.test.ts`（同名用例） | 已移植 |
| 39 | startedPlantUiAct 停止：不给 | 改写 | `startedPlantUiAct` | `web-vue/tests/stores/jobsStore.test.ts`（同名用例） | 已移植 |
| 40 | startedPlantUiAct 没启用 rs-server：不给 | 改写 | `startedPlantUiAct` | `web-vue/tests/stores/jobsStore.test.ts`（同名用例） | 已移植 |

## 段 6（M2）单击「启动 rs-server」自动打开 plant-ui

`web-unit.js` 第 127 行起，28 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 41 | plantUiAutoOpenBlocker 本机打开、看本机 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 42 | plantUiAutoOpenBlocker localhost 也算本机 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 43 | plantUiAutoOpenBlocker IPv6 回环也算本机 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 44 | plantUiAutoOpenBlocker 看的是本机另一个代理 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 45 | plantUiAutoOpenBlocker 从别的机器上打开的面板 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 46 | plantUiAutoOpenBlocker 看的是另一台服务器 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 47 | plantUiAutoOpenBlocker 服务器地址读不懂 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 48 | plantUiAfterStart 做成了：导到 rs-server | 改签名 | `plantUiAfterStart` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 49 | plantUiAfterStart 没做成：不导 | 改签名 | `plantUiAfterStart` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 50 | plantUiAfterStart 没做成：说原因 | 改签名 | `plantUiAfterStart` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 51 | plantUiAfterStart 被拒：说原因 | 改签名 | `plantUiAfterStart` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 52 | plantUiAfterStart 已取消：说原因 | 改签名 | `plantUiAfterStart` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 53 | plantUiAfterStart 地址不安全：不导 | 改签名 | `plantUiAfterStart` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 54 | withPlantUiNote 没有说明：原样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 55 | withPlantUiNote 接上说明 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 56 | jobIdOf job_id | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 57 | jobIdOf job.id | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 58 | jobIdOf 没有回应 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 59 | settlePlantUiOpen 做成了：等待页导到 plant-ui | 改签名 | `settlePlantUiOpen` `plantUiAfterStart` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 60 | settlePlantUiOpen 做成了：断开 opener | 改签名* | `settlePlantUiOpen` `plantUiAfterStart` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 61 | settlePlantUiOpen 只收一次 | 改签名* | `settlePlantUiOpen` `plantUiAfterStart` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 62 | settlePlantUiOpen 没做成：等待页不导 | 改签名 | `settlePlantUiOpen` `plantUiAfterStart` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 63 | settlePlantUiOpen 没做成：等待页说原因 | 文本 |  | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 64 | settlePlantUiOpen 别的机器：提示里说原因 | 改签名 | `settlePlantUiOpen` `plantUiAfterStart` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 65 | settlePlantUiOpen 别的机器且没做成：不多说 | 改签名 | `settlePlantUiOpen` `plantUiAfterStart` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 66 | settlePlantUiOpen 不是等着的任务 | 改签名 | `settlePlantUiOpen` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 67 | dropPlantUiOpens 等待页说原因 | 改签名 | `dropPlantUiOpens` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 68 | dropPlantUiOpens 清空 | 改签名* | `dropPlantUiOpens` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |

## 段 7（M2）服务行直达 rs-plant（使用 rs-server 自身地址，而非外层/后端）

`web-unit.js` 第 181 行起，5 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 69 | serviceWebUrl rs_server 优先用 urls.rs_server | 改签名 | `serviceWebUrl` `safeUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 70 | serviceWebUrl rs_server 缺 urls.rs_server 时按端口兜底 | 改签名 | `serviceWebUrl` `safeUrl` `hostPortUrl` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 71 | openServiceWeb rs_server 正常：直接打开 rs-server 地址 | 改写 | `openServiceWeb` `serviceWebUrl` `safeUrl` | `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |
| 72 | openServiceWeb rs_server 正常：同步切到 rs_server 日志 | 改写* | `openServiceWeb` `serviceWebUrl` `safeUrl` | `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |
| 73 | openServiceWeb rs_server 停止：不打开窗口并提示原因 | 改写 | `openServiceWeb` | `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |

## 段 8（M2–M4）服务菜单「设置…」→ 设置页里对应的服务分组

`web-unit.js` 第 197 行起，170 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 74 | CFG_GROUPS 定义存在 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 75 | 设置页有 database 的分组 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 76 | 设置页有 backend 的分组 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 77 | 设置页有 rs_server 的分组 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 78 | 设置页有 frontend 的分组 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 79 | 分组导航能跳到 general | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 80 | 分组导航能跳到 database | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 81 | 分组导航能跳到 backend | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 82 | 分组导航能跳到 rs_server | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 83 | 分组导航能跳到 frontend | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 84 | 设置项 cfg-e3d-root 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 85 | 设置项 cfg-name 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 86 | 设置项 cfg-dir 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 87 | 设置项 cfg-code 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 88 | 设置项 cfg-version 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 89 | 设置项 cfg-mdb 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 90 | 设置项 cfg-db-host 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 91 | 设置项 cfg-port-db 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 92 | 设置项 cfg-db-user 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 93 | 设置项 cfg-db-pass 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 94 | 设置项 cfg-port-be 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 95 | 设置项 cfg-port-rs 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 96 | 设置项 cfg-port-fe 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 97 | 设置项 cfg-loopback 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 98 | 设置项 cfg-guard-box 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 99 | 设置项 cfg-drift-box 只出现一次 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 100 | openSvcMenu 有「设置…」并指向本服务 | 改写 | `openSvcMenu` `serviceWebUrl` `safeUrl` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 101 | openSvcMenu「设置…」在「版本与升级…」前面 | 改写* | `openSvcMenu` `serviceWebUrl` `safeUrl` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 102 | openSvcMenu 看着默认站点：「版本与升级…」能点 | 改写* | `openSvcMenu` `serviceWebUrl` `safeUrl` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 103 | openSvcMenu 看着别的站点：「版本与升级…」置灰并说明原因，「设置…」照常 | 改写 | `openSvcMenu` `serviceWebUrl` `safeUrl` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 104 | openServiceConfig 切到设置页 | 改写 | `openServiceConfig` `gotoConfigGroup` `scrollToConfigGroup` 等 4 个 | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 105 | openServiceConfig 滚到 rs-server 分组 | 改写* | `openServiceConfig` `gotoConfigGroup` `scrollToConfigGroup` 等 4 个 | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 106 | openServiceConfig 高亮 rs-server 分组 | 改写* | `openServiceConfig` `gotoConfigGroup` `scrollToConfigGroup` 等 4 个 | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 107 | openServiceConfig 聚焦组里第一个输入框且不再滚动 | 改写* | `openServiceConfig` `gotoConfigGroup` `scrollToConfigGroup` 等 4 个 | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 108 | openServiceConfig 导航亮在 rs-server | 改写* | `openServiceConfig` `gotoConfigGroup` `scrollToConfigGroup` 等 4 个 | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 109 | 已在设置页时不再切页 | 改写 | `openServiceConfig` `gotoConfigGroup` `scrollToConfigGroup` 等 4 个 | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 110 | 已在设置页时直接跳到后端分组 | 改写* | `openServiceConfig` `gotoConfigGroup` `scrollToConfigGroup` 等 4 个 | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 111 | 不认识的分组落到通用 | 改写 | `gotoConfigGroup` `scrollToConfigGroup` `setCfgNavActive` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 112 | gotoConfigGroup 设置还在读时先不滚 | 改写 | `gotoConfigGroup` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 113 | gotoConfigGroup 等读取最多等 1.5 秒 | 改写* | `gotoConfigGroup` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 114 | gotoConfigGroup 读完时又有一次读取在进行，接着等 | 改写* | `gotoConfigGroup` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 115 | gotoConfigGroup 读完以后才滚 | 改写 | `scrollToConfigGroup` `setCfgNavActive` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 116 | gotoConfigGroup 已经滚过，1.5 秒到时不再滚一次 | 改写* | `scrollToConfigGroup` `setCfgNavActive` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 117 | gotoConfigGroup 等过 1.5 秒还没读完也照样滚 | 改写 | `gotoConfigGroup` `scrollToConfigGroup` `setCfgNavActive` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 118 | gotoConfigGroup 超时滚过以后，读完不再滚一次 | 改写* | `gotoConfigGroup` `scrollToConfigGroup` `setCfgNavActive` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 119 | 分组按钮包在按钮条里 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 120 | 按钮条吸顶、带底色、让开 --cfg-top | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 121 | 跳转落点让开 --cfg-top 和按钮条 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 122 | 设置页底下垫了空白（宽屏、窄屏各一条） | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 123 | 进设置页时先量偏移、再按当前位置亮按钮 | 文本 |  | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 124 | syncCfgOffsets 顶栏不吸顶（宽屏）--cfg-top 写 0 | 改写 | `syncCfgOffsets` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 125 | syncCfgOffsets 设置页没显示、量不到按钮条时不写 --cfg-bar | 改写* | `syncCfgOffsets` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 126 | syncCfgOffsets 顶栏吸顶（窄屏）--cfg-top 写它的高度 | 改写 | `syncCfgOffsets` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 127 | syncCfgOffsets 按钮折成两行时 --cfg-bar 写按钮条的实际高度 | 改写* | `syncCfgOffsets` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 128 | spyConfigGroups 刚跳到数据库（落点在线内）亮数据库 | 改写 | `spyConfigGroups` `setCfgNavActive` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 129 | spyConfigGroups 数据库还差 1px 没到线，亮通用 | 改写 | `spyConfigGroups` `setCfgNavActive` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 130 | spyConfigGroups 谁都没到线时亮第一组 | 改写 | `spyConfigGroups` `setCfgNavActive` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 131 | spyConfigGroups 后端还占着按钮条下面时亮后端 | 改写 | `spyConfigGroups` `setCfgNavActive` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 132 | spyConfigGroups 滚到底亮最后一组 | 改写 | `spyConfigGroups` `setCfgNavActive` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 133 | spyConfigGroups 跳转刚发生的那一会儿不改按钮 | 改写 | `spyConfigGroups` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 134 | spyConfigGroups 不在设置页时不动 | 改写 | `spyConfigGroups` | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 135 | loadConfig 一开始就记下「正在读」 | 改写 | `loadConfig` `syncCfgOffsets` `spyConfigGroups` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 136 | loadConfig 没读回来时跳转等着 | 改写 | `gotoConfigGroup` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 137 | loadConfig 读回来以后先摆提示框、再滚 | 改写 | `renderConfigNameLock` `scrollToConfigGroup` `setCfgNavActive` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 138 | loadConfig 读完清掉「正在读」 | 改写* | `renderConfigNameLock` `scrollToConfigGroup` `setCfgNavActive` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 139 | loadConfig 读取失败也放行等着的跳转 | 改写 | `loadConfig` `syncCfgOffsets` `spyConfigGroups` 等 6 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 140 | loadConfig 读取失败也清掉「正在读」 | 改写* | `loadConfig` `syncCfgOffsets` `spyConfigGroups` 等 6 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 141 | loadConfig 读取失败照旧报错 | 改写* | `loadConfig` `syncCfgOffsets` `spyConfigGroups` 等 6 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 142 | loadConfig 前一次读完、后一次还在读：记着的是后一次，跳转接着等 | 改写 | `loadConfig` `syncCfgOffsets` `spyConfigGroups` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 143 | loadConfig 最后一次读完才滚 | 改写 | `renderConfigNameLock` `scrollToConfigGroup` `setCfgNavActive` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 144 | loadConfig 都读完以后「正在读」清掉 | 改写* | `renderConfigNameLock` `scrollToConfigGroup` `setCfgNavActive` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 145 | saveConfigOnly 先写端口与库配置再写工程参数并跑自检 | 改写 | `saveConfigOnly` `sitePortsClashNow` `loadConfig` 等 6 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 146 | 只保存成功、重新读取完以后，「已保存」的提示还在 | 改写* | `saveConfigOnly` `sitePortsClashNow` `loadConfig` 等 6 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 147 | 只保存后的那次重新读取读完了（「正在读」已清掉） | 改写* | `saveConfigOnly` `sitePortsClashNow` `loadConfig` 等 6 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 148 | saveConfigOnly 房间开关并进 services 请求体 | 改写 | `saveConfigOnly` `sitePortsClashNow` `loadConfig` 等 6 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 149 | saveConfigOnly 改了房间设置：说清什么时候生效 | 文本 |  | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 150 | saveConfigOnly 房间填错：报错、不写 | 改写 | `saveConfigOnly` | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 151 | 平时读取成功照旧清掉提示 | 改写 | `loadConfig` `syncCfgOffsets` `spyConfigGroups` 等 4 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 152 | isLocalServiceRunning 远程数据库 pid=0 不算本机运行 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 153 | isLocalServiceRunning 本机数据库 pid>0 算运行 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 154 | isLocalServiceRunning 本机后端 state=ok 算运行 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 155 | consumeUrlHashToken 解码并保存令牌 | 改写 | `consumeUrlHashToken` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 156 | consumeUrlHashToken 擦除地址栏 token 并保留其他 hash 参数 | 改写* | `consumeUrlHashToken` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 157 | buildSvcPushHeaders 无 release.json 且免密钥时直接放行不索要密钥 | 改写 | `buildSvcPushHeaders` `buildUpgradeUseHeaders` | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例；升级状态由用例直接给，重画次数从 upgradeStore 的 probe 读） | 已移植 |
| 158 | buildSvcPushHeaders managed=true 且缺 upgrade.key 时明确提示原因 | 改写 | `buildSvcPushHeaders` `buildUpgradeUseHeaders` | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例；升级状态由用例直接给，重画次数从 upgradeStore 的 probe 读） | 已移植 |
| 159 | validateProjectAndPorts 允许含反斜杠与双引号的数据库口令 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 160 | validateProjectAndPorts 拒绝含控制字符的数据库口令 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 161 | validateProjectAndPorts 端口不在 1 到 65535：rs-server 后面空一格 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 162 | validateProjectAndPorts 端口不在 1 到 65535：汉字的名字贴着写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 163 | validateProjectAndPorts 两个服务同一个端口：rs-server 在句中，两边都空 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 164 | validateProjectAndPorts 两个服务同一个端口：rs-server 在句首，只空后面 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 165 | validateProjectAndPorts 两个服务同一个端口：都是汉字的名字 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 166 | validateProjectAndPorts 在保护名单里：rs-server | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 167 | validateProjectAndPorts 在保护名单里：汉字的名字 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 168 | roomKeywordsParse 逗号分号空白都算分隔、去空去重 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 169 | roomKeywordsError 合规是空串 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 170 | roomKeywordsError 一个不填 / 太长 / 带引号 / 带反斜杠 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 171 | roomNounError 合法与非法节点类型 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 172 | roomPanelDepthError 合法与非法面板层数 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 173 | roomNameRuleError 合法与非法正则 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 174 | roomsUpdate 没改：开关照写、关键字不写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 175 | roomsUpdate 关掉房间 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 176 | roomsUpdate 改了关键字 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 177 | roomsUpdate 开着却清空关键字：报错、什么都不写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 178 | roomsUpdate 关着清空关键字：关键字不写、不算错 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 179 | roomsUpdate 本来就不知道关键字、也没填：不算错 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 180 | roomsUpdate 携带自定义房间规则与提取正则 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 181 | roomsUpdate 携带自定义房间规则 changed=true | 文本 |  | `web-vue/tests/stores/configStore.test.ts`（同名用例，滚到哪一组由用例登记的假 layout 记下） | 已移植 |
| 182 | b-body.html 房间页与设置页均提供两种预设模式按钮 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例，挂真的 `ConfigView`，量不到的尺寸由用例给） | 已移植 |
| 183 | roomsConfigNote 关着 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 184 | roomsConfigNote 开着、后端报了现行规则 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 185 | roomsConfigNote 开着、后端没报 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 186 | renderReleaseHistoryHtml 展示版本变迁与结果 | 改写 | `renderReleaseHistoryHtml` | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例；升级状态由用例直接给，重画次数从 upgradeStore 的 probe 读） | 已移植 |
| 187 | b-body.html 提供 #i-upgrade 升级图标符号 | 文本 |  | 留在 `web-unit.js`：查的是旧 b-body.html 里有没有这个图标符号；新页面的样式和图标由 sync-styles.mjs 保证和旧文件逐字节相同（npm run styles:check），不另写用例 | 不动 |
| 188 | a-head.html 定义 .ver-up-btn 与单行省略 .ver-sub | 文本 |  | 留在 `web-unit.js`：查的是旧 a-head.html 里的样式文本；新页面的样式和图标由 sync-styles.mjs 保证和旧文件逐字节相同（npm run styles:check），不另写用例 | 不动 |
| 189 | database 版本提纯：主版本 2.1.4 + 构建号归副行 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 190 | database 悬停提示保留完整原始版本串 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 191 | backend 版本去重：不重复 0.1.46+ 且收敛超长构建串 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 192 | backend 悬停提示保留完整 build_id | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 193 | rs_server 版本去重：主副行不再重复 7a07673-dirty | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 194 | rs_server 运行中 0.2 对磁盘 0.2.0 算同一版：不报待重启，主版本显示 0.2.0 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 195 | rs_server 磁盘换成 0.3.0 仍报待重启 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 196 | sameServiceVersion 只对纯数字版本按共有段数比 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 197 | extractExeMetaFromChunk 标记在块尾被截断时不认 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 198 | extractExeMetaFromChunk 认出 rs-server-version=0.2.0 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 199 | extractExeMetaFromChunk 认出 rs-server-commit=40555b1 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 200 | extractExeMetaFromChunk 不认空的、截断的、大写的、带别的后缀的提交号 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 201 | extractExeMetaFromChunk 后端构建号不挑形状：build.rs 缺省、旧发版脚本的 +release.、旧补丁脚本的 +patch.、隔 NUL 的 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 202 | compactServiceBuildTag 旧发版脚本的 +release. 也收成提交号，+patch. 没有提交号照原样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 203 | artifactBuildText 构建号优先，没有给提交号，都没有给 -- | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 204 | artifactTimeText 编译时间优先，都过 fmtDateTime | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 205 | syncUpgradeModalRunState 服务起来了重画一次；状态没变、弹窗关着、整包页签都不重画 | 改写 | `renderUpgradeModal` `syncUpgradeModalRunState` | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例；升级状态由用例直接给，重画次数从 upgradeStore 的 probe 读） | 已移植 |
| 206 | frontend 版本提纯：剥离中文/英文括号（nginx）且不重复 0.2.11 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 207 | 常态（已安装且无差异）不展示升级图标，保持干净版本号 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 208 | 可升级差异态渲染带升级图标的胶囊且不重复并排两个升级按钮 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 209 | 版本一致态仅渲染安静「一致」胶囊，不展示升级图标 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 210 | 候选包版本低于当前线上时不展示向上升级图标 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 211 | 仅有备份时展示「可回滚」胶囊，不额外展示升级图标 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 212 | 本机运行版本与磁盘版本不一致时显示「待重启」胶囊且不挂升级图标 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 213 | 远程数据库 pid=0 时不误报本机「待重启」 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 214 | 未安装需要首次部署时显示 —、未安装及带 #i-upgrade 的首次部署按钮 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 215 | 缺令牌/离线态时未安装行的升级图标置 aria-disabled 且提示需要访问令牌 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 216 | i-init.js 对 aria-disabled="true" 的 [data-up] 点击做拦截 | 文本 |  | `web-vue/tests/components/overview.test.ts`（用例「置灰的版本标签（aria-disabled）点了不动；没置灰的点了打开「版本与升级」弹窗，停在这个服务」。旧断言查 i-init.js 源码里有没有拦截那一行，这里查点了以后的行为） | 已移植 |
| 217 | 不给版本信息和对比（看着别的站点）：只写运行版本，没有升级、回滚、对比的标签 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 218 | c2-status.js 的服务行在别的站点上这样画版本格 | 文本 |  | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 219 | 本机视角仅有 1 台远端服务器时自动配对为待升级服 | 改签名 | `resolveEffectivePeerServer` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 220 | 远端待升级服务器视角默认自动对比本机面板 | 改签名 | `resolveEffectivePeerServer` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 221 | 显式选不对比时返回 null | 改签名 | `resolveEffectivePeerServer` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 222 | 本机对比待升级服：主行显示 0.1.46 + 胶囊「待升级服 0.1.44」不重复自身版本 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 223 | 本机对比待升级服：第二行单行内嵌目标服地址、版本号、构建号与短哈希 | 改写* | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 224 | 远端服对比本机：主行显示 0.1.44 + 胶囊「本机 → 0.1.46」 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 225 | 远端服对比本机：第二行内嵌本机版本号与构建摘要 | 改写* | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 226 | 同版本号不同哈希时胶囊显式列出目标服短哈希 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 227 | 服务端暂存包无 label 时胶囊显示「待推 → 0.2.12」且单行合并详情 | 改写 | `renderServiceVersionCell` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 228 | 升级弹窗顶部包含目标服务器与对比参考对称确认栏 | 文本 |  | `web-vue/tests/components/upgrade.test.ts`（同名用例；旧断言查页面骨架的源码，这里挂真的 `UpgradeModal` 查画出来的标记） | 已移植 |
| 229 | fmtBytesWithDelta 显式标注正负体积差值 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 230 | encodeSiteSharePayload 生成客户机 #import= 链接与 aios-site:// 口令 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 231 | parseSiteShareInput 往返无损还原多站点中文名称、备注与特殊字符令牌 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 232 | parseSiteShareInput 支持 aios-site:// 通用分享口令 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 233 | 取消勾选包含令牌时导出串完全剥离 token | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 234 | parseSiteShareInput 兼容单台服务器直连 #token= 链接 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 235 | parseSiteShareInput 兼容多行 IP:端口 [令牌] [别名] 快捷输入 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 236 | parseSiteShareInput 严格拒绝非 http(s) 与双斜杠伪造地址 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 237 | consumeUrlHashImport 提取分享站点并第一时间擦除地址栏 #import 保留其余参数 | 改写 | `consumeUrlHashImport` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 238 | maskTokenPreview 脱敏展示令牌尾号不裸露完整明文 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 239 | isLoopbackOriginOrHost 准确识别回环地址与局域网地址 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 240 | planSiteShareMerge 识别本机自身、保留本地已有令牌且标记新增站点 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 241 | analyzeLocalSingleFile 标记跨 2 MB 分块也认出来 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 242 | analyzeLocalSingleFile 提交号标记跨分块也认出，构建一栏给 rs-server <提交号> | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 243 | analyzeLocalSingleFile 本地文件时间留带时区的 ISO，显示时再换成本地时间 | 照搬* |  | 留在 `web-unit.js` | 不动 |

## 段 9（M2）房间卡片（c2-status.js 的 room* 一组）：和桌面版 deploy-dash/src/model.rs 里 room_tests 是同一组期望值

`web-unit.js` 第 953 行起，98 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 244 | roomPhaseWord 清理旧数据 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 245 | roomPhaseWord 重新生成面板 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 246 | roomPhaseWord 原有的阶段词不变 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 247 | roomPhaseWord 不认识的照原样、空的是空 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 248 | roomClock 回执里的时刻 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 249 | roomClock 认不出来就原样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 250 | roomTook 不到一秒 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 251 | roomTook 分秒 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 252 | roomDur 秒 / 小时 / 天 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 253 | roomNum 千分位 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 254 | roomProgressText 库 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 255 | roomProgressText 块 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 256 | roomProgressText 网格 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 257 | roomProgressText 清理阶段不报数、还没有总数是空 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 258 | roomReinitResult 做成的一句 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 259 | roomReinitHeadline 做成 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 260 | roomReinitHint 做成的没有提示 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 261 | roomReinitResult 重启后补齐：用时取补齐那一节 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 262 | roomReinitHeadline 重启后补齐 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 263 | roomReinitResult 只补收尾的不写「重算 0 个库」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 264 | roomReinitHeadline 失败写停在哪一步 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 265 | roomReinitHint 失败：清掉了没补齐 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 266 | roomReinitHint 清掉旧数据之前就停了 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 267 | roomReinitHint 停在清理这一步、没清成 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 268 | roomReinitHeadline 被中断的不写停在哪一步 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 269 | roomReinitHint 被中断 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 270 | roomReinitHeadline 正在补齐 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 271 | roomReinitHint 正在补齐时不提示再执行一次 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 272 | roomReinitHint 补齐没做成点名原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 273 | roomReinitCompleting 没开张 / 开了张没结果 / 没做成 / 做成了 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 274 | roomBusy 各种情形 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 275 | roomView 逐库重算在飞：状态写着 ready 也按初始化中 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 276 | roomView 逐库重算在飞：标题带 x / y | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 277 | roomView 逐库重算在飞：当前阶段带单位 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 278 | roomView 回执还在进行中：模型刚装好的那一下也不显示已就绪 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 279 | roomView 回执进行中的那一行 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 280 | roomView 清理阶段没有数 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 281 | roomView 重新生成面板带块数 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 282 | roomView 重启后补齐中：按初始化中、不提示 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 283 | roomView 重启后补齐中：回执标题 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 284 | roomView 0 间房：不写「就绪 0 间房」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 285 | roomView 0 间房：三个数和现行规则 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 286 | roomFunnelText 没有规则时不写节点类型 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 287 | roomRuleText 多个关键字 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 288 | roomView 老后端 0 间房照原样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 289 | roomView 老后端没有说明、回执、提示 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 290 | roomView 就绪 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 291 | roomView 老后端装载中（不报数）照原样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 292 | roomView 有缺口照原样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 293 | roomView 未通过照原样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 294 | roomView 站点关了房间：灰色「已关闭」，写出原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 295 | roomView 失败回执：未通过 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 296 | roomView 失败回执：回执那句已经含着这个原因，不重复 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 297 | roomView 失败回执：标题、清理、原因 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 298 | roomView 失败回执：红色提示 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 299 | roomView 原因不是一回事：两句都留 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 300 | roomView 被中断：黄色提示 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 301 | roomView 做成的回执：摘要四行、没有提示 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 302 | renderRoom 进行中：状态词与色调 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 303 | renderRoom 进行中：标题与当前阶段 | 改写* | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 304 | renderRoom 进行中：回执那几行露出来 | 改写* | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 305 | renderRoom 进行中：没有提示、没有 0 间房说明 | 改写* | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 306 | renderRoom 进行中：别处发起的一趟在做，按钮置灰 | 改写* | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 307 | renderRoom 进行中：本面板的任务在跑 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 308 | renderRoom 被中断：黄色提示露出来 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 309 | renderRoom 被中断：状态照健康接口、按钮可点 | 改写* | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 310 | renderRoom 失败：红色提示、原因在回执里 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 311 | renderRoom 0 间房：状态词、标题、说明两行 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 312 | renderRoom 0 间房：上一次的提示和回执收起来 | 改写* | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 313 | renderRoom 读不到回执（老后端）：和以前一样 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 314 | renderRoom 读不到回执（老后端）：新加的三行都收着 | 改写* | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 315 | renderRoom 后端没在跑：按钮置灰 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 316 | renderRoom 站点关了房间：原因灰字、按钮置灰并说去哪儿打开 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 317 | renderRoom 后端不支持房间：按钮置灰 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 318 | renderRoom 健康接口没报房间模型 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 319 | renderRoom 健康接口没报房间模型：上一次的回执和提示收起来 | 改写* | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 320 | renderRoom 还没有状态 | 改写 | `renderRoom` `setRoomLines` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 321 | roomGateText 回执进行中、状态写着 ready：挡 | 改写 | `roomGateText` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例，测 `domain/dbnums.js` 的 `roomGateText(b, allow)`） | 已移植 |
| 322 | roomGateText 重启后补齐中盖过有缺口 | 改写 | `roomGateText` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例，测 `domain/dbnums.js` 的 `roomGateText(b, allow)`） | 已移植 |
| 323 | roomGateText 回执进行中盖过未通过 | 改写 | `roomGateText` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例，测 `domain/dbnums.js` 的 `roomGateText(b, allow)`） | 已移植 |
| 324 | roomGateText 有缺口没勾确认 | 改写 | `roomGateText` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例，测 `domain/dbnums.js` 的 `roomGateText(b, allow)`） | 已移植 |
| 325 | roomGateText 有缺口勾了确认 | 改写 | `roomGateText` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例，测 `domain/dbnums.js` 的 `roomGateText(b, allow)`） | 已移植 |
| 326 | roomGateText 就绪、回执做成：放行 | 改写 | `roomGateText` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例，测 `domain/dbnums.js` 的 `roomGateText(b, allow)`） | 已移植 |
| 327 | roomGateText 老后端没报房间状态：放行 | 改写 | `roomGateText` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例，测 `domain/dbnums.js` 的 `roomGateText(b, allow)`） | 已移植 |
| 328 | roomGateText 还没有状态：放行 | 改写 | `roomGateText` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例，测 `domain/dbnums.js` 的 `roomGateText(b, allow)`） | 已移植 |
| 329 | syncRoomGate 回执进行中：门禁露出、不标红、没有忽略缺口的勾、两个按钮都收住 | 改写 | `syncRoomGate` `syncDbnumSel` `roomGateText` | `web-vue/tests/components/dbnums.test.ts`（同名用例） | 已移植 |
| 330 | syncRoomGate 做完了：门禁自己收起、生成按钮恢复 | 改写 | `syncRoomGate` `syncDbnumSel` `roomGateText` | `web-vue/tests/components/dbnums.test.ts`（同名用例） | 已移植 |
| 331 | syncRoomGate 房间这几样没变：不动页面 | 改写 | `syncRoomGate` | `web-vue/tests/components/dbnums.test.ts`（同名用例） | 已移植 |
| 332 | syncRoomGate 变成未通过：标红 | 改写 | `syncRoomGate` `syncDbnumSel` `roomGateText` | `web-vue/tests/components/dbnums.test.ts`（同名用例） | 已移植 |
| 333 | syncRoomGate 变成有缺口：给出忽略缺口的勾 | 改写 | `syncRoomGate` `syncDbnumSel` `roomGateText` | `web-vue/tests/components/dbnums.test.ts`（同名用例） | 已移植 |
| 334 | syncRoomGate 站点关了房间：不挡生成、说明改成不算房间 | 改写 | `syncRoomGate` `syncDbnumSel` `roomGateText` | `web-vue/tests/components/dbnums.test.ts`（同名用例） | 已移植 |
| 335 | syncRoomGate 没有状态了：门禁收起 | 改写 | `syncRoomGate` `syncDbnumSel` `roomGateText` | `web-vue/tests/components/dbnums.test.ts`（同名用例） | 已移植 |
| 336 | jobFailText 重新初始化失败：直接用结果句 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 337 | jobFailText 重新初始化被中断：直接用结果句 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 338 | jobFailText 重新初始化没做全：直接用结果句 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 339 | jobFailText 重新初始化的别的结果句：照旧套一层 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 340 | jobFailText 重新初始化没有结果句 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 341 | jobFailText 别的任务照旧 | 照搬 |  | 留在 `web-unit.js` | 不动 |

## 段 10（M3）「房间」页（d2-rooms.js，Spec 038）：整份文件载进来。纯函数直接测；取数、过期与自动重读用假的请求和假的页面元素测

`web-unit.js` 第 1225 行起，214 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 342 | 房间搜索 房间号，不分大小写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 343 | 房间搜索 名称的子串 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 344 | 房间搜索 编号的子串 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 345 | 房间搜索 库号 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 346 | 房间搜索 空词和只有空白都全中 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 347 | 房间搜索 两头的空白不算 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 348 | 房间搜索 对不上的词一行不剩 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 349 | 房间搜索 读不出库号的行不会被「未知」「null」搜中 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 350 | 按库筛 一个库 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 351 | 按库筛 多选，含「未知」一项 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 352 | 按库筛 一项不选就是不筛 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 353 | 只看无构件 只留构件数是 0 的，读不出的不算 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 354 | 三样叠加 搜索 + 按库 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 355 | 三样叠加 搜索 + 按库 + 只看无构件 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 356 | 房间号自然序 plant3d-web 那组例子：R43 < R143 < R432，字母段字典序 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 357 | 房间号自然序 plant-ui 那组例子 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 358 | 房间号自然序 R2 < R10，字母不分大小写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 359 | 房间号自然序 同号按名称、再按编号，没有名称的在前 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 360 | 房间号自然序 后端给的次序打乱了也排得回来 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 361 | 房间清单 收到时行的次序不动（还是后端给的次序），名次记在行上 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 362 | 排序 房间号正向 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 363 | 排序 房间号反向 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 364 | 排序 所在库正向：读不出库号的在最后，同库按房间号 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 365 | 排序 所在库反向：读不出的仍在最后，同库仍按房间号正向 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 366 | 排序 面板数正向 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 367 | 排序 面板数反向 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 368 | 排序 构件数正向：读不出的在最后 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 369 | 排序 构件数反向：读不出的仍在最后 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 370 | 排序 相等的按房间号自然序，反向时这一段也不倒 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 371 | 排序 不改动原来的数组 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 372 | 摘要 四个数（共 / 有构件 / 无构件 / 未知） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 373 | 摘要 一句话 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 374 | 摘要 没有读不出的就不写那一段 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 375 | 摘要 一间都读不出时不写「有构件 0 间 · 无构件 0 间」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 376 | 摘要 0 间房 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 377 | 库选项 去重、带间数、「未知」在最后 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 378 | 库选项 按库号的数值升序（不是按字面） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 379 | 库选项 清单是空的就没有选项 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 380 | 构件数一格 数 / 0 / 读不出 / 没数出来 / 后端不给 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 381 | 房间行 读不出的库号、构件数是 null，不拿 0 顶 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 382 | 清单答复 规整后的几样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 383 | 清单答复 不认识的 state 记成 other，不带清单，时刻用网页收到的时刻 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 384 | 清单答复 读不出时没有清单、欠账是「不知道」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 385 | 清单答复 不认识的 counts 当 unknown | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 386 | 清单答复 欠账是 null 就照实记成「不知道」，不当成「没有」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 387 | 说明 后端没有运行 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 388 | 说明 一趟重新初始化在跑 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 389 | 说明 其它初始化中，带后端给的原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 390 | 说明 初始化中，原因就是主句的前半句时不重复写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 391 | 说明 未通过，带原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 392 | 说明 不支持房间计算，带原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 393 | 说明 房间计算没有启用，带原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 394 | 说明 读取出错，给「重试」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 395 | 说明 后端太旧 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 396 | 说明 面板服务太旧 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 397 | 说明 数据来源不提供，带原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 398 | 说明 不认识的结果：读不到房间清单 + 原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 399 | 说明 有清单 / 还没读：没有这一条 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 400 | 旧清单 读取出错 / 请求没成 / 不认识的结果 / 后端没有运行 / 初始化中：留 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 401 | 旧清单 未通过 / 不支持 / 没启用 / 后端太旧 / 面板服务太旧 / 数据来源不提供：不留 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 402 | 过期判定 两个代号都有又不一样才算 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 403 | 当前状态 还没有状态 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 404 | 当前状态 就绪 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 405 | 当前状态 后端没在跑 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 406 | 当前状态 进程在、检查还没通过也算在跑（和面板服务同一个判据） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 407 | 当前状态 装载中 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 408 | 当前状态 一趟重新初始化在跑 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 409 | 当前状态 后端重启后在补齐 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 410 | 情形 还没读 / 有清单 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 411 | 情形 状态说后端没在跑：不管上次读到什么 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 412 | 情形 状态说在重新初始化：盖过上次读到的清单 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 413 | 情形 状态说在装载：原因只在上次读到的也是初始化中时带上 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 414 | 情形 没有状态时照上次读到的 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 415 | 情形 面板服务太旧盖过别的 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 416 | 房间页 就绪：行按房间号排、摘要、欠账提示，不标过期、不写「匹配」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 417 | 房间页 搜索：收窄并写「匹配 x / N 间」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 418 | 房间页 搜索后一行不剩：表还在（里面写「没有符合的房间」） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 419 | 房间页 按库 + 只看无构件 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 420 | 房间页 选中的库不在这份清单里：不算数 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 421 | 房间页 按构件数反向 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 422 | 后端不给构件数 「只看无构件」不算数、按构件数排序退回按房间号，清单照常 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 423 | 后端不给构件数 搜索、按库排序照常，构件数一格写「—」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 424 | 构件数没数出来：说明区写原因，那一格写「未知」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 425 | 构件数未知又没给原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 426 | 欠账读不出来 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 427 | 欠账 库号升序列出 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 428 | 没有欠账：没有这一条 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 429 | 房间模型有缺口：清单照常，带上后端给的那句 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 430 | 0 间房：写「没有符合规则的房间」和三个数、现行规则，不画空表 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 431 | 0 间房：状态里没有三个数就只写那一句 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 432 | 读取出错：旧清单留着并写明读取时间，给「重试」，不标过期 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 433 | 重新初始化在跑：那句话，旧清单留着并标「已过期」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 434 | 其它初始化中：带后端给的原因，旧清单标「已过期」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 435 | 后端没有运行：那句话，旧清单留着（不标过期） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 436 | 重新初始化在跑、手里那份是 0 间：下面没有表，不写「下面是…读到的清单」，读取时间在摘要里 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 437 | 房间模型换代了：清单标「已过期」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 438 | 状态里没有代号（老后端）：不比，不标过期 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 439 | 未通过：只写原因，没有清单、没有表 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 440 | 头一次在读：写「正在读取…」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 441 | 有清单时再读：清单还在，摘要后面写「正在读取…」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 442 | 还没读过：什么都不写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 443 | SC-005 后端停止 / 初始化中 / 未通过 / 0 间房：四句各是各的 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 444 | SC-005 四句都不空、两两不同，四种情形都不画空表 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 445 | 房间行 名称为空、库号读不出写「—」 | 改写 | `roomsRowHtml` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的页面看画出来的标记） | 已移植 |
| 446 | 房间行 构件数读不出写「未知」、是 0 就写 0 | 改写 | `roomsRowHtml` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的页面看画出来的标记） | 已移植 |
| 447 | 房间行 文字要转义 | 改写 | `roomsRowHtml` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的页面看画出来的标记） | 已移植 |
| 448 | 说明区的一条 色调、转义、「重试」、另起一行的话 | 改写 | `roomsNoteHtml` | `web-vue/tests/components/rooms.test.ts`（同名用例；旧页面内联的 onclick 换成点一下「重试」看发出的请求） | 已移植 |
| 449 | 房间页 构件数的口径写在页面上（列头的注） | 文本 |  | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的页面看画出来的标记） | 已移植 |
| 450 | 房间页 页签排在「设计库」后面 | 文本 |  | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的页面看画出来的标记） | 已移植 |
| 451 | 房间卡片 房间数那一段是按钮，点了到「房间」页 | 文本 |  | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的页面看画出来的标记） | 已移植 |
| 452 | 5000 行 筛选加排序（整页算一遍）最慢的一次不超过 200 毫秒 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 453 | 5000 行 收到清单时规整并排名次不超过 1000 毫秒 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 454 | loadRooms 进页：发一次请求、不带 fresh，页面先写「正在读取…」 | 改写 | `enterRooms` `loadRooms` `renderRooms` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 455 | loadRooms 读成：5 行、摘要、欠账提示，表露出来 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 456 | loadRooms 读成：表上方写着构件数的口径 | 改写* | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 457 | 搜索后没有行：表里写「没有符合的房间」，旁边写「匹配 0 / 5 间」 | 改写 | `renderRooms` `roomsNoteHtml` `roomsPaintBody` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 458 | loadRooms 刷新：带 fresh=1；读的时候旧清单还在，摘要后面写「正在读取…」 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 459 | loadRooms 读取出错：写原因、给「重试」，旧清单留着并写明读取时间 | 改写 | `errWhy` `roomsTake` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 460 | loadRooms 连不上面板服务：照实写，旧清单还在 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 461 | 后端不给构件数：列头旁的说明露出，两项功能停用，行照常、按房间号排，构件数一列全是「—」 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 8 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 462 | 后端不给构件数：表上方不写构件数的口径（没有数可说） | 改写* | `loadRooms` `renderRooms` `roomsNoteHtml` 等 8 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 463 | loadRooms 未通过：只写原因，旧清单不留、表收起来、表里没有行 | 改写 | `loadRooms` `renderRooms` `roomsRowHtml` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 464 | loadRooms 后端没有房间清单接口 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 465 | loadRooms 老的面板服务没有这个端点（404） | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 466 | loadRooms 能力表里没有 rooms：不发请求，直接写那句话 | 改写 | `resetRooms` `renderRooms` `roomsPaintBody` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 467 | loadRooms 401：这一页不改口（令牌的事由现有逻辑管） | 改写 | `resetRooms` `renderRooms` `roomsPaintBody` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 468 | loadRooms 连着发两次：只认后发的那次，先发的晚到也不盖 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 8 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 469 | loadRooms 不认识的结果：读不到房间清单 + 原因 + 重试，旧清单留着 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 470 | loadRooms 答复读不懂：照实写，不卡在「正在读取」 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 471 | resetRooms 清单、按库筛选、只看无构件清掉，页面上没有上一台的行，排序留着 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 472 | 切换服务器 上一台的答复晚到：丢掉，页面上没有它的行，这一台的读取还在等 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 4 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 473 | 切换服务器 这一台的答复：照常显示，请求发给的是这一台 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 474 | syncRoomsView 还没读过这一页：状态来了不读、也不记标记 | 改写 | `resetRooms` `renderRooms` `roomsPaintBody` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 475 | syncRoomsView 进页读到的代号和状态一致：就读这一次（不带 fresh），不标过期 | 改写 | `enterRooms` `loadRooms` `renderRooms` 等 9 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 476 | syncRoomsView 和这一页有关的几样没变：不读、不动页面 | 改写 | `syncRoomsView` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 477 | syncRoomsView 一趟重新初始化在跑：不读，写「完成后自动更新」，旧清单留着并标「已过期」 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 478 | syncRoomsView 在忙期间代号变了也不读 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 479 | syncRoomsView 忙转闲：读一次，要新的（fresh=1） | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 480 | syncRoomsView 读回来代号对上了：不再读，过期标记收起，行换成新的 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 481 | syncRoomsView 换代了（没看到忙的那一段）：标「已过期」并读一次 | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 482 | syncRoomsView 读回来代号还不等：不再自动读（不打转），过期标记留着 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 483 | syncRoomsView 同一个代号只自动读一次：状态再变也不读 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 484 | syncRoomsView 代号又变了：再读一次 | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 485 | syncRoomsView 不在这一页：不读，只记「该重读」 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 486 | syncRoomsView 进页：读一份新的（fresh=1），标记放下 | 改写 | `enterRooms` `loadRooms` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 487 | syncRoomsView 后端停了：不读，写「后端没有运行」，旧清单留着、不标过期 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 488 | syncRoomsView 后端起来了、房间模型在装载：不读，写「房间模型正在初始化」 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 489 | syncRoomsView 装载完（代号没变）：也读一次 | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 490 | syncRoomsView 状态没了：不读，照上次读到的显示 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 491 | 读到「后端没有运行」：旧清单留着 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 492 | syncRoomsView 上次读到「后端没有运行」，状态说它起来了：读一次 | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 493 | syncRoomsView 读取出错之后状态没变：不自动重试，等手动「重试」 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 9 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 494 | 切换服务器 自动重读的答复晚到：丢掉 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 10 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 495 | 切换服务器 新服务器的状态来了、进页那次还在读：不另发 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 496 | 切换服务器 新服务器的清单：一行，不标过期，没有多读 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 497 | syncRoomsView 进页那次停在 401：状态通了补读一次（不带 fresh） | 改写 | `resetRooms` `renderRooms` `roomsPaintBody` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 498 | syncRoomsView 补读回来：照常显示 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 499 | 分批画 几行的清单一次写完，不排后面的活 | 改写* | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 500 | 分批画 1000 行：先写进去 300 行，排了一次补画；摘要按整份清单算 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 9 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 501 | 分批画 补一批：700 行，接着排下一批 | 改写 | `roomsAfterPaint` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 502 | 分批画 补到一半、内容没变又画一次：不动，不重新排 | 改写 | `renderRooms` `roomsNoteHtml` `roomsRowHtml` 等 4 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 503 | 分批画 补完：1000 行，不再排 | 改写* | `renderRooms` `roomsNoteHtml` `roomsRowHtml` 等 4 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 504 | 分批画 换了排序：又从头一批 300 行起，排在最前的是 R1000 | 改写 | `renderRooms` `roomsNoteHtml` `roomsRowHtml` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 505 | 分批画 补到一半换了搜索词：表里只有新的 12 行，不另排 | 改写 | `renderRooms` `roomsNoteHtml` `roomsRowHtml` 等 4 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 506 | 分批画 旧的那一轮轮到了：不再往表里补 | 改写* | `renderRooms` `roomsNoteHtml` `roomsRowHtml` 等 4 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 507 | 分批画 内容和条件都没变又画一次：滚动位置不动 | 改写 | `renderRooms` `roomsNoteHtml` `roomsRowHtml` 等 4 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 508 | 分批画 换了条件（清掉搜索词）：表滚回顶上，头一批还是 300 行 | 改写 | `renderRooms` `roomsNoteHtml` `roomsRowHtml` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 509 | 分批画 补完 1000 行 | 改写 | `roomsAfterPaint` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 510 | 分批画 条件没变、清单读了新的：滚动位置不动，头一批写到眼下看着的那一行 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 9 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 511 | 分批画 接着补一批：999 行，还排着一批 | 改写 | `roomsAfterPaint` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 512 | 分批画 切换服务器：表清空 | 改写 | `resetRooms` `renderRooms` `roomsPaintBody` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 513 | 分批画 切换服务器：排着的那一批轮到了也不往表里写 | 改写* | `resetRooms` `renderRooms` `roomsPaintBody` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 514 | 停过又起来 铺垫：进页读一次、忙转闲自动读一次，这个代号记成自动读过 | 改写 | `resetRooms` `renderRooms` `roomsPaintBody` 等 11 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 515 | 停过又起来 停着的时候点刷新：写「后端没有运行」，旧清单留着 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 8 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 516 | 停过又起来 进程起来了、还没报房间状态：先不读（读了也是「没有运行」） | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 517 | 停过又起来 报出房间状态（没看到忙的那一段、代号没变、这个代号自动读过）：读一次，要新的 | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 518 | 停过又起来 读回来：「后端没有运行」那句话没有了，清单照常，不标过期 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 519 | 停过又起来 之后状态不变：不再读 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 520 | 停过又起来 起来以后在装载：不读，写「房间模型正在初始化」 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 521 | 停过又起来 中间看到了在忙：闲下来时一共只读一次（两个记号一起放下） | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 522 | 停过又起来 停着的时候没读过、代号没变：后端重启过，也读一份新的 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 8 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 523 | 停过又起来 不在这一页：不读，只记「该重读」 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 524 | 停过又起来 进页：读一份新的（fresh=1） | 改写 | `enterRooms` `loadRooms` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 525 | 停过又起来 起来以后房间是「已关闭」（报不出代号）：也读一次 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 8 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 526 | 停过又起来 读回来写的是房间没有启用，不是「后端没有运行」 | 改写 | `roomsTake` `renderRooms` `roomsNoteHtml` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 527 | 停过又起来 状态不变：不再读 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 528 | 停过又起来 切换服务器：「停过」的记号清掉 | 改写 | `resetRooms` `renderRooms` `roomsPaintBody` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 529 | 欠账清了 读到的清单带着欠账提示，只读了进页那一次 | 改写 | `resetRooms` `renderRooms` `roomsPaintBody` 等 11 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 530 | 欠账清了 欠着的库少了一个、还没清完：不读 | 改写 | `syncRoomsView` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 531 | 欠账清了 清完了（代号没变、没看到在忙）：读一次，要新的 | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 532 | 欠账清了 读回来：那句提示没有了，记号放下 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 533 | 欠账清了 之后状态不变：不再读 | 改写 | `syncRoomsView` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 534 | 欠账清了 清单读完以后才欠上（比如有库重新生成了模型）：不读 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 535 | 欠账清了 这批欠账也清完：读一次（构件数可能变了） | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 536 | 欠账清了 欠着的时候房间忙过一段、闲下来时也清完了：一共只读一次 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 8 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 537 | 欠账清了 欠着的时候后端停了、起来以后不欠了：一共只读一次 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 8 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 538 | 欠账清了 状态里暂时没有后端的健康信息（欠账数读成 0）：不当成清完了，不读 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 539 | 欠账清了 健康信息回来、还欠着：不读 | 改写 | `syncRoomsView` `roomsAutoRead` `renderRooms` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 540 | 欠账清了 这才清完：读一次 | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 541 | 欠账清了 不在这一页：不读，只记「该重读」 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 542 | 欠账清了 进页：读一份新的 | 改写 | `enterRooms` `loadRooms` `renderRooms` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 543 | 欠账清了 切换服务器：「欠过」的记号清掉 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 8 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 544 | 被状态推翻 读的那一下正赶上初始化（状态里没看到忙）：写「正在初始化」，不马上再读 | 改写 | `resetRooms` `renderRooms` `roomsPaintBody` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 545 | 被状态推翻 下一次状态说后端在跑、房间不在忙：那句话过时了，读一次，要新的 | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 546 | 被状态推翻 读回来还是「初始化中」、状态也没变：不再读（同一份状态只读一次） | 改写 | `roomsTake` `renderRooms` `roomsNoteHtml` 等 5 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 547 | 被状态推翻 状态变了一下（房间状态不同了）：再读一次 | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 548 | 被状态推翻 读成了：清单出来，那句话没有了，记号放下 | 改写 | `roomsTake` `roomsAutoRead` `renderRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 549 | 被状态推翻 刷新时面板服务答「后端没有运行」（状态里没看到它停）：照写，旧清单留着 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 550 | 被状态推翻 下一次状态说后端在跑、房间不在忙：读一次 | 改写 | `syncRoomsView` `roomsAutoRead` `loadRooms` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 551 | 被状态推翻 两边一直对不上：状态每变一次最多读一次，不来回读 | 改写 | `roomsTake` `renderRooms` `roomsNoteHtml` 等 8 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 552 | 被状态推翻 状态不再变：停下 | 改写 | `roomsTake` `renderRooms` `roomsNoteHtml` 等 6 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 553 | 被状态推翻 别的答复（未通过）不算被推翻：不读，记号放下 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 9 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 554 | 被状态推翻 不在这一页：不读，只记「该重读」 | 改写 | `loadRooms` `renderRooms` `roomsNoteHtml` 等 7 个 | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |
| 555 | 被状态推翻 切换服务器：记号清掉 | 改写 | `resetRooms` `renderRooms` `roomsPaintBody` | `web-vue/tests/components/rooms.test.ts`（同名用例，挂真的 `RoomsView` 和 `roomsStore`，请求和分批画由用例放行） | 已移植 |

## 段 11（M4）创建站点：「工程名称」「MDB 名称」右边的下拉框（GET /v1/e3d/projects、/v1/e3d/mdbs）

`web-unit.js` 第 1958 行起，35 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 556 | e3d 下拉 一开始不出 | 改写 | `resetSitePicks` `fillSitePick` `clearSiteMdbs` 等 4 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 557 | e3d 下拉 先列工程、再按工程子目录列 MDB | 改写 | `loadSiteProjects` `fillSitePick` `syncSiteProjectPick` 等 8 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 558 | e3d 下拉 工程选项带代码，子目录那个选中 | 改写* | `loadSiteProjects` `fillSitePick` `syncSiteProjectPick` 等 8 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 559 | e3d 下拉 根目录那行报找到几个 | 改写* | `loadSiteProjects` `fillSitePick` `syncSiteProjectPick` 等 8 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 560 | e3d 下拉 MDB 不分大小写对上 all | 改写* | `loadSiteProjects` `fillSitePick` `syncSiteProjectPick` 等 8 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 561 | e3d 下拉 选工程：填工程名称、清掉子目录、重列 MDB | 改写 | `pickSiteProject` `loadSiteMdbs` `clearSiteMdbs` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 562 | e3d 下拉 手填的 MDB 这个工程里没有：提示 | 改写* | `pickSiteProject` `loadSiteMdbs` `clearSiteMdbs` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 563 | e3d 下拉 清单里没有所填的 MDB：提交时算问题，说的是同一句；空着按 ALL 算 | 改写 | `siteMdbProblem` `siteProjectFolder` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 564 | e3d 下拉 选 MDB：填进输入框、提示变好 | 改写 | `pickSiteMdb` `syncSiteMdbPick` `siteProjectFolder` 等 4 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 565 | e3d 下拉 清单里有（不分大小写；到清单里对的时候不计前导斜杠）：不算问题 | 改写 | `siteMdbProblem` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 566 | e3d 下拉 MDB 多写了前导斜杠、去掉以后清单里有：当场报错、说出该写成什么；下拉框不跟着选中，留着给人点 | 改写 | `syncSiteMdbPick` `setSiteFieldMsg` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 567 | e3d 下拉 MDB 带斜杠时从下拉里点名字：填进输入框、提示变好 | 改写 | `pickSiteMdb` `syncSiteMdbPick` `siteProjectFolder` 等 4 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 568 | e3d 下拉 MDB 带斜杠、去掉以后清单里也没有：当场报错，请从下拉选 | 改写 | `syncSiteMdbPick` `setSiteFieldMsg` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 569 | e3d 下拉 MDB 中间带反斜杠：一样报错 | 改写 | `syncSiteMdbPick` `setSiteFieldMsg` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 570 | e3d 下拉 MDB 把斜杠去掉：提示变好 | 改写 | `syncSiteMdbPick` `siteProjectFolder` `setSiteFieldMsg` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 571 | e3d 下拉 改了子目录：工程下拉跟着选中 | 改写 | `onSiteProjectEdited` `syncSiteProjectPick` `siteProjectFolder` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 572 | e3d 下拉 晚到的旧答复不覆盖新的 | 改写 | `onSiteProjectEdited` `syncSiteProjectPick` `siteProjectFolder` 等 8 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 573 | e3d 下拉 老代理（404）：下拉框不出、不报错 | 改写 | `loadSiteProjects` `fillSitePick` `clearSiteMdbs` 等 5 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 574 | e3d 下拉 老代理（404）：没有清单，核对不了，提交时不算问题 | 改写 | `siteMdbProblem` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 575 | e3d 下拉 没有清单 MDB 多写了前导斜杠：当场报错、说出该写成什么 | 改写 | `syncSiteMdbPick` `setSiteFieldMsg` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 576 | e3d 下拉 没有清单 MDB 中间带斜杠：只说不能带 | 改写 | `syncSiteMdbPick` `setSiteFieldMsg` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 577 | e3d 下拉 没有清单 改了工程、还是读不到清单（404）：斜杠那句话还在 | 改写 | `onSiteProjectEdited` `syncSiteProjectPick` `siteProjectFolder` 等 8 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 578 | e3d 下拉 没有清单 把斜杠去掉：那句话收走 | 改写 | `syncSiteMdbPick` `setSiteFieldMsg` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 579 | e3d 下拉 根目录下没工程：提示填上一级 | 改写 | `loadSiteProjects` `fillSitePick` `syncSiteProjectPick` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 580 | e3d 下拉 根目录下没工程：不再读 MDB、MDB 那行不重复报错 | 改写* | `loadSiteProjects` `fillSitePick` `syncSiteProjectPick` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 581 | e3d 下拉 根目录下没工程、MDB 带斜杠：MDB 那行只说斜杠 | 改写 | `loadSiteProjects` `fillSitePick` `syncSiteProjectPick` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 582 | e3d 下拉 读 MDB 出错：照实报 | 改写 | `onSiteProjectEdited` `syncSiteProjectPick` `siteProjectFolder` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 583 | e3d 下拉 读 MDB 出错：核对不了，提交时不算问题 | 改写 | `siteMdbProblem` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 584 | e3d 下拉 读 MDB 出错后改了 MDB（不带斜杠）：报错那句话不动 | 改写 | `syncSiteMdbPick` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 585 | e3d 下拉 根目录不对（4xx）：根目录那行报错、不再读 MDB | 改写 | `loadSiteProjects` `fillSitePick` `setSiteFieldMsg` 等 5 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 586 | e3d 下拉 列工程超时：照样读所填工程的 MDB | 改写 | `loadSiteProjects` `fillSitePick` `setSiteFieldMsg` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 587 | e3d 下拉 根目录空着：不问、不出 | 改写 | `loadSiteProjects` `fillSitePick` `loadSiteMdbs` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 588 | e3d 下拉 根目录空着、MDB 带斜杠：不问，MDB 那行说斜杠 | 改写 | `loadSiteProjects` `fillSitePick` `loadSiteMdbs` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 589 | e3d 下拉 目标服务器地址不对：不问 | 改写 | `loadSiteProjects` `fillSitePick` `loadSiteMdbs` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |
| 590 | e3d 下拉 每个请求都指明默认站点（面板看着别的站点时也不改道） | 改写* | `loadSiteProjects` `fillSitePick` `loadSiteMdbs` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，发出去的请求按旧用例的写法记） | 已移植 |

## 段 12（M4）创建站点向导的闸门：还没配置过 → 首次配置；已有站点、那台的代理会管多个站点 → 新建站点；其余一律拦下

`web-unit.js` 第 2120 行起，17 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 591 | 站点闸门 还没配置过：放行，做首次配置 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 592 | 站点闸门 还没配置过、代理会管多个站点：还是先做首次配置 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 593 | 站点闸门 已有站点、代理会管多个站点：放行，新建站点 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 594 | 站点闸门 已有站点、能力表里没有 sites.v1：拦下 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 595 | 站点闸门 已有站点、能力表不是数组：拦下 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 596 | 站点闸门 状态读不懂、代理会管多个站点：照样不放行 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 597 | 站点闸门 已有站点：拦下，带出现有站点的名字 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 598 | 站点闸门 已有站点、工程名和 [stack] name 不同：名字用工程名（和顶栏、站点清单一致） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 599 | 站点闸门 已有站点但配置不合法：照样拦下 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 600 | 站点闸门 已有站点、没报名字：名字给空串 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 601 | 站点闸门 没取到状态 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 602 | 站点闸门 状态里没有 stack | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 603 | 站点闸门 stack 不是对象 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 604 | 站点闸门 first_run 缺失 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 605 | 站点闸门 first_run 是 null | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 606 | 站点闸门 first_run 是字符串 "true"：不当成布尔值 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 607 | 站点闸门 first_run 是数字 1：不当成布尔值 | 照搬 |  | 留在 `web-unit.js` | 不动 |

## 段 13（M4）创建站点向导按闸门分流：已有站点、代理又不会管多个站点的服务器，一个写请求都不发；会管的走新建站点（api 是假的，每个请求都记下来）

`web-unit.js` 第 2152 行起，102 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 608 | 防火墙规则名 带站点名 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 609 | 防火墙规则名 站点名里有命令行会另作解释的字符：不带站点名，改写后端端口 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 610 | 防火墙命令 放行后端、rs-server、前端三个端口，数据库端口不在里面 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 611 | 新建前的那段话 那台服务器没答文件夹和磁盘：只写端口、访问范围和结尾那句 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 612 | 表单里的服务设置 首次配置：数据库地址补成本机，站点名用工程名 | 改写 | `readSiteServices` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 613 | 表单里的服务设置 新建站点：没填的数据库三项不带，站点名不带 | 改写 | `readSiteServices` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 614 | 站点向导 网页片段里不再有 reset_work 和那个勾选框 | 改写* | `readSiteServices` | `web-vue/tests/stores/siteStore.test.ts`（同名用例；旧用例查旧网页片段，这里查新页面 `src/` 下的源码） | 已移植 |
| 615 | 站点向导 网页片段里不再有「站点名称」那一栏 | 改写* | `readSiteServices` | `web-vue/tests/stores/siteStore.test.ts`（同名用例；旧用例查旧网页片段，这里查新页面 `src/` 下的源码） | 已移植 |
| 616 | 站点向导 已有站点 打开：只读状态和能力表，不读它的配置 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 617 | 站点向导 已有站点 打开：出说明，表单不显示，不能提交 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 618 | 站点向导 已有站点 打开：说明写明哪台服务器、现有站点叫什么 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 619 | 站点向导 已有站点 打开：说的是那台的代理版本旧、升级后能再建，不说只能有一个 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 620 | 站点向导 已有站点 打开：标题和按钮还是原来的字 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 621 | 站点向导 已有站点 打开：是当前服务器，给「去设置」 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 622 | 站点向导 已有站点 打开：现有站点的值不进表单 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 623 | 站点向导 已有站点 硬提交：只读一次状态和能力表，写请求 0 次 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 624 | 站点向导 已有站点 硬提交：还是说明 | 改写* | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 625 | 站点向导 说明里的两个去处：设置页、连接或导入 | 改写 | `siteGateGoConfig` `closeSiteModal` `siteGateGoImport` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 626 | 站点向导 还没配置过 打开：读状态、读配置 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 627 | 站点向导 还没配置过 打开：数据库地址的占位提示是本机 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 628 | 站点向导 还没配置过 打开：表单照常、能提交，按配置填好 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 629 | 站点向导 换了目标直接提交：按那一台刚取到的状态判，写请求 0 次 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 630 | 站点向导 换了目标直接提交：说明写的是那一台，不给「去设置」 | 改写* | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 631 | 站点向导 连接已有站点的服务器：读到状态为止，不读配置 | 改写 | `connectSiteTarget` `getSiteTarget` `siteGateNow` 等 5 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 632 | 站点向导 连接已有站点的服务器：表单不回填、不能提交 | 改写* | `connectSiteTarget` `getSiteTarget` `siteGateNow` 等 5 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 633 | 站点向导 连接已有站点的服务器：那一行写明没有读取配置 | 改写* | `connectSiteTarget` `getSiteTarget` `siteGateNow` 等 5 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 634 | 站点向导 连接还没配置过的服务器：读配置、填表单、能提交 | 改写 | `connectSiteTarget` `getSiteTarget` `siteGateNow` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 635 | 站点向导 连接还没配置过的服务器：那一行照旧 | 改写* | `connectSiteTarget` `getSiteTarget` `siteGateNow` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 636 | 站点向导 状态取不到 提交：写请求 0 次，说明带原因 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 637 | 站点向导 状态里没有 stack 提交：写请求 0 次 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 638 | 站点向导 MDB 不在清单里 提交：一个请求都不发，那一栏和表单底下都报错 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 639 | 站点向导 MDB 空着按 ALL 算：一样不发请求 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 640 | 站点向导 MDB 在清单里（不分大小写）：照常往下走 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 641 | 站点向导 MDB 清单没读到：核对不了，照常往下走 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 642 | 站点向导 连接失败：不能提交，那一行照旧报连接失败 | 改写 | `connectSiteTarget` `getSiteTarget` `renderSiteGate` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 643 | 站点向导 面板手上还没有状态时打开：先不让提交 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 5 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 644 | 站点向导 晚到的打开结果不盖掉后来的判定 | 改写 | `connectSiteTarget` `getSiteTarget` `siteGateNow` 等 5 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 645 | 站点向导 首次配置：写请求的顺序和原来一样 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 646 | 站点向导 首次配置：写服务端口的请求不带 reset_work，房间开关照带，站点名用工程名 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 647 | 站点向导 首次配置：写工程参数的请求里工程名就是这个名字 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 648 | 站点向导 首次配置：没有服务在跑就不弹确认 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 649 | 站点向导 首次配置：最后是启动任务 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 650 | 站点向导 首次配置：做完切到这台服务器、关向导、回总览 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 651 | 站点向导 首次配置 有服务在跑：先问，不同意就不写 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 11 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 652 | 站点向导 首次配置 有服务在跑：同意后先停再写 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 653 | 站点向导 写到一半失败：报错留在向导里，表单还在 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 11 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 654 | 站点向导 写到一半失败：这台服务器这时已经算配置过了 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 11 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 655 | 站点向导 写到一半失败 同一次打开里再提交：不拦，接着写完 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 656 | 站点向导 放行过一台：别的已有站点的服务器照样拦 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 657 | 站点向导 放行过的那台再点连接：照常读配置，表单能用 | 改写 | `connectSiteTarget` `getSiteTarget` `siteGateNow` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 658 | 站点向导 关掉再打开：按已有站点处理 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 659 | 站点向导 关掉再打开 硬提交：写请求 0 次 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 660 | 站点向导 表单没摆出来就提交：不写，重新读一遍让人核对 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 11 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 661 | 新建站点 打开：读状态、能力表、新站点的缺省值，不读现有站点的配置 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 662 | 新建站点 打开：表单照常、能提交，标题和按钮换成新建 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 663 | 新建站点 打开：端口用那台服务器给的一组，别的取发布包的缺省 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 664 | 新建站点 打开：工程那几项和数据库登录信息留空 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 665 | 新建站点 打开：写明站点名就是工程名、在哪台服务器上建 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 666 | 新建站点 打开：说一句新建前要空出多少磁盘（含余量，不叫「程序约占」） | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 667 | 新建站点 打开：数据库三项的占位提示写明留空用发布包里的默认 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 668 | 新建站点 核对不过：只发了一次只核对的请求 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 669 | 新建站点 核对不过：那台服务器的话摆在表单下面，没有问确认，表单还在 | 改写* | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 670 | 新建站点 MDB 不在清单里：一个请求都不发，那一栏和表单下面都报错，表单还在 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 6 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 671 | 新建站点 核对过了先问一次，不同意就不提交 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 7 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 672 | 新建站点 确认框：写着哪台服务器、站点名、文件夹、磁盘、端口和访问范围 | 文本 |  | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 673 | 新建站点 提交：先核对、再真提交、然后跟任务 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 674 | 新建站点 提交的内容：工程参数、四个端口、访问范围、房间开关；没填的数据库三项不带，也不带站点名 | 改写* | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 675 | 新建站点 只核对的那一次和真提交的只差 check_only | 改写* | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 676 | 新建站点 进度：拷到第几个、正在做哪一步；程序拷完以后不能取消 | 改写* | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 677 | 新建站点 只让本机访问：建好后切到新站点、回总览、收起向导，提示用那台服务器的话 | 改写* | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 678 | 新建站点 做完：不再跟任务，主按钮恢复 | 改写* | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 679 | 新建站点 填了的数据库地址、用户名、密码照带 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 19 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 680 | 新建站点 确认框：全部网卡的说明要放行防火墙 | 文本 |  | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 681 | 新建站点 全部网卡：建好后切到新站点、回总览，向导不收起 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 19 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 682 | 新建站点 全部网卡：列出要放行的三个端口和命令（数据库端口不在里面） | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 19 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 683 | 新建站点 建好了的那一页：只留「完成」，顶上「再建一个站点」的说明收起 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 19 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 684 | 新建站点 复制命令：复制成了说一声，浏览器不让复制就全选让人自己按 | 改写 | `copySiteFwCommand` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 685 | 新建站点 建好以后再打开：回到表单，顶上的说明又出来 | 改写 | `closeSiteModal` `openSiteModal` `setSiteRooms` 等 11 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 686 | 新建站点 没建成：回到表单，摆出那台服务器的话，填的值还在，没有切站点 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 11 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 687 | 新建站点 任务在跑：向导摆进度，表单收起，左边的按钮改叫「关闭」 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 688 | 新建站点 取消：发的是不带站点的取消请求，按钮置灰，说明改成在等它停下 | 改写 | `cancelSiteCreate` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 689 | 新建站点 取消：再点不会重复发 | 改写 | `cancelSiteCreate` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 690 | 新建站点 取消：任务结束后回到表单，摆出那台服务器的话（不算出错），没有切站点 | 改写 | `renderSiteJob` `finishSiteJob` `renderSiteStage` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 691 | 新建站点 这一步不能取消：说明原因，按钮恢复，还在跟进度 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 11 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 692 | 新建站点 这一步不能取消：任务照样跑完、切到新站点 | 改写 | `renderSiteJob` `finishSiteJob` `closeSiteModal` | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 693 | 新建站点 任务在跑时关掉向导：不再问进度、不取消、不切站点 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 18 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 694 | 新建站点 再打开时任务还在跑：接着跟它，建好后读新站点自己的配置 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 14 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 695 | 新建站点 再打开时任务还在跑：一打开就是进度 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 14 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 696 | 新建站点 再打开时任务还在跑：跟进度时表单下面那句「要空出多少磁盘」不留着 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 14 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 697 | 新建站点 接着跟的任务建好了：切到新站点，端口用新站点配置里的 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 14 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 698 | 新建站点 连着五次问不到进度：不跟了，回到表单，说明任务不受影响 | 改写 | `closeSiteModal` `openSiteModal` `setSiteRooms` 等 18 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 699 | 新建站点 那台服务器现在不能新建：摆出它的话，不能提交 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 700 | 新建站点 不能新建、它的话没带「不能新建站点」：补上这半句 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 701 | 新建站点 不能新建、它没说原因：只说不能 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 702 | 新建站点 没找到空闲端口：端口留空，说一声，还能提交 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 703 | 新建站点 缺省值没读到：说明原因，表单是空的，还能提交 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 704 | 新建站点 表单和目标对不上（这边是新建，那台要首次配置）：写请求 0 次，按那一台重新读 | 改写 | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 16 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 705 | 新建站点 表单和目标对不上：说明已经重新读过 | 改写* | `openSiteModal` `setSiteRooms` `renderSiteStage` 等 16 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 706 | 新建站点 连接另一台会管多个站点的服务器：读新站点的缺省值，不读它现有站点的配置 | 改写 | `connectSiteTarget` `getSiteTarget` `siteGateNow` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 707 | 新建站点 连接另一台：那一行写明读的是新站点的默认值，标题换成新建，表单清空 | 改写* | `connectSiteTarget` `getSiteTarget` `siteGateNow` 等 10 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 708 | 新建站点 建在另一台服务器上：确认框写的是那一台，建好后记下它、切到它上面的新站点 | 改写 | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |
| 709 | 站点向导 发出去的每个请求都指明了站点：读新站点配置的那一次指新站点，其余都指默认站点 | 改写* | `createAndStartSite` `getSiteTarget` `readSiteServices` 等 12 个 | `web-vue/tests/stores/siteStore.test.ts`（同名用例，假的是 fetch，按服务器分别答，请求连同是哪台、哪个站点一起记） | 已移植 |

## 段 14（M1）站点维度（Spec 042）：sitePath 怎么改写路径，api() 什么时候改写（fetch 是假的，发出去的地址都记下来）

`web-unit.js` 第 2734 行起，34 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 710 | sitePath 默认站点（名字是空的）：路径原样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 711 | sitePath 没给站点：路径原样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 712 | sitePath 带站点：插在 /v1/ 后面 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 713 | sitePath 查询串原样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 714 | sitePath 多段的路径 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 715 | sitePath 名字里的中文、空格、百分号、问号、井号：编码后只占一段 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 716 | sitePath 名字里就算有斜杠也只占一段 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 717 | sitePath ping 没有带站点的写法 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 718 | sitePath 站点清单没有带站点的写法 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 719 | sitePath 新建站点的缺省值没有带站点的写法 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 720 | sitePath 登录没有带站点的写法 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 721 | sitePath broker 没有带站点的写法 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 722 | sitePath 已经带着站点的路径不再套一层 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 723 | sitePath 只是名字以 ping、sites 开头的接口照样改写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 724 | sitePath 升级那一组也改写（漏写 site 的会被代理拒绝，不会悄悄落到默认站点上） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 725 | sitePath 不是 /v1/ 下的路径不动 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 726 | api 默认站点：路径原样 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 727 | api 发往当前服务器：按当前站点改写 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 728 | api 调用处把当前服务器原样传回来：照样改写 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 729 | api 传的是本页自己的地址：也是当前服务器 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 730 | api 发往别的服务器：不改写 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 731 | api 发往别的服务器、调用处写明了站点：按写明的 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 732 | api 调用处写明默认站点：发往当前服务器也不改写 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 733 | api site、silentAuth 不传给 fetch，别的原样 | 文本 |  | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 734 | api 调用处写明另一个站点：按写明的，不按当前站点 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 735 | api ping 和站点清单不带站点 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 736 | api 令牌按服务器取 | 改写* | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 737 | api 当前服务器是另一台：带那台的地址和当前站点 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 738 | api 地址写法不同（结尾多个斜杠）也认得是当前服务器 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 739 | api 这时发往本页所在的服务器：算别的服务器，不改写 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 740 | api 站点不在：错误里带着状态码和错误码 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 741 | api 401、带了令牌：错误里记着带了令牌，弹框说登录失效 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 742 | api 401、没带令牌：弹框说还没登录，不说登录失效 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |
| 743 | api 401、silentAuth：不弹框，错误照样带着 | 改写 | `api` | `web-vue/tests/services/apiClient.test.ts`（同名用例） | 已移植 |

## 段 15（M1）下任务收到 401：带了令牌是令牌不对，没带是没填令牌（免令牌模式下的写操作），两种说法不混

`web-unit.js` 第 2829 行起，3 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 744 | 下任务 401、带了令牌：不当成功 | 改写 | `runJob` | `web-vue/tests/stores/jobsStore.test.ts`（同名用例） | 已移植 |
| 745 | 下任务 401、带了令牌：说令牌不对，不说没带令牌 | 改写* | `runJob` | `web-vue/tests/stores/jobsStore.test.ts`（同名用例） | 已移植 |
| 746 | 下任务 401、没带令牌：说写操作要带令牌、令牌在哪 | 改写 | `runJob` | `web-vue/tests/stores/jobsStore.test.ts`（同名用例） | 已移植 |

## 段 16（—）站点叫什么（Spec 042）：站点名就是工程名，顶栏、侧栏和站点清单一个口径；还没有工程名才用 [stack] name

`web-unit.js` 第 2855 行起，3 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 747 | 站点名 换了工程：跟着工程名，不用还没改的 [stack] name | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 748 | 站点名 还没有工程名：用 [stack] name | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 749 | 站点名 都没有：空串 | 照搬 |  | 留在 `web-unit.js` | 不动 |

## 段 17（M1）站点这一层（Spec 042）：每台服务器记住当前站点、读站点清单、侧栏和下拉框怎么画、站点打不开了回到默认站点

`web-unit.js` 第 2864 行起，80 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 750 | 站点名 哪些像、哪些不像 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 751 | 当前站点的记忆 什么都没存：默认站点 | 改写 | `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 752 | 当前站点的记忆 每台服务器各记各的 | 改写 | `rememberSite` `loadCurSites` `rememberedSite` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 753 | 当前站点的记忆 存的是一份 JSON，本页所在的服务器记在 local 下 | 改写* | `rememberSite` `loadCurSites` `rememberedSite` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 754 | 当前站点的记忆 回到默认站点就是不记 | 改写 | `rememberSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 755 | 当前站点的记忆 不像站点名的不记，原来记着的也清掉 | 改写 | `rememberSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 756 | 当前站点的记忆 存的东西坏了（不是 JSON）：当默认站点 | 改写 | `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 757 | 当前站点的记忆 存的东西坏了（是个数组）：当默认站点 | 改写 | `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 758 | 当前站点的记忆 存的东西坏了（名字带斜杠）：当默认站点 | 改写 | `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 759 | 当前站点的记忆 存的东西坏了（名字不是字符串）：当默认站点 | 改写 | `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 760 | 当前站点的记忆 存的东西坏了（是 null）：当默认站点 | 改写 | `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 761 | 当前站点的记忆 不拿对象自带的属性当记忆 | 改写 | `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 762 | 站点清单 显示几条：没有清单、空清单、只有一个没配置的默认站点都不显示 | 改签名 | `shownSites` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 763 | 站点清单 一行对应的当前站点取值：默认站点是空串 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 764 | 当前站点的名字 默认站点从清单里取 | 改签名 | `curSiteName` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 765 | 当前站点的名字 别的站点就是它的名字 | 改签名 | `curSiteName` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 766 | 当前站点的名字 没有清单：不知道 | 改签名 | `curSiteName` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 767 | 站点行 当前站点用眼前这份状态 | 改签名 | `siteRowInfo` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 768 | 站点行 默认站点用探测到的（和服务器那一行一致） | 改签名 | `siteRowInfo` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 769 | 站点行 默认站点还没探测到：用清单里的数 | 改签名 | `siteRowInfo` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 770 | 站点行 别的站点：部分正常 | 改签名 | `siteRowInfo` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 771 | 站点行 一个都不正常 | 改签名 | `siteRowInfo` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 772 | 站点行 没有启用的服务 | 改签名 | `siteRowInfo` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 773 | 站点行 还没采到状态 | 改签名 | `siteRowInfo` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 774 | 站点行 文件夹不在了 | 改签名 | `siteRowInfo` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 775 | 站点行 未配置 | 改签名 | `siteRowInfo` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 776 | 站点行 当前服务器是另一台：默认站点取那一台探测到的 | 改签名 | `siteRowInfo` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 777 | 侧栏站点行 代理没有多站点能力：不画 | 改写 | `siteKidsHtml` `shownSites` | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 778 | 侧栏站点行 只有一个还没配置的默认站点：不画 | 改写 | `siteKidsHtml` `shownSites` | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 779 | 侧栏站点行 只有一个站点：一条，是当前站点，不标「默认」 | 改写 | `siteKidsHtml` `shownSites` `siteRowInfo` 等 4 个 | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 780 | 侧栏站点行 三个站点：三条，默认站点排第一并标「默认」 | 改写 | `siteKidsHtml` `shownSites` `siteRowInfo` 等 5 个 | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 781 | 侧栏站点行 当前站点高亮，别的不高亮 | 改写* | `siteKidsHtml` `shownSites` `siteRowInfo` 等 5 个 | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 782 | 侧栏站点行 文件夹不在了的：置灰、点不了，提示里说怎么办 | 改写* | `siteKidsHtml` `shownSites` `siteRowInfo` 等 5 个 | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 783 | 侧栏站点行 提示里有四个端口 | 改写* | `siteKidsHtml` `shownSites` `siteRowInfo` 等 5 个 | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 784 | 侧栏站点行 提示里有这个站点自己的程序版本；不知道版本的不写这一行 | 改写* | `siteKidsHtml` `shownSites` `siteRowInfo` 等 5 个 | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 785 | 侧栏站点行 名字里的尖括号、引号都转义 | 改写 | `siteKidsHtml` `shownSites` `siteRowInfo` 等 5 个 | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 786 | 站点下拉框 只有一个站点：不出现 | 改写 | `renderSiteSelect` `shownSites` | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 787 | 站点下拉框 两个以上站点：出现，选着当前站点 | 改写 | `renderSiteSelect` `shownSites` `curSiteName` | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 788 | 站点下拉框 各项的写法：默认站点标出来，文件夹不在了的选不了 | 改写* | `renderSiteSelect` `shownSites` `curSiteName` | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 789 | 站点下拉框 看着默认站点：选着空值那一项，提示里是它的工程名 | 改写 | `renderSiteSelect` `shownSites` `curSiteName` | `web-vue/tests/components/shell.test.ts`（同名用例） | 已移植 |
| 790 | 设置页的目标 只有一个站点：只写服务器，和以前一样 | 改签名 | `cfgTargetText` `shownSites` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 791 | 设置页的目标 两个以上站点：接着写明站点 | 改签名 | `cfgTargetText` `shownSites` `curSiteName` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 792 | 设置页的目标 另一台服务器上的另一个站点 | 改签名 | `cfgTargetText` `shownSites` `curSiteName` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 793 | 站点打不开 看着默认站点时不算 | 改签名 | `siteGone` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 794 | 站点打不开 site_not_found | 改签名 | `siteGone` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 795 | 站点打不开 老代理不认带站点的路径（not_found） | 改签名 | `siteGone` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 796 | 站点打不开 别的情况都不算 | 改签名 | `siteGone` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 797 | 站点打不开 site_not_found：照用代理说的原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 798 | 站点打不开 老代理：说它只有默认站点 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 799 | 站点打不开 提示是原因加一句「已回到默认站点」，然后换到默认站点 | 改写 | `leaveLostSite` `switchSite` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 800 | 站点打不开 本来就在默认站点：不提示也不换 | 改写 | `leaveLostSite` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 801 | 历史曲线的键 默认站点和以前一样 | 改签名 | `histKey` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 802 | 历史曲线的键 别的站点各存各的，不分大小写 | 改签名 | `histKey` | `web-vue/tests/domain/shell.test.ts`（同名用例） | 已移植 |
| 803 | 切换站点 已经是它：什么都不做 | 改写 | `switchSite` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 804 | 切换站点 走换服务器那条路，服务器不变；不像站点名的当默认站点 | 改写 | `switchSite` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 805 | 切换站点 看着默认站点时给了个不像站点名的：不动 | 改写 | `switchSite` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 806 | 换站点 同一台服务器：清单留着，当前站点换过去并记下来，在路上的请求作废 | 改写 | `switchTargetServer` `rememberSite` `loadCurSites` 等 4 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 807 | 换站点 旧站点的历史曲线先存好再换，新站点的在换了以后读 | 改写* | `switchTargetServer` `rememberSite` `loadCurSites` 等 4 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 808 | 换站点 页面上原来那个站点的东西都清掉 | 改写* | `switchTargetServer` `rememberSite` `loadCurSites` 等 4 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例）和 `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |
| 809 | 换服务器 站点清单清掉，看那台上次看的站点（没记过就是默认站点） | 改写 | `switchTargetServer` `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 810 | 换服务器 先存的是原来那个站点的历史曲线 | 改写* | `switchTargetServer` `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 811 | 换回来 接着看上次那个站点 | 改写 | `switchTargetServer` `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 812 | 换站点 指明回默认站点（地址写成本页自己的也一样）：不再记着 | 改写 | `switchTargetServer` `rememberSite` `loadCurSites` 等 4 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 813 | 换站点 给的站点不像站点名：当默认站点 | 改写 | `switchTargetServer` `rememberSite` `loadCurSites` 等 4 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 814 | 换服务器 升级弹窗开着：看那台的默认站点，不看它上次看的那个 | 改写 | `switchTargetServer` `rememberedSite` `loadCurSites` 等 4 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 815 | 换站点 升级弹窗开着但指明了站点：照指明的来 | 改写 | `switchTargetServer` `rememberSite` `loadCurSites` 等 4 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 816 | 换服务器 升级弹窗关着：照旧看那台上次看的站点 | 改写 | `switchTargetServer` `rememberedSite` `loadCurSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 817 | 读站点清单 代理信息还没到：不发请求 | 改写 | `loadSites` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 818 | 读站点清单 老代理（没有 sites.v1）：不发请求，不重画 | 改写 | `loadSites` `hasSitesCap` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 819 | 读站点清单 这个地址上换成了老代理：清单收掉，站点这一层不再显示 | 改写 | `loadSites` `hasSitesCap` `renderSiteLevel` 等 6 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 820 | 读站点清单 有 sites.v1：问 /v1/sites，不弹令牌框 | 改写 | `loadSites` `hasSitesCap` `settleCurSite` 等 8 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 821 | 读站点清单 读到了：记下来并重画 | 改写* | `loadSites` `hasSitesCap` `settleCurSite` 等 8 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 822 | 读站点清单 读到了：版本、升级那几个入口也跟着重画 | 改写* | `loadSites` `hasSitesCap` `settleCurSite` 等 8 个 | `web-vue/tests/components/upgrade.test.ts`（同名用例；旧断言数重画次数，这里查读到清单以后入口和弹窗里那行说明跟着变） | 已移植 |
| 823 | 读站点清单 等的时候换了服务器或站点：这份答复不要 | 改写 | `loadSites` `hasSitesCap` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 824 | 读站点清单 先发的后到：以后发的那次为准 | 改写 | `loadSites` `hasSitesCap` `settleCurSite` 等 8 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 825 | 读站点清单 答复不认识或者没读到：清单保持原样 | 改写 | `loadSites` `hasSitesCap` | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 826 | 读站点清单 记着的名字大小写不同：照清单里的写法，不算换站点 | 改写 | `rememberSite` `loadCurSites` `loadSites` 等 11 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 827 | 读站点清单 记着的站点不在清单里：说一声，回到默认站点 | 改写 | `loadSites` `hasSitesCap` `settleCurSite` 等 5 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 828 | 读站点清单 记着的站点文件夹不在了：说一声，回到默认站点 | 改写 | `loadSites` `hasSitesCap` `settleCurSite` 等 5 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |
| 829 | 读站点清单 记着的名字现在是默认站点的：不提示，改走不带站点的路径 | 改写 | `loadSites` `hasSitesCap` `settleCurSite` 等 4 个 | `web-vue/tests/stores/fleetStore.test.ts`（同名用例） | 已移植 |

## 段 18（M3）设置页（Spec 042）：工程名锁着时只读；保存前对照别的站点的端口；被别的站点挡住时说清这次做到了哪一步

`web-unit.js` 第 3221 行起，41 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 830 | 设置页 工程名称的说明紧跟在输入框后面，没有字的时候不占位置 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例） | 已移植 |
| 831 | 设置页 只读的工程名称有自己的样子 | 文本 |  | `web-vue/tests/components/config.test.ts`（同名用例） | 已移植 |
| 832 | 对照别的站点 自己现在的端口不算冲突 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 833 | 对照别的站点 撞了别的站点的同一个服务 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 834 | 对照别的站点 撞了别的站点的另一个服务也算 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 835 | 对照别的站点 撞了几个：按服务的顺序一个一条 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 836 | 对照别的站点 默认站点改端口：它自己的不算，别的站点的算 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 837 | 对照别的站点 英文的服务名和汉字之间空一格：句首只空后面，句中两边都空 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 838 | 对照别的站点 当前站点的名字大小写不同也认得是自己 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 839 | 对照别的站点 还没配置的默认站点也占着端口 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 840 | 对照别的站点 文件夹不在了的站点没有端口，不算；没有清单不拦 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 841 | 被别的站点挡住 什么都没写：说设置没有改动 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 842 | 被别的站点挡住 端口那一步已经写了：说清哪些存了、哪些没改 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 843 | 被别的站点挡住 服务已经被这次操作停了：说怎么起回来 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 844 | 被别的站点挡住 四个错误码都认 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 845 | 被别的站点挡住 别的失败不接话（和以前一样） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 846 | 工程名锁 锁着：输入框只读，下面说明原因；名字照样填在里面 | 改写 | `loadConfig` `renderConfigNameLock` | `web-vue/tests/components/config.test.ts`（同名用例） | 已移植 |
| 847 | 工程名锁 没锁：能改，没有说明 | 改写 | `loadConfig` `renderConfigNameLock` | `web-vue/tests/components/config.test.ts`（同名用例） | 已移植 |
| 848 | 工程名锁 老版本的面板服务不报这一项：按没锁（从锁着的站点换过来也解开） | 改写 | `loadConfig` `renderConfigNameLock` | `web-vue/tests/components/config.test.ts`（同名用例） | 已移植 |
| 849 | 工程名锁 不是 true 的值不当锁 | 改写 | `loadConfig` `renderConfigNameLock` | `web-vue/tests/components/config.test.ts`（同名用例） | 已移植 |
| 850 | 工程名锁 锁着的名字保存时原样带回去 | 改写 | `loadConfig` `renderConfigNameLock` `readConfigForm` | `web-vue/tests/components/config.test.ts`（同名用例） | 已移植 |
| 851 | 保存前对照 面板服务不认多站点：什么都不发 | 改写 | `sitePortsClashNow` `hasSitesCap` | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 852 | 保存前对照 没有清单、或者只有一个站点：什么都不发 | 改写 | `sitePortsClashNow` `hasSitesCap` | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 853 | 保存前对照 不止一个站点：现读一次清单，撞了就说 | 改写 | `sitePortsClashNow` `hasSitesCap` | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 854 | 保存前对照 手头那份说撞、现读的说不撞（那个站点刚换了端口）：不拦 | 改写 | `sitePortsClashNow` `hasSitesCap` | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 855 | 保存前对照 手头那份说不撞、现读的说撞（刚多了一个站点）：拦 | 改写 | `sitePortsClashNow` `hasSitesCap` | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 856 | 保存前对照 清单没读到、答复不认识：不拦，留给面板服务在写入时对照 | 改写 | `sitePortsClashNow` `hasSitesCap` | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 857 | 只保存 只有一个站点：不读站点清单，请求和以前一样 | 改写 | `saveConfigOnly` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 858 | 只保存 不止一个站点、没撞：先读清单再照常保存 | 改写 | `saveConfigOnly` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 859 | 只保存 新端口撞了别的站点：说出来，什么都不写 | 改写 | `saveConfigOnly` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 860 | 只保存 页面没查出来、面板服务在写端口时拒绝：原话后面说设置没有改动 | 改写 | `saveConfigOnly` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 861 | 只保存 工程代号和别的站点重了：原话后面说清端口那一步已经存了 | 改写 | `saveConfigOnly` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 862 | 只保存 别的失败（服务还在运行）：话和以前一样 | 改写 | `saveConfigOnly` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 863 | 保存并重新部署 只有一个站点：不读站点清单，步骤和以前一样 | 改写 | `saveAndRedeploy` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 864 | 保存并重新部署 不止一个站点、没撞：先读清单再照常做 | 改写 | `saveAndRedeploy` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 865 | 保存并重新部署 新端口撞了别的站点：说出来，服务不停、什么都不写 | 改写 | `saveAndRedeploy` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 866 | 保存并重新部署 停了服务以后写端口被拒绝：说设置没有改动、服务已经停了、怎么起回来 | 改写 | `saveAndRedeploy` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 867 | 保存并重新部署 服务本来就停着：不说「这次已经先停了」 | 改写 | `saveAndRedeploy` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 868 | 保存并重新部署 工程代号重了：说清端口那一步已经存了、服务已经停了 | 改写 | `saveAndRedeploy` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 869 | 保存并重新部署 别的失败：话和以前一样 | 改写 | `saveAndRedeploy` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |
| 870 | 保存并重新部署 核对的时候换了站点：不往下做，也不写提示 | 改写 | `saveAndRedeploy` `readConfigForm` `readServicesForm` 等 5 个 | `web-vue/tests/stores/configStore.test.ts`（同名用例，假的是 fetch，请求按旧用例的写法记） | 已移植 |

## 段 19（M4）升级只对默认站点（Spec 042）：版本对比和升级的请求不带站点；看着别的站点时入口置灰、不去读读不到的版本；弹窗里写明换的是谁的程序

`web-unit.js` 第 3422 行起，29 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 871 | 过期判断 比服务器的地方都同时比切换序号（换站点也要作废） | 文本 |  | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例；查的是新页面 `src/` 下的源码，升级这一组都在 `stores/upgradeStore.ts`） | 已移植 |
| 872 | 升级这一组 写着路径的请求一共 7 处，都指明默认站点 | 文本 |  | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例；查的是新页面 `src/` 下的源码，升级这一组都在 `stores/upgradeStore.ts`） | 已移植 |
| 873 | 升级这一组 提交和跟踪升级任务的请求一共 6 处，都指明默认站点 | 文本 |  | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例；查的是新页面 `src/` 下的源码，升级这一组都在 `stores/upgradeStore.ts`） | 已移植 |
| 874 | 升级这一组 带签名的请求（postSvcSigned）指明默认站点 | 文本 |  | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例；查的是新页面 `src/` 下的源码，升级这一组都在 `stores/upgradeStore.ts`） | 已移植 |
| 875 | 升级这一组 不经过 api() 的两个上传函数不改写路径 | 文本 |  | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例；查的是新页面 `src/` 下的源码，升级这一组都在 `stores/upgradeStore.ts`） | 已移植 |
| 876 | 升级只对默认站点 看着默认站点（只有一个站点、老代理也是）：没有原因，什么都不拦 | 改签名 | `upgradeOffWhy` | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 877 | 升级只对默认站点 看着别的站点：给一句原因 | 改签名 | `upgradeOffWhy` | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 878 | 升级入口 看着别的站点：三个按钮都置灰，提示换成原因 | 改写 | `renderUpgradeEntries` `upgradeOffWhy` `setOff` 等 8 个 | `web-vue/tests/components/upgrade.test.ts`（同名用例，挂真的 `ServicesCard` 和 `UpgradeModal` 查画出来的标记；样式那条查 `src/styles/base.css`） | 已移植 |
| 879 | 升级入口 回到默认站点：都能点，提示换回原来的（「版本推送」本来就没有提示） | 改写 | `renderUpgradeEntries` `upgradeOffWhy` `setOff` 等 8 个 | `web-vue/tests/components/upgrade.test.ts`（同名用例，挂真的 `ServicesCard` 和 `UpgradeModal` 查画出来的标记；样式那条查 `src/styles/base.css`） | 已移植 |
| 880 | 升级入口 换回去的提示和页面骨架里写的是同一句 | 改写* | `renderUpgradeEntries` `upgradeOffWhy` `setOff` 等 8 个 | `web-vue/tests/components/upgrade.test.ts`（同名用例，挂真的 `ServicesCard` 和 `UpgradeModal` 查画出来的标记；样式那条查 `src/styles/base.css`） | 已移植 |
| 881 | 对比服务器下拉框 看着别的站点：卡片上那个停用并说明原因，弹窗里那个不动 | 改写 | `renderCompareServerSelects` `resolveEffectivePeerServer` `upgradeOffWhy` | `web-vue/tests/components/upgrade.test.ts`（同名用例，挂真的 `ServicesCard` 和 `UpgradeModal` 查画出来的标记；样式那条查 `src/styles/base.css`） | 已移植 |
| 882 | 对比服务器下拉框 回到默认站点：能选，提示换回来 | 改写 | `renderCompareServerSelects` `resolveEffectivePeerServer` `upgradeOffWhy` | `web-vue/tests/components/upgrade.test.ts`（同名用例，挂真的 `ServicesCard` 和 `UpgradeModal` 查画出来的标记；样式那条查 `src/styles/base.css`） | 已移植 |
| 883 | 对比服务器下拉框 停用时鼠标停在外面那层上能看到原因 | 文本 |  | `web-vue/tests/components/upgrade.test.ts`（同名用例，挂真的 `ServicesCard` 和 `UpgradeModal` 查画出来的标记；样式那条查 `src/styles/base.css`） | 已移植 |
| 884 | 升级弹窗的说明 没有站点清单（老代理）、只有一个站点：不写，不占位置 | 改写 | `renderUpgradeSiteNote` `upgradeSiteNoteText` `shownSites` 等 5 个 | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 885 | 升级弹窗的说明 两个以上站点：写明换的是默认站点的程序，别的站点不跟着变 | 改写 | `renderUpgradeSiteNote` `upgradeSiteNoteText` `shownSites` 等 5 个 | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 886 | 升级弹窗的说明 默认站点还没配置（没有名字）：不写名字 | 改写 | `renderUpgradeSiteNote` `upgradeSiteNoteText` `shownSites` 等 5 个 | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 887 | 升级弹窗的说明 又只剩一个站点：收掉 | 改写 | `renderUpgradeSiteNote` `upgradeSiteNoteText` `shownSites` 等 5 个 | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 888 | 升级弹窗的说明 画弹窗时重写这一行 | 文本 |  | `web-vue/tests/components/upgrade.test.ts`（同名用例，挂真的 `ServicesCard` 和 `UpgradeModal` 查画出来的标记；样式那条查 `src/styles/base.css`） | 已移植 |
| 889 | 升级弹窗的说明 页面骨架里有这一行：在目标服务器那一栏后面、对比结论前面，起初不显示 | 文本 |  | `web-vue/tests/components/upgrade.test.ts`（同名用例，挂真的 `ServicesCard` 和 `UpgradeModal` 查画出来的标记；样式那条查 `src/styles/base.css`） | 已移植 |
| 890 | 日志 别的站点上选「面板」：说明这份日志记在默认站点上 | 改写 | `renderLogs` | `web-vue/tests/stores/logStore.test.ts`（同名用例；旧断言直接改「读没读到、有没有错、刚清空过」这几个变量，这里用假的日志答复把页面带到同样的地步） | 已移植 |
| 891 | 日志 别的站点上选「面板」刚清空过：还是这句（不会有新日志接着出现） | 改写 | `renderLogs` | `web-vue/tests/stores/logStore.test.ts`（同名用例；旧断言直接改「读没读到、有没有错、刚清空过」这几个变量，这里用假的日志答复把页面带到同样的地步） | 已移植 |
| 892 | 日志 默认站点上选「面板」、别的站点上选别的来源：和以前一样 | 改写 | `renderLogs` | `web-vue/tests/stores/logStore.test.ts`（同名用例；旧断言直接改「读没读到、有没有错、刚清空过」这几个变量，这里用假的日志答复把页面带到同样的地步） | 已移植 |
| 893 | 日志 别的站点上选「面板」还在读、读不到：照实说 | 改写 | `renderLogs` | `web-vue/tests/stores/logStore.test.ts`（同名用例；旧断言直接改「读没读到、有没有错、刚清空过」这几个变量，这里用假的日志答复把页面带到同样的地步） | 已移植 |
| 894 | 读版本信息 看着别的站点：不发请求，也不报错 | 改写 | `loadServiceVersions` `upgradeOffWhy` | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 895 | 读版本信息 看着默认站点：照常读，请求指明默认站点 | 改写 | `loadServiceVersions` `upgradeOffWhy` | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 896 | 读对比服务器的版本 看着别的站点：不发请求，原来的对比结果收掉 | 改写 | `loadPeerServerVersions` `renderCompareServerSelects` `resolveEffectivePeerServer` 等 4 个 | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 897 | 读对比服务器的版本 看着默认站点：问的是对方的默认站点 | 改写 | `loadPeerServerVersions` `renderCompareServerSelects` `resolveEffectivePeerServer` 等 4 个 | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 898 | 打开升级弹窗 看着别的站点：只说原因，不开窗，什么都不读 | 改写 | `openUpgradeModal` `upgradeOffWhy` `upgradeModalOpen` | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |
| 899 | 打开升级弹窗 看着默认站点：照常打开，读的都是默认站点 | 改写 | `openUpgradeModal` `upgradeOffWhy` `renderCompareServerSelects` 等 7 个 | `web-vue/tests/stores/upgradeStore.test.ts`（同名用例，假的是 fetch；升级状态和历史不再是桩，打开弹窗那条数到 5 个请求） | 已移植 |

## 段 20（M2）增量任务页（Spec 041）：样例就是 deploy-dash-proto 的 jobs-summary-progress.json，代理发什么网页就读什么

`web-unit.js` 第 3627 行起，126 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 900 | 增量任务 两组数：解析保存 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 901 | 增量任务 两组数：生成模型带失败数 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 902 | 增量任务 只有一组：另一条不画 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 903 | 增量任务 没有总数：只写已完成的数，不给百分比 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 904 | 增量任务 没有总数：卡片底下说不估剩余 | 改写 | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 905 | 增量任务 解析中：数据还是 0 时写说明 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 906 | 增量任务 解析中：一个数都还没有也画数据条 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 907 | 增量任务 不在解析那一步：不写解析中 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 908 | 增量任务 没有进度格子：两条都不画 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 909 | 增量任务 没有进度格子：概览卡片照旧画曲线 | 改写 | `qMiniBars` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 910 | 增量任务 没有进度格子：正在跑卡片不画条、不画步骤 | 改写 | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 911 | 增量任务 百分比向下取整 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 912 | 增量任务 已完成比总数多：封顶 100 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 913 | 增量任务 总数是 0：不给百分比 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 914 | 增量任务 一个没完成：0% | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 915 | 增量任务 概览卡片的两根小条 | 改写 | `qMiniBars` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 916 | 增量任务 概览卡片 超过总数也不超过 100% | 改写 | `qMiniBars` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 917 | 增量任务 目录依赖：有总数画一条，按笔数 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 918 | 增量任务 目录依赖：解析保存那条照旧 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 919 | 增量任务 目录依赖：分子超过分母也封顶 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 920 | 增量任务 目录依赖：没有总数、总数是 0、老后端，都不画 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 921 | 增量任务 目录依赖：在跑卡片三条，解析保存、目录依赖、生成模型依次排 | 改写 | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 922 | 增量任务 目录依赖：条上写笔数与百分比 | 改写* | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 923 | 增量任务 目录依赖：概览卡片还是两根小条 | 改写 | `qMiniBars` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 924 | 增量任务 节点带出：写节点号 | 改写 | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 925 | 增量任务 节点带出：系统库进度 | 改写* | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 926 | 增量任务 系统库有失败的也写出来 | 改写 | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 927 | 增量任务 暂停中照样跑的库：标「暂停中放行」 | 改写 | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 928 | 增量任务 开始时刻与已用时间 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 929 | 增量任务 不估剩余时间 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 930 | 增量任务 首次导入的步骤条 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 931 | 增量任务 目录依赖那一步：模型根数没满，生成模型还在走 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 932 | 增量任务 目录依赖那一步：元素还没写完，解析保存也不打勾 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 933 | 增量任务 目录依赖那一步：根数满了才打勾 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 934 | 增量任务 增量那一路的目录依赖：按增量画 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 935 | 增量任务 目录依赖那一步：画步骤条、不露后端的名字 | 改写 | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 936 | 增量任务 后端会报的步骤名都给中文 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 937 | 增量任务 批次模型半边与收尾前那几步也给中文（不再露出「步骤：units」） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 938 | 增量任务 增量批次走了首次导入的路：按实际步骤画 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 939 | 增量任务 durable_pending 映射到等待写入完成，步骤条不消失 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 940 | 增量任务 增量流程的 generation / rooms 子阶段不让步骤条消失 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 941 | 增量任务 整库重建先清库 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 942 | 增量任务 只生成模型的步骤条 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 943 | 增量任务 刚开始的批次停在复核 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 944 | 增量任务 认不出的步骤：不画步骤条 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 945 | 增量 durable_pending / task_end 留在增量步骤条，不串到首次导入 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 946 | 补模型 durable_pending / task_end / write_marker 留在补模型步骤条 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 947 | 增量 durable_pending 停在等待写入完成，步骤里没有解析保存和核对 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 948 | 补模型 write_marker 与 data_parse 停在排模型 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 949 | 增量 commit 停在提交对账，不提前点亮模型增量 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 950 | 增量带解析数字时 commit 与 rooms 落在首次导入的收尾提交 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 951 | 增量 stage_apply 在目录依赖之前 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 952 | 不认识的意图或没收录的阶段不借用别的步骤条 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 953 | 增量任务 认不出的步骤：照原样写步骤名 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 954 | 增量任务 五种来源 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 955 | 增量任务 要做的 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 956 | 增量任务 会话区间（只生成模型写「到 N」） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 957 | 增量任务 会话区间 没有起点 / 都没有 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 958 | 增量任务 类型 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 959 | 增量任务 队列表：在跑的不进表，暂停时不是节点带出的写「暂停中」，挂起的排最后 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 960 | 增量任务 暂停时只有节点带出的行写「放行」并排最前 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 961 | 增量任务 放行的行高亮、挂起的行标黄 | 文本 |  | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 962 | 增量任务 节点带出的行写系统库走到哪 | 文本 |  | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 963 | 增量任务 没暂停：按原顺序编位次，节点带出也只是排队 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 964 | 增量任务 没暂停：没有高亮的放行行 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 965 | 增量任务 库连接断着：排着的行写「等库连接」和从几点断的，位次照旧 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 966 | 增量任务 库连接断着：状态标黄 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 967 | 增量任务 暂停中又断库：放行的行写「等库连接」，其余照旧「暂停中」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 968 | 增量任务 暂停中又断库：放行的行照旧高亮 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 969 | 增量任务 库连接的几种等法 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 970 | 增量任务 队列表的行把字转义 | 改写 | `qRowHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 971 | 增量任务 没有队列数据：空表 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 972 | 增量任务 最近完成：成功的写做了什么、用时与变化 | 改写 | `qRecentHtml` `qRecentSummaryHtml` `icon` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 973 | 增量任务 最近完成：失败的写失败与原因 | 改写* | `qRecentHtml` `qRecentSummaryHtml` `icon` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 974 | 增量任务 最近完成：用时过一分钟写分秒 | 改写 | `qRecentHtml` `qRecentSummaryHtml` `icon` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 975 | 增量任务 最近完成：没读到任务列表不说「没有」 | 改写 | `qRecentHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 976 | 增量任务 最近完成：读到了但是空的 | 改写 | `qRecentHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 977 | 增量任务 最近完成：多批耗时对比写平均与最慢库号及相对耗时条 | 改写 | `qRecentHtml` `qRecentSummaryHtml` `icon` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 978 | 增量任务 最近完成：没有耗时数字时不画耗时汇总条 | 改写 | `qRecentHtml` `qRecentSummaryHtml` `icon` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 979 | 近 24 小时失败 后端给的新的在前：照旧 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 980 | 近 24 小时失败 旧的在前的也排成新的在前 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 981 | 近 24 小时失败 没有时刻、时刻读不懂的排最后，彼此保持原次序 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 982 | 近 24 小时失败 没读到任务摘要：空 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 983 | 近 24 小时失败 不改代理给的数组 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 984 | 近 24 小时失败 网页不再把最后一条当最近那次 | 文本 |  | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 985 | 增量任务 页签排在「概览与日志」后面 | 文本 |  | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 986 | 增量任务 概览卡片有「看队列 →」 | 文本 |  | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 987 | 增量任务 切页认得这一页 | 文本 |  | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 988 | 库阶段不是执行步骤 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 989 | 在跑卡片不把库阶段 system/catalog/design 当步骤名 | 改写 | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 990 | 在跑卡片没有步骤名时仍写出模拟驱动的中文阶段 | 改写 | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 991 | 在跑卡片有步骤名时写中文步骤、不写库阶段 | 改写 | `qRunHtml` `qBarHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 992 | 前置库失败停跑：排队行标红「前置已停」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 993 | 前置库失败停跑：队列表用红色芯片 | 改写 | `qRowHtml` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 994 | 前置库失败停跑：缺省或空数组保持排队；挂起行仍写挂起 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 995 | backendUnresponsive 健康检查没通过 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 996 | backendUnresponsive 有进程但不是正常 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 997 | backendUnresponsive 进程不在 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 998 | backendUnresponsive 连不上数据库不算 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 999 | backendUnresponsive 正常或没有后端 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1000 | 队列开关 健康检查未响应 | 改写 | `renderSubRow` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1001 | 队列开关 进程不在才写没在跑 | 改写 | `renderSubRow` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1002 | 队列开关 连不上数据库优先 | 改写 | `renderSubRow` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1003 | 概览任务卡 健康检查未响应 | 改写 | `renderKpis` `flagHtml` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1004 | 概览任务卡 进程不在 | 改写 | `renderKpis` `flagHtml` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1005 | 概览任务卡 连不上数据库 | 改写 | `renderKpis` `flagHtml` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1006 | 概览任务卡 没时刻时写步骤中文、不露库阶段 | 改写 | `renderKpis` `flagHtml` `qMiniBars` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1007 | 概览任务卡 只有库阶段时不写 design | 改写 | `renderKpis` `flagHtml` `qMiniBars` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1008 | 概览任务卡 模拟驱动的中文阶段照旧写 | 改写 | `renderKpis` `flagHtml` `qMiniBars` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1009 | 概览任务卡 失败次数取明细与 done_24h 的较大值，有明细就弹浮层 | 改写 | `renderKpis` `flagHtml` `icon` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1010 | 概览任务卡 只有 done_24h 失败数时红按钮跳增量任务 | 改写 | `renderKpis` `flagHtml` `icon` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1011 | 概览任务卡 没有失败不标红 | 改写 | `renderKpis` `flagHtml` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1012 | 问题条 失败次数取较大值，主按钮去增量任务 | 改写 | `deriveProblems` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 1013 | 问题条 主按钮切到 queue | 改写* | `deriveProblems` | `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |
| 1014 | 问题条 只有 done_24h 失败也列出来 | 改写 | `deriveProblems` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 1015 | 问题条 没有失败不列 | 改写 | `deriveProblems` | `web-vue/tests/domain/overview.test.ts`（同名用例） | 已移植 |
| 1016 | 失败浮层 去增量任务页并打开运维面板，不再去任务记录 | 改写 | `openFailList` `icon` `safeUrl` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1017 | 失败浮层 已在增量任务页且没有运维链接：不画空跳转 | 改写 | `openFailList` `icon` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1018 | 失败浮层 已在增量任务页仍给出运维面板 | 改写 | `openFailList` `safeUrl` `icon` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1019 | 失败浮层 不安全的运维链接不画 | 改写 | `openFailList` `safeUrl` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1020 | 增量页 健康检查未响应，不写没在跑 | 改写 | `renderQueue` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 1021 | 增量页 进程不在才写没在跑 | 改写 | `renderQueue` | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 1022 | 增量页 近 24 小时失败数取内存明细与 done_24h 的较大值 | 改写 | `renderQueue` `flagHtml` `icon` 等 6 个 | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 1023 | 增量页 挂起行的前置库失败停跑如实提示 | 改写* | `renderQueue` `flagHtml` `icon` 等 6 个 | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 1024 | 增量页 done_24h 失败更多时用它 | 改写 | `renderQueue` `flagHtml` `icon` 等 6 个 | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |
| 1025 | 增量页 挂起行没有 waiting_on_blocked 时照旧 | 改写* | `renderQueue` `flagHtml` `icon` 等 6 个 | `web-vue/tests/components/queue.test.ts`（同名用例） | 已移植 |

## 段 21（M2）服务守护（规范 045）：开关出不出、为什么置灰、每个服务的一句、菜单里的「恢复自动重启」、开关和恢复发什么请求

`web-unit.js` 第 3943 行起，50 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 1026 | 守护开关 代理不报 watchdog.v1：不出 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1027 | 守护开关 还没读到代理信息：不出 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1028 | 守护开关 开着 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1029 | 守护开关 关着 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1030 | 守护开关 没有令牌（只读）：照实显示开关，置灰说原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1031 | 守护开关 要令牌 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1032 | 守护开关 拿不到状态（还留着旧状态） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1033 | 守护开关 没有状态 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1034 | 守护开关 状态里没有守护一节 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1035 | 守护开关 状态旧了照样能点 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1036 | 守护一句 关着、进程不在：写「自动重启关着」 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1037 | 守护一句 关着、老代理没有 reason_code 但没有进程：一样写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1038 | 守护一句 关着、服务好好的或者只是检查没通过、没启用：不写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1039 | 守护一句 开着、没事、从没自动重启过：不写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1040 | 守护一句 没有这个服务的守护信息：不写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1041 | 守护一句 暂停：短句、标黄（原因在提示里） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1042 | 守护一句 暂停的提示：原因、怎么恢复、最近一次（没有进程号就不写） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1043 | 守护一句 暂停但代理没给原因：提示里补一句 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1044 | 守护一句 开关关着时不说暂停 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1045 | 守护一句 依赖停着：代理给的原因去掉末尾的服务名、标黄 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1046 | 守护一句 依赖停着的提示：代理的原话、怎么办 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1047 | 守护一句 依赖停着但没给原因 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1048 | 守护一句 正在处理的几种：只说到哪一步 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1049 | 守护一句 正在处理的提示：代理给的原因 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1050 | 守护一句 最近一次起好了 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1051 | 守护一句 最近一次没起来、服务还没好：标黄，代理的原话在提示里 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1052 | 守护一句 最近一次没起来、后来手动起好了：只是历史，不标黄 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1053 | 守护一句 最近一次还在跑 / 不知道结果 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1054 | 守护一句 不知道结果的提示说为什么 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1055 | 守护一句 最近一次的提示：时刻、进程号、任务号、结果 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1056 | 守护一句 拼成 HTML：转义、带提示、按服务名找 | 改写 | `watchdogLineHtml` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1057 | 守护一句 没有守护一节（老代理）、没什么好说：不出 | 改写 | `watchdogLineHtml` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1058 | 守护菜单 暂停了：有「恢复自动重启」，在「设置…」前面 | 改写 | `openSvcMenu` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1059 | 守护菜单 没暂停：没有 | 改写 | `openSvcMenu` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1060 | 守护菜单 开关关着：没有 | 改写 | `openSvcMenu` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1061 | 守护菜单 状态里没有守护：没有 | 改写 | `openSvcMenu` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1062 | 守护菜单 代理不报 watchdog.v1：没有 | 改写 | `openSvcMenu` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1063 | 守护菜单 没有令牌：置灰说原因 | 改写 | `openSvcMenu` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1064 | 守护菜单 拿不到状态：置灰 | 改写 | `openSvcMenu` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1065 | 守护菜单 有任务在跑：照样能点（恢复不是任务） | 改写 | `openSvcMenu` | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1066 | 守护开关 紧挨「服务」标题、默认藏着、是开关 | 文本 |  | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1067 | 守护开关 字是「自动重启」 | 文本 |  | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1068 | 守护菜单 点「恢复自动重启」交给 resumeWatchdog | 文本 |  | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1069 | 守护一句 有样式：不撑宽状态列，长了省略 | 文本 |  | `web-vue/tests/components/overview.test.ts`（同名用例） | 已移植 |
| 1070 | 守护开关 开着点一下发关、关着点一下发开，发完刷新 | 改写 | `toggleWatchdog` | `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |
| 1071 | 守护开关 状态里没有守护：不发请求 | 改写 | `toggleWatchdog` | `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |
| 1072 | 守护恢复 发 POST /v1/watchdog/resume 带服务名，说一声再刷新 | 改写 | `resumeWatchdog` | `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |
| 1073 | 守护 出错照实说 | 改写 | `toggleWatchdog` `resumeWatchdog` | `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |
| 1074 | 守护 401 不另外说（填令牌的框已经弹出来） | 改写 | `toggleWatchdog` `resumeWatchdog` | `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |
| 1075 | 守护 回话前切了服务器：不说也不刷新 | 改写 | `resumeWatchdog` | `web-vue/tests/stores/statusStore.test.ts`（同名用例） | 已移植 |

## 段 22（M5）异地协同（规范 046）：校验、成员匹配、下发编排、密钥只在内存

`web-unit.js` 第 4097 行起，113 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 1076 | 协同校验 一份合法计划通过 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1077 | 协同校验 合法计划没有错误 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1078 | 协同校验 组标识不合法 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1079 | 协同校验 组标识合法时不报这一条 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1080 | 协同校验 只有一个成员 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1081 | 协同校验 两个成员不报人数 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1082 | 协同校验 location 不合法 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1083 | 协同校验 location 重名不分大小写 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1084 | 协同校验 location 不同不报重名 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1085 | 协同校验 库号重叠点名两个成员和库号 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1086 | 协同校验 库号不重叠不报 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1087 | 协同校验 同一成员库号重复 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1088 | 协同校验 库号不重复不报 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1089 | 协同校验 库号超出范围 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1090 | 协同校验 全组都没有自有库 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1091 | 协同校验 一个成员只收不发可以 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1092 | 协同校验 工程代号不一致 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1093 | 协同校验 工程代号只是大小写不同可以通过 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1094 | 协同校验 同一台服务器对外地址相同 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1095 | 协同校验 同一台服务器对外地址不同可以通过 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1096 | 协同校验 对外地址带路径不行 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1097 | 协同校验 中继主机名带协议不行 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1098 | 协同 location 缺省：主机名和站点名，非标识字符换成连字符 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1099 | 协同 location 缺省：别名里的非标识字符丢掉后还能留下站点名 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1100 | 协同 location 缺省截到 32 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1101 | 协同 location 缺省结果合标识格式 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1102 | 协同 成员和中继在同一台服务器上用回环地址 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1103 | 协同 成员和中继不在同一台时用中继的主机名 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1104 | 协同 对外地址用成员自己的主机和后端端口 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1105 | 协同 老代理没有 collab.v1 时不进候选 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1106 | 协同 入口：一台都没有能力就不显示 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1107 | 协同 入口：有一台报 collab.v1 就显示 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1108 | 协同 按工程代号归并，大小写和空白不计，空代号丢掉 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1109 | 协同 后端不支持时列得出来但不能勾 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1110 | 协同 后端没在跑不能勾 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1111 | 协同 已经属于别的组不能勾 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1112 | 协同 同一组（大小写不同）可以勾 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1113 | 协同 中继没装不能选 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1114 | 协同 中继没报能力的服务器不出现 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1115 | 协同 端口被别的进程占着预检不过 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1116 | 协同 中继已装且端口空着预检通过 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1117 | 协同 本组标识和别的工程撞了 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1118 | 协同 本组标识就是这个工程的，不撞 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1119 | 协同 组定义按 rev 取最大的一份 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1120 | 协同 组定义 rev 落后或同 rev 内容不同算不一致 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1121 | 协同 组定义 rev 和内容都一样不算不一致 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1122 | 协同 同一工程出现两个组标识算不一致 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1123 | 协同 下发顺序：先账号再启动中继，然后每个成员配置、组定义、探测、激活，最后收敛 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1124 | 协同 中继步骤在成员步骤之前 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1125 | 协同 只重试失败成员、从失败的那一步起 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1126 | 协同 重试失败成员不带上别人 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1127 | 协同 中继失败后重试从失败的那一步继续，成功后再做成员 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1128 | 协同 轮换只改账号和各成员配置、激活，不改组定义、不重启中继 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1129 | 协同 加成员且密钥还在：老成员只改组定义，新成员走全套，不动中继 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1130 | 协同 移出成员：先停再删配置再删组定义，然后给其余成员改组定义 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1131 | 协同 移出后的组定义不再包含该成员，rev 加一 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1132 | 协同 解散：每个成员停止并删除，最后删中继账号 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1133 | 协同 解散确认要和组标识一模一样 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1134 | 协同 覆盖落后成员时带上它自己的旧 rev | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1135 | 协同 组定义里没有秘密字段 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1136 | 协同 组定义里搜不到哨兵秘密 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1137 | 协同 预检配置带 check_only 和两个秘密 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1138 | 协同 下发请求里的组定义会剥掉嵌进来的秘密 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1139 | 协同 共享密钥是 32 字节的十六进制（64 个字符） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1140 | 协同 中继口令是 24 字节的十六进制（48 个字符） | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1141 | 协同 两个秘密不相同 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1142 | 协同 页面隐藏时轮询放慢到每 6 拍一次 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1143 | 协同 收敛：两条连接都连上、对端数是成员数减一、没有警告 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1144 | 协同 收敛：有警告不算齐 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1145 | 协同 收敛：有一条没连上不算齐 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1146 | 协同 后端 501 视为不支持 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1147 | 协同 后端没在跑 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1148 | 协同 激活超时或 502 改为看状态 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1149 | 协同 水位缺一边时 lag 为 null 不当成 0 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1150 | 协同 落后库数仍计入 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1151 | 协同 lag 为 null 时界面用破折号 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1152 | 协同 聚合最大滞后时跳过 null | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1153 | 协同 有效滞后 0 仍显示 0 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1154 | 协同 非有限滞后不参与最大滞后 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1155 | 协同 没有滞后条目时最大滞后仍是 0 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1156 | 协同 轮换账号没重载时需要补启动 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1157 | 协同 预检全部通过时展开行有绿色摘要 | 改写 | `collabDoctorHtml` `collabPill` | `web-vue/tests/components/collabStatus.test.ts`（同名用例） | 已移植 |
| 1158 | 协同 预检有失败项时仍只列失败 | 改写 | `collabDoctorHtml` `collabPill` | `web-vue/tests/components/collabStatus.test.ts`（同名用例） | 已移植 |
| 1159 | 协同页源码不打日志 | 文本 |  | `web-vue/tests/stores/collabStore.test.ts`（同名用例） | 已移植 |
| 1160 | 协同页只把视图选择写进浏览器 | 文本 |  | `web-vue/tests/stores/collabStore.test.ts`（同名用例） | 已移植 |
| 1161 | 异地协同 页签排在「房间」后面 | 文本 |  | `web-vue/tests/components/collabWizard.test.ts`（同名用例） | 已移植 |
| 1162 | 异地协同 切页认得这一页 | 文本 |  | `web-vue/tests/components/collabWizard.test.ts`（同名用例） | 已移植 |
| 1163 | 协同 下发：一个成员激活失败，其余照常，中继只做一遍 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1164 | 协同 下发：失败成员停在激活 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1165 | 协同 下发：成功成员记下激活时刻 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1166 | 协同 下发：失败成员没有激活时刻 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1167 | 协同 下发：失败成员没能走到激活之后 | 文本 |  | 留在 `web-unit.js`：查的是照搬函数 `collabRunDeploy`、`collabPrecheck` 发出去的请求，和前后几条照搬断言是同一组；这两个函数在 `domain/collabPlan.js` 里和旧分片逐字节相同（npm run domain:check），新页面经 collabStore 下发和预检时的请求另有 `web-vue/tests/stores/collabStore.test.ts`（「预检通过后确认下发…」「共享密钥和 Broker 口令只在本页内存…」）看着 | 不动 |
| 1168 | 协同 下发：另一个成员四步都做了 | 文本 |  | 留在 `web-unit.js`：查的是照搬函数 `collabRunDeploy`、`collabPrecheck` 发出去的请求，和前后几条照搬断言是同一组；这两个函数在 `domain/collabPlan.js` 里和旧分片逐字节相同（npm run domain:check），新页面经 collabStore 下发和预检时的请求另有 `web-vue/tests/stores/collabStore.test.ts`（「预检通过后确认下发…」「共享密钥和 Broker 口令只在本页内存…」）看着 | 不动 |
| 1169 | 协同 下发：组定义请求里没有哨兵秘密 | 文本 |  | 留在 `web-unit.js`：查的是照搬函数 `collabRunDeploy`、`collabPrecheck` 发出去的请求，和前后几条照搬断言是同一组；这两个函数在 `domain/collabPlan.js` 里和旧分片逐字节相同（npm run domain:check），新页面经 collabStore 下发和预检时的请求另有 `web-vue/tests/stores/collabStore.test.ts`（「预检通过后确认下发…」「共享密钥和 Broker 口令只在本页内存…」）看着 | 不动 |
| 1170 | 协同 下发：成员配置请求里有哨兵秘密（要交给代理） | 文本 |  | 留在 `web-unit.js`：查的是照搬函数 `collabRunDeploy`、`collabPrecheck` 发出去的请求，和前后几条照搬断言是同一组；这两个函数在 `domain/collabPlan.js` 里和旧分片逐字节相同（npm run domain:check），新页面经 collabStore 下发和预检时的请求另有 `web-vue/tests/stores/collabStore.test.ts`（「预检通过后确认下发…」「共享密钥和 Broker 口令只在本页内存…」）看着 | 不动 |
| 1171 | 协同 重试只打到失败的那一台 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1172 | 协同 重试从激活开始，组定义已经是这一轮的 rev 就不再写 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1173 | 协同 重试后其他成员的激活时刻不变 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1174 | 协同 重试把失败成员的激活时刻补上 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1175 | 协同 中继账号失败时一个成员都不动 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1176 | 协同 中继失败的重试计划从失败步骤继续并带着成员 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1177 | 协同 激活返回 502 后改看 status，连上了就算成功 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1178 | 协同 预检：中继端口被占、成员校验失败都不能下发 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1179 | 协同 预检请求是 check_only | 文本 |  | 留在 `web-unit.js`：查的是照搬函数 `collabRunDeploy`、`collabPrecheck` 发出去的请求，和前后几条照搬断言是同一组；这两个函数在 `domain/collabPlan.js` 里和旧分片逐字节相同（npm run domain:check），新页面经 collabStore 下发和预检时的请求另有 `web-vue/tests/stores/collabStore.test.ts`（「预检通过后确认下发…」「共享密钥和 Broker 口令只在本页内存…」）看着 | 不动 |
| 1180 | 协同 重试写组定义前先读，旧 rev 对不上就用读到的 expect_rev，rev 不加号 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1181 | 协同 重试成功后先前激活的成员步骤还在 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1182 | 协同 重试后先前成员仍显示完成 | 改写 | `collabProgressHtml` `collabPill` | `web-vue/tests/components/collabWizard.test.ts`（同名用例） | 已移植 |
| 1183 | 协同 只有激活时刻、本轮没有步骤时显示已激活 | 改写 | `collabProgressHtml` `collabPill` | `web-vue/tests/components/collabWizard.test.ts`（同名用例） | 已移植 |
| 1184 | 协同 轮换时中继已停会再发 broker.start | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1185 | 协同 轮换补启动用的是向导端口 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1186 | 协同 轮换时中继已重载就不再启动 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1187 | 协同 预检向导端口写进 broker status 查询 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1188 | 协同 目标端口空闲时预检可以通过 | 照搬* |  | 留在 `web-unit.js` | 不动 |

## 段 23（M5）异地协同拓扑（规范 047）：布局、连线、边状态

`web-unit.js` 第 4438 行起，31 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 1189 | 拓扑 成员超过 8 个 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1190 | 拓扑 超限写出人数 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1191 | 拓扑 超限原因 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1192 | 拓扑 机器超过 4 台 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1193 | 拓扑 超限写出机器数 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1194 | 拓扑 8 成员 4 机器不超限 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1195 | 拓扑 8 成员都有卡片 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1196 | 拓扑 4 台机器各一个框 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1197 | 拓扑 8 成员 4 机器无重叠且都在框内 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1198 | 拓扑 broker 在顶部居中 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1199 | 拓扑 同一台机器归进一个框 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1200 | 拓扑 机器框包住同机成员 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1201 | 拓扑 只收不发没有出边 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1202 | 拓扑 下载库号是副本 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1203 | 拓扑 每个成员一条 MQTT | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1204 | 拓扑 MQTT 标签是主机和端口 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1205 | 拓扑 相邻双向边上下错开 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1206 | 拓扑 跨节点走底部折线 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1207 | 拓扑 双向折线错开 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1208 | 拓扑 空组不抛 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1209 | 拓扑 超限没有连线 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1210 | 拓扑 空状态 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1211 | 拓扑 收方死信把下载边标红 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1212 | 拓扑 死信边仍记下滞后 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1213 | 拓扑 没有死信也没有滞后是通的 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1214 | 拓扑 发布订阅都连上 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1215 | 拓扑 连接断开是坏的 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1216 | 拓扑 从未收到算滞后 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1217 | 拓扑 不是这条边的死信不算 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1218 | 拓扑 死信可以用 from 指来源 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1219 | 拓扑 没有快照的边是空闲 | 照搬 |  | 留在 `web-unit.js` | 不动 |

## 段 24（M5）异地协同拓扑实况（规范 047 M3 + M4）：livePollMs / liveFallback / liveMerge / liveEvents / 4步向导

`web-unit.js` 第 4588 行起，29 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 1220 | 实况轮询 拓扑视图且可见时每 2 秒一次 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1221 | 实况轮询 列表视图且可见时每 10 秒一次 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1222 | 实况轮询 页面不可见时请求为 0 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1223 | 实况轮询 手动暂停时请求为 0 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1224 | 实况轮询 不在组状态页时为 0 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1225 | 实况轮询 位置参数签名兼容 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1226 | 实况降级 标记 degraded 且给出说明 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1227 | 实况降级 从 running 行提取在途下载且无百分比 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1228 | 实况降级 错误文本去掉查询串不漏哨兵秘密 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1229 | 实况合并 识别正在同步的 6000·s113 与已落盘的 7000·s35 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1230 | 实况合并 下载百分比算成 62% | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1231 | 实况合并 落盘阶段显示落盘中且停止虚线流动 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1232 | 实况合并 刚发布的 MQTT 线带紫点广播 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1233 | 实况合并 增量状态写入节点活动行并保留 task_id | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1234 | 实况合并 10 分钟时间轴固定 20 格 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1235 | 实况合并 阶段与百分比单调不回退 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1236 | 实况事件 小文件未抓到在途时补齐四步重放 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1237 | 实况事件 补齐的四步时间偏移单调递增 | 照搬* |  | 留在 `web-unit.js` | 不动 |
| 1238 | 减少动态效果 CSS 禁用流动与闪烁动画 | 文本 |  | `web-vue/tests/components/collabStatus.test.ts`（同名用例） | 已移植 |
| 1239 | 4步向导 步骤条合并为 4 步 | 改写 | `collabStepsHtml` | `web-vue/tests/components/collabWizard.test.ts`（同名用例） | 已移植 |
| 1240 | 组网教学向导 固定 5 步且缺服务器时第 1 步提示待添加 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1241 | 组网教学向导 有可组网工程时第 2 步提供一键开启向导动作 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1242 | 组网教学向导 向导内嵌填写提示覆盖第 1 至第 4 步 | 改写 | `collabStepTipHtml` | `web-vue/tests/components/collabWizard.test.ts`（同名用例） | 已移植 |
| 1243 | 改分库模式 有密钥时不重写 broker 账号，全员重写 config+group+activate | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1244 | 改分库模式 无内存密钥时先更新 broker.account 再全员重写 config+group+activate | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1245 | 四步合成重放 0ms 立即触发 publish 帧且排队 400/800/1400ms 三帧 | 改写 | `collabScheduleSyntheticReplay` `collabClearReplayTimers` `collabReducedMotion` | `web-vue/tests/stores/collabStore.test.ts`（同名用例） | 已移植 |
| 1246 | 四步合成重放 400ms 触发订阅端 MQTT 投递飞点 | 改写* | `collabScheduleSyntheticReplay` `collabClearReplayTimers` `collabReducedMotion` | `web-vue/tests/stores/collabStore.test.ts`（同名用例） | 已移植 |
| 1247 | 四步合成重放 800ms 触发 CBA 下载虚线流动 | 改写* | `collabScheduleSyntheticReplay` `collabClearReplayTimers` `collabReducedMotion` | `web-vue/tests/stores/collabStore.test.ts`（同名用例） | 已移植 |
| 1248 | 四步合成重放 1400ms 收敛到已落盘终态 | 照搬 |  | 留在 `web-unit.js` | 不动 |

## 段 25（M3）设计库表头排序：按库号、类型、名称、文件大小、模型升/降序排，相同值按库号升序稳定兜底

`web-unit.js` 第 4789 行起，17 条。

| # | 断言 | 类别 | 涉及的非照搬函数 | 去向 | 状态 |
|---:|---|---|---|---|---|
| 1249 | 设计库排序 按库号升序/降序 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1250 | 设计库排序 按类型升序/降序 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1251 | 设计库排序 按名称升序/降序 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1252 | 设计库排序 按文件大小升序/降序（缺大小排最前/最后） | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1253 | 设计库排序 按模型（未生成 < 已生成件数）升序/降序 | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1254 | 设计库一键初始化 筛选全部未初始化库并升序排列 | 改签名 | `uninitializedDbnums` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例） | 已移植 |
| 1255 | isDesignDb 只认空类型、DESI、ISOD | 照搬 |  | 留在 `web-unit.js` | 不动 |
| 1256 | 设计库一键初始化 丢掉元件库、系统库和字典库 | 改签名 | `uninitializedDbnums` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例） | 已移植 |
| 1257 | 设计库表不展示元件库和系统库 | 改写 | `renderDbnums` `syncDbnumsSortHead` `syncDbnumSel` | `web-vue/tests/components/dbnums.test.ts`（同名用例） | 已移植 |
| 1258 | 设计库表只有元件库时写没有设计库 | 改写 | `renderDbnums` `syncDbnumsSortHead` `syncDbnumSel` | `web-vue/tests/components/dbnums.test.ts`（同名用例） | 已移植 |
| 1259 | 一键初始化全部不计元件库和系统库 | 改写 | `syncDbnumSel` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例） | 已移植 |
| 1260 | 一键初始化全部 没有设计库时置灰 | 改写 | `syncDbnumSel` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例） | 已移植 |
| 1261 | 一键初始化全部 2000 个设计库仍可提交 | 改写 | `syncDbnumSel` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例） | 已移植 |
| 1262 | 一键初始化全部 超过 2000 个设计库置灰 | 改写 | `syncDbnumSel` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例） | 已移植 |
| 1263 | 一键初始化全部 元件库和系统库不占 2000 名额 | 改写 | `syncDbnumSel` | `web-vue/tests/stores/dbnumsStore.test.ts`（同名用例） | 已移植 |
| 1264 | 协议 init 库号上限写成 2000 | 文本 |  | 留在 `web-unit.js`：查的是协议和验收文档里写的上限，和页面代码无关 | 不动 |
| 1265 | 验收 AC-06.2 与用户故事把设计库上限写成 2000 | 文本 |  | 留在 `web-unit.js`：查的是协议和验收文档里写的上限，和页面代码无关 | 不动 |
