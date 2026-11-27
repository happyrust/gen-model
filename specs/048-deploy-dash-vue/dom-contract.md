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
| `up-upgrade-key` | 只是备选选择器。旧页面的分片和 `dashboard.html` 里都没有（M6 收口时查过）。`walk.json`、`walk2.json` 填升级密钥那一步的选择器是一串备选，两个页面都靠 `#up-key-input`（它的 placeholder 也带「升级密钥」）命中。新页面不加 |
| `upgrade-key-input` | 同 `up-upgrade-key` |

## data-* 属性（6 个）

`data-act`、`data-pop-act`、`data-site`、`data-svc`、`data-upgrade-key`、`data-view`

`data-upgrade-key` 和上面两个 id 是一回事：只出现在填升级密钥那一步的备选选择器（`input[data-upgrade-key]`）里，旧页面没有这个属性，新页面也不加。
`inventory.mjs` 盘点 id 时把旧标记里没有的单独列在上面这张表里，盘点 data-* 时没分，所以它进了机器名单。
名单里给这一条写了 `absentInLegacy`（原因同上），`verify-dom-contract.mjs --final` 不算它。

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

## 追加：M1 以后补的四份场景（2026-11-25）

名单原来只量了 M0 时的四份场景（`walk.json`、`walk2.json`、`walk-plantui.json`、`walk-watchdog.json`）。M1 到 M4 补的
`walk-shell.json`、`walk-overview.json`、`walk-settings.json`、`walk-servers.json` 用到的条目，用 `inventory.mjs --merge-contract`
追加进 `dom-contract.json`：id 191 个、data-* 12 个、类名 96 个，全局名没有新的。里程碑先按 `survey.mjs` 的 id 前缀表，
对不上的按最先用到它的场景。追加以后跑了 `verify-dom-contract.mjs --write`：M1 到 M3 的条目新页面都已经有，标记为实现；
没实现的全是 M4 的：id 78 个（下表里写着「M4 写」的，加上前面原有的 `site-*`、`up-*` 等）、data-* 3 个、类名 7 个、全局名 2 个。
追加以后的进度：id 205/283，data-* 15/18，类名 105/112，全局名 10/12。以后补场景（M5 的 `walk-collab.json`）也这样追加。

