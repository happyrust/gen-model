# 页面契约台账（Spec 048）

由 `web-vue/scripts/inventory.mjs --write` 生成骨架，之后手工维护。重新生成会覆盖手工填的内容，所以默认不覆盖已有文件。

走查场景（4 份，238 步）依赖的页面元素和全局名。规则见 plan.md §3.6 的 C1–C9。机器可读的名单在 `web-vue/scripts/dom-contract.json`，由 `verify-dom-contract.mjs` 校验。

## 元素 id（92 个）

| id | 里程碑 | 所在组件 |
|---|---|---|
| `btn-create-site` | M4 | |
| `btn-open-upgrade` | M2 | `ServicesCard.vue`（按钮在；点了打开的弹窗在 M4） |
| `btn-pkg-compare` | M2 | `ServicesCard.vue`（按钮在；点了要做的对比在 M4） |
| `btn-refresh-versions` | M2 | `ServicesCard.vue` |
| `btn-site-done` | M4 | |
| `btn-theme` | M1 | `TopHeader.vue` |
| `btn-up-apply` | M4 | |
| `btn-up-rollback` | M4 | |
| `btn-up-stage-only` | M4 | |
| `cfg-code` | M3 | |
| `cfg-name` | M3 | |
| `cfg-name-msg` | M3 | |
| `cfg-port-be` | M3 | |
| `cfg-port-db` | M3 | |
| `cfg-port-fe` | M3 | |
| `cfg-port-rs` | M3 | |
| `cfg-target-label` | M3 | |
| `cmp-server-select` | M2 | `ServicesCard.vue` |
| `confirm-body` | M1 | `ConfirmModal.vue` |
| `confirm-modal` | M1 | `ConfirmModal.vue` |
| `confirm-ok` | M1 | `ConfirmModal.vue` |
| `confirm-title` | M1 | `ConfirmModal.vue` |
| `conn-text` | M1 | `HeroStatusRow.vue` |
| `fleet-rows` | M1 | `FleetSidebar.vue` |
| `hero-count` | M2 | `HeroStatusRow.vue`（M1 只占位，M2 接上） |
| `hero-fix-btn` | M2 | `HeroStatusRow.vue`（M1 只占位，M2 接上） |
| `hero-title` | M2 | `HeroStatusRow.vue`（M1 只占位，M2 接上） |
| `link-api` | M2 | `HeroStatusRow.vue`（M1 只占位，M2 接上） |
| `link-be` | M2 | `HeroStatusRow.vue`（M1 只占位，M2 接上） |
| `login-password` | M1 | `TokenLoginModal.vue` |
| `pop` | M1 | `AppPopover.vue` |
| `preset-local` | M4 | |
| `rooms-body` | M3 | |
| `rooms-notes` | M3 | |
| `rooms-summary` | M3 | |
| `services-card` | M2 | `ServicesCard.vue` |
| `services-tbody` | M2 | `ServicesCard.vue` |
| `site-code` | M4 | |
| `site-dir` | M4 | |
| `site-done` | M4 | |
| `site-done-cmd` | M4 | |
| `site-done-ports` | M4 | |
| `site-done-title` | M4 | |
| `site-e3d-root` | M4 | |
| `site-gate` | M4 | |
| `site-gate-config` | M4 | |
| `site-gate-text` | M4 | |
| `site-gate-title` | M4 | |
| `site-loopback` | M4 | |
| `site-mdb` | M4 | |
| `site-mdb-msg` | M4 | |
| `site-modal` | M4 | |
| `site-modal-title` | M4 | |
| `site-msg` | M4 | |
| `site-name` | M4 | |
| `site-name-msg` | M4 | |
| `site-port-be` | M4 | |
| `site-port-db` | M4 | |
| `site-port-fe` | M4 | |
| `site-port-rs` | M4 | |
| `site-select-wrap` | M1 | `TopHeader.vue` |
| `site-target-host` | M4 | |
| `svc-upgrade-modal` | M4 | |
| `target-site-select` | M1 | `TopHeader.vue` |
| `tip` | M1 | `AppTooltip.vue` |
| `toasts` | M1 | `AppToast.vue` |
| `token-err` | M1 | `TokenLoginModal.vue` |
| `token-modal` | M1 | `TokenLoginModal.vue` |
| `token-modal-title` | M1 | `TokenLoginModal.vue` |
| `up-cur-bytes` | M4 | |
| `up-cur-path` | M4 | |
| `up-cur-sha` | M4 | |
| `up-cur-time` | M4 | |
| `up-cur-ver` | M4 | |
| `up-diff-banner` | M4 | |
| `up-file-single` | M4 | |
| `up-key-input` | M4 | |
| `up-logs` | M4 | |
| `up-modal-title` | M4 | |
| `up-new-bytes` | M4 | |
| `up-new-path` | M4 | |
| `up-progress-pct` | M4 | |
| `up-progress-text` | M4 | |
| `up-site-note` | M4 | |
| `up-svc-tabs` | M4 | |
| `view-config` | M1 | `ConfigView.vue`（M1 是空容器） |
| `view-jobs` | M1 | `JobsView.vue`（M1 是空容器，M2 接上） |
| `view-overview` | M1 | `OverviewView.vue`（M1 是空容器，M2 接上） |
| `view-rooms` | M1 | `RoomsView.vue`（M1 是空容器） |
| `wd-desc` | M2 | `ServicesCard.vue` |
| `wd-switch` | M2 | `ServicesCard.vue` |
| `wd-toggle` | M2 | `ServicesCard.vue` |