| id | 里程碑 | 所在组件 |
|---|---|---|
| `btn-copy-share-code` | M4 | `ShareSitesModal.vue`（M4 写） |
| `btn-copy-share-link` | M4 | `ShareSitesModal.vue`（M4 写） |
| `btn-dbnums-init-all` | M3 | `DbnumsView.vue` |
| `btn-dbnums-run` | M3 | `DbnumsView.vue` |
| `btn-doctor` | M2 | `HeroStatusRow.vue` |
| `btn-down` | M2 | `HeroStatusRow.vue` |
| `btn-import-reprobe` | M4 | `ImportSitesModal.vue`（M4 写） |
| `btn-log-pause` | M2 | `LogCard.vue` |
| `btn-open-web` | M2 | `HeroStatusRow.vue` |
| `btn-room-rebuild` | M2 | `RoomSummaryCard.vue` |
| `btn-save-redeploy` | M3 | `ConfigView.vue` |
| `btn-server-submit` | M4 | `ServerConnectModal.vue`（M4 写） |
| `btn-server-test` | M4 | `ServerConnectModal.vue`（M4 写） |
| `btn-server-to-import` | M4 | `ServerConnectModal.vue`（M4 写） |
| `btn-sidebar-share` | M4 | `FleetSidebar.vue` |
| `btn-sidebar-toggle` | M1 | `FleetSidebar.vue` |
| `btn-site-import-confirm` | M4 | `ImportSitesModal.vue`（M4 写） |
| `btn-up` | M2 | `HeroStatusRow.vue` |
| `cfg-db-host` | M3 | `ConfigView.vue` |
| `cfg-db-pass` | M3 | `ConfigView.vue` |
| `cfg-db-user` | M3 | `ConfigView.vue` |
| `cfg-dir` | M3 | `ConfigView.vue` |
| `cfg-drift-box` | M3 | `ConfigView.vue` |
| `cfg-e3d-root` | M3 | `ConfigView.vue` |
| `cfg-grp-backend` | M3 | `ConfigView.vue` |
| `cfg-grp-database` | M3 | `ConfigView.vue` |
| `cfg-grp-frontend` | M3 | `ConfigView.vue` |
| `cfg-grp-general` | M3 | `ConfigView.vue` |
| `cfg-grp-rs_server` | M3 | `ConfigView.vue` |
| `cfg-guard-box` | M3 | `ConfigView.vue` |
| `cfg-guard-grid` | M3 | `ConfigView.vue` |
| `cfg-lock-banner` | M3 | `ConfigView.vue` |
| `cfg-lock-text` | M3 | `ConfigView.vue` |
| `cfg-loopback` | M3 | `ConfigView.vue` |
| `cfg-mdb` | M3 | `ConfigView.vue` |
| `cfg-msg` | M3 | `ConfigView.vue` |
| `cfg-nav` | M3 | `ConfigView.vue` |
| `cfg-nav-bar` | M3 | `ConfigView.vue` |
| `cfg-rooms` | M3 | `ConfigView.vue` |
| `cfg-version` | M3 | `ConfigView.vue` |
| `confirm-cancel` | M1 | `ConfirmModal.vue` |
| `dbnum-all` | M3 | `DbnumsView.vue` |
| `dbnum-filter` | M3 | `DbnumsView.vue` |
| `dbnum-room-gate` | M3 | `DbnumsView.vue` |
| `dbnum-room-note` | M3 | `DbnumsView.vue` |
| `dbnum-sel-count` | M3 | `DbnumsView.vue` |
| `dbnums-body` | M3 | `DbnumsView.vue` |
| `dbnums-head` | M3 | `DbnumsView.vue` |
| `fleet-sidebar` | M1 | `FleetSidebar.vue` |
| `foot-left` | M1 | `FooterBar.vue` |
| `foot-right` | M1 | `FooterBar.vue` |
| `hero-chips` | M2 | `HeroStatusRow.vue` |
| `hero-icon` | M2 | `HeroStatusRow.vue` |
| `hero-more` | M2 | `HeroStatusRow.vue` |
| `hero-problem` | M2 | `HeroStatusRow.vue` |
| `i-moon` | M1 | `SvgSprite.vue` |
| `i-sun` | M1 | `SvgSprite.vue` |
| `job-banner` | M2 | `JobBanner.vue` |
| `job-bar` | M2 | `JobBanner.vue` |
| `job-detail` | M2 | `JobBanner.vue` |
| `job-elapsed` | M2 | `JobBanner.vue` |
| `job-out-title` | M2 | `JobsView.vue` |
| `job-out-view` | M2 | `JobsView.vue` |
| `job-title` | M2 | `JobBanner.vue` |
| `jobs-body` | M2 | `JobsView.vue` |
| `kpi-disk` | M2 | `KpiCardsGrid.vue` |
| `kpi-disk-bar` | M2 | `KpiCardsGrid.vue` |
| `kpi-disk-hint` | M2 | `KpiCardsGrid.vue` |
| `kpi-disk-label` | M2 | `KpiCardsGrid.vue` |
| `kpi-disk-unit` | M2 | `KpiCardsGrid.vue` |
| `kpi-disk-val` | M2 | `KpiCardsGrid.vue` |
| `kpi-grid` | M2 | `KpiCardsGrid.vue` |
| `kpi-job` | M2 | `KpiCardsGrid.vue` |
| `kpi-job-f1` | M2 | `KpiCardsGrid.vue` |
| `kpi-job-f2` | M2 | `KpiCardsGrid.vue` |
| `kpi-job-hint` | M2 | `KpiCardsGrid.vue` |
| `kpi-job-ticks` | M2 | `KpiCardsGrid.vue` |
| `kpi-job-unit` | M2 | `KpiCardsGrid.vue` |
| `kpi-job-val` | M2 | `KpiCardsGrid.vue` |
| `kpi-mem` | M2 | `KpiCardsGrid.vue` |
| `kpi-mem-f1` | M2 | `KpiCardsGrid.vue` |
| `kpi-mem-f2` | M2 | `KpiCardsGrid.vue` |
| `kpi-mem-hint` | M2 | `KpiCardsGrid.vue` |
| `kpi-mem-unit` | M2 | `KpiCardsGrid.vue` |
| `kpi-mem-val` | M2 | `KpiCardsGrid.vue` |
| `kpi-svc` | M2 | `KpiCardsGrid.vue` |
| `kpi-svc-f1` | M2 | `KpiCardsGrid.vue` |
| `kpi-svc-f2` | M2 | `KpiCardsGrid.vue` |
| `kpi-svc-ticks` | M2 | `KpiCardsGrid.vue` |
| `kpi-svc-unit` | M2 | `KpiCardsGrid.vue` |
| `kpi-svc-val` | M2 | `KpiCardsGrid.vue` |
| `link-web` | M2 | `HeroStatusRow.vue` |
| `log-card` | M2 | `LogCard.vue` |
| `log-count` | M2 | `LogCard.vue` |
| `log-jump` | M2 | `LogCard.vue` |
| `log-levels` | M2 | `LogCard.vue` |
| `log-search` | M2 | `LogCard.vue` |
| `log-sources` | M2 | `LogCard.vue` |
| `log-view` | M2 | `LogCard.vue` |
| `login-username` | M1 | `TokenLoginModal.vue` |
| `page-alert` | M1 | `HeroStatusRow.vue` |
| `page-alert-btn` | M1 | `HeroStatusRow.vue` |
| `page-alert-text` | M1 | `HeroStatusRow.vue` |
| `q-body` | M2 | `QueueView.vue` |
| `q-chips` | M2 | `QueueView.vue` |
| `q-foot-l` | M2 | `QueueView.vue` |
| `q-foot-r` | M2 | `QueueView.vue` |
| `q-k-day` | M2 | `QueueView.vue` |
| `q-k-day-f1` | M2 | `QueueView.vue` |
| `q-k-day-go` | M2 | `QueueView.vue` |
| `q-k-day-unit` | M2 | `QueueView.vue` |
| `q-k-day-val` | M2 | `QueueView.vue` |
| `q-k-held-f1` | M2 | `QueueView.vue` |
| `q-k-held-val` | M2 | `QueueView.vue` |
| `q-k-run-f1` | M2 | `QueueView.vue` |
| `q-k-run-f2` | M2 | `QueueView.vue` |
| `q-k-run-val` | M2 | `QueueView.vue` |
| `q-k-wait` | M2 | `QueueView.vue` |
| `q-k-wait-f1` | M2 | `QueueView.vue` |
| `q-k-wait-hint` | M2 | `QueueView.vue` |
| `q-k-wait-val` | M2 | `QueueView.vue` |
| `q-paused` | M2 | `QueueView.vue` |
| `q-recent` | M2 | `QueueView.vue` |
| `q-recent-n` | M2 | `QueueView.vue` |
| `q-resume` | M2 | `QueueView.vue` |
| `q-rule` | M2 | `QueueView.vue` |
| `q-run` | M2 | `QueueView.vue` |
| `q-tab-badge` | M2 | `TopHeader.vue` |
| `queue-desc` | M2 | `HeroStatusRow.vue` |
| `queue-switch` | M2 | `HeroStatusRow.vue` |
| `queue-toggle` | M2 | `HeroStatusRow.vue` |
| `rm-btn-room-preview` | M3 | `RoomRulePanel.vue` |
| `rm-btn-room-save` | M3 | `RoomRulePanel.vue` |
| `rm-preset-rm` | M3 | `RoomRulePanel.vue` |
| `rm-room-enabled` | M3 | `RoomRulePanel.vue` |
| `rm-room-extract-rule` | M3 | `RoomRulePanel.vue` |
| `rm-room-keywords` | M3 | `RoomRulePanel.vue` |
| `rm-room-name-rule` | M3 | `RoomRulePanel.vue` |
| `rm-room-noun` | M3 | `RoomRulePanel.vue` |
| `rm-room-panel-depth` | M3 | `RoomRulePanel.vue` |
| `rm-room-preview` | M3 | `RoomRulePanel.vue` |
| `rm-room-preview-body` | M3 | `RoomRulePanel.vue` |
| `rm-room-preview-summary` | M3 | `RoomRulePanel.vue` |
| `rm-room-save-msg` | M3 | `RoomRulePanel.vue` |
| `room-badge` | M2 | `RoomSummaryCard.vue` |
| `room-card` | M2 | `RoomSummaryCard.vue` |
| `room-counts` | M2 | `RoomSummaryCard.vue` |
| `room-empty` | M2 | `RoomSummaryCard.vue` |
| `room-hint` | M2 | `RoomSummaryCard.vue` |
| `room-line` | M2 | `RoomSummaryCard.vue` |
| `room-receipt` | M2 | `RoomSummaryCard.vue` |
| `rooms-filter` | M3 | `RoomsView.vue` |
| `rooms-head` | M3 | `RoomsView.vue` |
| `rooms-lib-btn` | M3 | `RoomsView.vue` |
| `rooms-lib-label` | M3 | `RoomsView.vue` |
| `rooms-match` | M3 | `RoomsView.vue` |
| `rooms-only-empty` | M3 | `RoomsView.vue` |
| `rooms-rule-btn` | M3 | `RoomsView.vue` |
| `rooms-rule-panel` | M3 | `RoomRulePanel.vue` |
| `rooms-sort-members` | M3 | `RoomsView.vue` |
| `rooms-table` | M3 | `RoomsView.vue` |
| `server-err` | M4 | `ServerConnectModal.vue`（M4 写） |
| `server-host` | M4 | `ServerConnectModal.vue`（M4 写） |
| `server-modal` | M4 | `ServerConnectModal.vue`（M4 写） |
| `server-modal-title` | M4 | `ServerConnectModal.vue`（M4 写） |
| `server-name` | M4 | `ServerConnectModal.vue`（M4 写） |
| `server-password` | M4 | `ServerConnectModal.vue`（M4 写） |
| `server-test-msg` | M4 | `ServerConnectModal.vue`（M4 写） |
| `server-username` | M4 | `ServerConnectModal.vue`（M4 写） |
| `share-client-origin` | M4 | `ShareSitesModal.vue`（M4 写） |
| `share-lan-chips` | M4 | `ShareSitesModal.vue`（M4 写） |
| `share-link-out` | M4 | `ShareSitesModal.vue`（M4 写） |
| `share-listen-warn` | M4 | `ShareSitesModal.vue`（M4 写） |
| `share-loopback-box` | M4 | `ShareSitesModal.vue`（M4 写） |
| `share-msg` | M4 | `ShareSitesModal.vue`（M4 写） |
| `share-sec-note` | M4 | `ShareSitesModal.vue`（M4 写） |
| `share-self-host` | M4 | `ShareSitesModal.vue`（M4 写） |
| `share-site-list` | M4 | `ShareSitesModal.vue`（M4 写） |
| `share-with-token` | M4 | `ShareSitesModal.vue`（M4 写） |
| `site-import-input` | M4 | `ImportSitesModal.vue`（M4 写） |
| `site-import-modal` | M4 | `ImportSitesModal.vue`（M4 写） |
| `site-import-msg` | M4 | `ImportSitesModal.vue`（M4 写） |
| `site-import-preview` | M4 | `ImportSitesModal.vue`（M4 写） |
| `site-import-switch` | M4 | `ImportSitesModal.vue`（M4 写） |
| `site-share-modal` | M4 | `ShareSitesModal.vue`（M4 写） |
| `target-server-select` | M1 | `TopHeader.vue` |
| `theme-ico` | M1 | `TopHeader.vue` |
| `top-host` | M1 | `TopHeader.vue` |
| `view-dbnums` | M1 | `DbnumsView.vue` |
| `view-queue` | M1 | `QueueView.vue` |
| `view-tabs` | M1 | `TopHeader.vue` |

data-*：`data-base`、`data-cfg-goto`、`data-db`、`data-del`、`data-edit`、`data-idx`、`data-lan-host`（M4）、`data-lib`、`data-lv`、`data-share-key`（M4）、`data-sort`、`data-src`

类名：`brand`、`btn-sm`、`card-head`、`cfg-group`、`cfg-guard-item`、`chip`、`col-cpu`、`col-hist`、`col-mem`、`col-state`、`col-up`、`col-ver`、`collapsed`、`danger`、`dark`、`doc-head`、`doc-notes`、`dot`、`empty-cell`、`flag`、`flash`、`footer-bar`、`form-actions`、`ghost`、`held`、`hero-row`、`job-none`、`job-out`、`job-sum`、`k`、`kpi-bar`、`line`、`link-btn`、`log-empty`、`log-line`、`log-right`、`metric-val`、`modal`、`modal-body`、`modal-foot`、`modal-head-tools`（M4）、`ok`、`pick`、`pop-row`、`pop-row-text`、`pop-sep`、`pop-title`、`primary`、`q-bar-label`、`q-bar-pct`、`q-bar-row`、`q-note`、`q-recent-row`、`q-recent-stat`、`q-recent-summary`、`q-recent-tick`、`q-run-foot`、`q-run-head`、`q-run-id`、`q-run-title`、`q-step`、`rooms-lib-n`、`rooms-lib-name`、`rooms-lib-opt`、`row-acts`、`selected`、`share-probe`（M4）、`share-row`（M4）、`share-row-sub`（M4）、`share-row-title`（M4）、`share-sel-bar`（M4）、`share-tok-tag`（M4）、`site-del`、`site-edit`、`site-main`、`site-name`、`site-row`、`site-sub`、`site-word`、`skel`、`spark`、`spin`、`src`、`st`、`st-why`、`sub-row`、`svc-row`、`svc-sub`、`svc-ttl`、`tick`、`toast-text`、`top-right`、`topbar`、`v`、`ver-main`、`x`