场景的选择器里还出现了下面这些 id。它们不在旧的静态标记里，是运行时生成的，或者只是备选选择器。逐个确认后写明结论：

| id | 结论 |
|---|---|
| `up-upgrade-key` | |
| `upgrade-key-input` | |

## data-* 属性（6 个）

`data-act`、`data-pop-act`、`data-site`、`data-svc`、`data-upgrade-key`、`data-view`

## 类名（16 个）

`active`、`bad`、`err`、`hidden`、`off`、`on`、`pop-item`、`seg-btn`、`site-kid`、`site-kid-name`、`site-kid-tag`、`st-pill`、`toast`、`warn`、`wd-line`、`why`

## 全局名（12 个）

只在 `src/compat/walkBridge.ts` 里挂到 `window`。

| 名字 | 旧代码里是 | 场景中用到 | 新代码转给谁 |
|---|---|---:|---|
| `getActiveToken` | 函数（c0-servers.js） | 29 | `fleetStore.getActiveToken()` |
| `curSite` | let 变量（c0-servers.js） | 8 | 只读取值，读 `fleetStore.curSite` |
| `api` | 函数（c1-core.js） | 4 | `apiClient.api()`，按旧签名的四个参数转过去；不绑定纪元，答复总是交回给场景 |
| `Tip` | const 变量（c1-core.js） | 3 | `uiStore` 的 `tipHide()`、`tipNow()`、`tipSync()` |
| `siteRows` | let 变量（c0-servers.js） | 3 | 只读取值，读 `fleetStore.siteRows` |
| `loadAgentInfo` | 函数（c2-status.js） | 2 | `fleetStore.loadAgentInfo()` |
| `agentInfo` | let 变量（c1-core.js） | 2 | 只读取值，读 `fleetStore.agentInfo` |
| `siteMode` | let 变量（f3-site.js） | 2 | M4 |
| `switchView` | 函数（c3-actions.js） | 2 | `uiStore.switchView()` |
| `curView` | let 变量（c1-core.js） | 2 | 只读取值，读 `uiStore.curView` |
| `isLocalServiceRunning` | 函数（f2-config.js） | 1 | `domain/config.js` 里照搬的同名函数 |
| `createAndStartSite` | 函数（f3-site.js） | 1 | M4 |

## C10 输入框的值以页面上的为准（M1 新增）

场景有 6 步直接给输入框的 `value` 赋值、不派发 `input` 事件（`walk.json` 第 11、67、79、92、103 步，改的是登录框和创建站点向导），
靠的是旧代码「动手那一刻才从页面上读值」。所以新页面的表单也这样做：

- 输入框不用 `v-model`。绑了状态的话，状态里还是旧值，组件下一次重画会把输入框改回去。
- 要用值的时候（提交、校验）从元素上现读；要预填或清空的时候直接写元素的 `value`。
- 需要边输边校验的，监听 `input`、`change` 事件，不靠绑定。
- 下拉框同理：场景改 `value` 以后会派发 `change`，处理函数从事件的元素上读值。

`tests/components/overlays.test.ts` 里有一条用例专门看着这件事（直接改 `value`、重画以后不会被改回去）。

## 场景对页面的其他依赖（M1 补查）

M0 盘点的是 id、`data-*`、类名和全局名。把 4 份场景的选择器逐条看过以后，还有下面几种，新页面一并保持：