## 追加：M5 补的场景 `walk-collab.json`（2026-11-25）

`walk-collab.json` 用到的条目照样用 `inventory.mjs --merge-contract` 追加进 `dom-contract.json`：id 17 个、data-* 17 个、类名 5 个，全局名没有新的
（场景只看页面上看得见的标题、按钮、输入框，不读旧页面的全局变量）。`view-collab`、`tab-collab` 新页面已经有（空容器、一直藏着的页签），其余是 M5 要写的。

| id | 里程碑 | 所在组件 |
|---|---|---|
| `view-collab` | M1 | `CollabView.vue` |
| `tab-collab` | M5 | `TopHeader.vue`（页签已在，显隐 M5 写） |
| `collab-body` | M5 | `CollabView.vue`（M5 写） |
| `collab-summary` | M5 | `CollabView.vue`（M5 写） |
| `collab-tools` | M5 | `CollabView.vue`（M5 写） |
| `collab-op-modal` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-op-title` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-op-ok` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-op-cancel` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-op-dissolve` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-op-remove` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-op-rotate` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-dissolve-input` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-dissolve-steps` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-remove-rotate` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-remove-steps` | M5 | `CollabOpModal.vue`（M5 写） |
| `collab-rotate-steps` | M5 | `CollabOpModal.vue`（M5 写） |

data-*（M5）：`data-collab-act`、`data-collab-assign-check`、`data-collab-db`、`data-collab-define`、`data-collab-field`、`data-collab-list`、`data-collab-member-head`、
`data-collab-project`、`data-collab-slot`、`data-collab-status-kpis`、`data-collab-status-top`、`data-collab-topo-detail`、`data-collab-topo-host`、`data-edge-key`、
`data-member`、`data-node-key`、`data-step`

类名（M5）：`ct-guide-tab-on`、`ct-kpi`、`ct-kpi-label`、`ct-kpi-val`、`ct-members`

场景对页面另有几处依赖，新页面一并保持：

- 发请求每次现取 `window.fetch`：场景在点「异地协同」页签之前替换它，中继的三个接口在场景里作答（见 `acceptance/baseline-2026-11-24.md` 的 M5 一节）。
- 共享密钥和 broker 口令每次现取 `crypto.getRandomValues` 生成：场景换成固定种子，新旧页面生成的密钥要一样，请求对拍连密钥摘要一起比。
- 按钮「灰着」认 `disabled` 或 `aria-disabled="true"`（旧页面协同页的按钮用后一种）。
- 「下一步」「上一步」「下发并激活」「返回」这些按钮不在 `#collab-body` 里，场景在整个 `#view-collab` 里找第一个看得见的。

## C10 输入框的值以页面上的为准（M1 新增）

场景有 6 步直接给输入框的 `value` 赋值、不派发 `input` 事件（`walk.json` 第 11、67、79、92、104 步，改的是登录框和创建站点向导；
第 104 步在 T403 拆开第 102 步以前是第 103 步），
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
| **派发事件以后在同一步里马上读页面**：MDB 名称改回去、派发 `change`，接着读 `#site-mdb-msg` | `walk.json` 原第 102 步（M4 开工后发现） | **新页面保持不了**：状态改了以后下一拍才重画。场景拆成两步（改值派发事件一步、读提示一步），旧页面上重跑结果和请求与基线相同（T403） |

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