| 依赖 | 出现在 | 怎么保持 |
|---|---|---|
| 按钮的文字：`.pop-item`「版本与升级」、`#hero-fix-btn`「开始配置」、`#svc-upgrade-modal button`「关闭」 | `walk.json`、`walk2.json` | 文案不改（方案 §1.3） |
| `aria-label`：`#site-modal button[aria-label='关闭']`，升级密钥输入框的备选选择器 `input[aria-label*='升级密钥']`、`input[placeholder*='升级密钥']` | `walk.json`、`walk2.json` | `aria-label`、`placeholder` 照抄旧标记 |
| 标签结构：`#services-tbody tr`、`tr[data-svc=…]`、`#rooms-body tr`、`#view-jobs tbody tr`、`#up-svc-tabs .seg-btn.active` | 四份都有 | 表格还是表格，行还是 `tr` |
| **内联事件属性**：`button[onclick='openSiteModal()']` | `walk.json` 第 76 步 | **新页面保持不了**，见下 |

**`button[onclick='openSiteModal()']` 这一处（2026-11-24 已定按办法 1 做）。** 新页面不写内联事件属性（ESLint 报错级，方案 §4.1），也没有 `openSiteModal` 这个全局名。当时列的两个办法：

1. （已采纳）M4 开工前，把场景里这一步的选择器换成 `button[aria-label='创建站点']`（旧标记里这个按钮本来就有这个 `aria-label`，旧页面不用改），在旧页面上重跑 `walk.json`，确认结果和请求记录与原基线一样。只改这一步的选择器，点的还是同一个按钮。
2. 新页面给这个按钮留一个真的 `onclick="openSiteModal()"`，再加第 13 个全局名。这要为它单独关掉一条门禁，不建议。

新页面里这个按钮从 M1 起就按办法 1 写（有 `aria-label`，没有 `onclick` 属性）。场景的改动在 T401（看板 CT-18）做。

## 有意的差别（M1）

新页面和旧页面在页面结构上不一样、而且是有意这样做的地方。都不在场景依赖的范围里。

| 差别 | 原因 |
|---|---|
| 弹窗不再带 `data-close="函数名"` | 旧代码按 Esc 时用它到 `window` 上找关闭函数。新页面的弹窗在 `uiStore` 登记自己的关闭做法，不经过 `window` |
| 所有元素都没有 `onclick`、`onchange`、`onkeydown` 属性 | 事件在模板里用 `@事件` 绑定 |
| `body` 带一个 `data-v-app` 属性，子元素首尾各有一个空文本节点 | 应用直接挂在 `body` 上（旧样式把 `body` 当纵向弹性容器，顶栏、主体、页脚、弹窗必须是它的直接子元素） |
| `#tip`、`#pop` 一直带着 `style="left:…;top:…"` | 位置由状态绑定；旧页面是第一次显示时才写 |
| `#top-host` 还没读到状态时没有提示 | 旧页面切换目标后、新状态到达前会留着上一个站点的提示 |

## 有意的差别（M2）

| 差别 | 原因 |
|---|---|
| 还没读到状态时（刚打开、刚切换目标），四张卡上不带上一份状态留下的提示 | 旧页面这时只把数字换成占位，提示还是上一个目标的，和上面 `#top-host` 是同一类。读到过状态以后，旧页面那几处「提示没清」的现象照样保留（比如后端停了以后，「后端任务」卡上空着的那一条还带着上次的提示），这一点对拍要求一致 |
| 下拉框（服务器、站点、对比服务器）的选中项由指令 `v-select-value` 写到元素的 `value` 上 | 用框架的 `:value` 或 `:selected` 绑定，会在元素上多出旧页面没有的属性；指令只改选中状态，页面结构和旧页面一样。不算页面上的差别，记在这里是提醒后面的下拉框都这样写 |

## 暂时的差别

做到对应的里程碑就消失。M6 出口时这张表应该是空的（看板 CT-32 收口检查）。

| 差别 | 到哪个里程碑消失 |
|---|---|
| 「异地协同」页签（`#tab-collab`）一直藏着。旧页面在代理有 `collab.v1` 能力时会显示它 | M5 |
| 这些入口点了只弹一条「在新页面里还没做」的消息：创建站点、连接服务器、编辑服务器、分享站点配置、导入分享的站点（M1 起），版本与升级、对比本地包、版本推送、对比下拉框里的「添加…」、首屏的「开始配置…」（M2 起） | M4（看板 CT-22 收口） |
| 服务菜单的「设置…」只切到设置页，不滚到对应的分组 | M3 |
| 设计库、房间、设置、异地协同四页还是空容器 | M3、M5 |

## 豁免表

旧页面有、新页面决定不保留的 id，在这里登记原因（契约 C1）。

| id | 原因 | 登记于 |
|---|---|---|
