# 函数去向表（Spec 048）

由 `web-vue/scripts/inventory.mjs --write` 生成骨架，之后手工维护。重新生成会覆盖手工填的内容，所以默认不覆盖已有文件。

旧面板 740 个顶层函数（含 1 个类）：照搬 260 个，改签名 65 个，重写 415 个。分类口径见 plan.md §2.2。

- **照搬**：已经在 `web-vue/src/domain/`，由同步检查保证和旧分片逐字节一致。
- **改签名**：轮到所属里程碑时，把读到的状态或环境值改成入参后写进 `domain/`，在「去向」里填新签名。
- **重写**：由 store、组件或模板取代，在「去向」里填接替它的文件和名字。

「原因」一栏里，前面没有「经由调用」的是函数自己直接做的事，带「经由调用」的是它调用的函数带来的。

## c0-servers.js（80 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `normalizeServerBase` | 12 | 19 | 照搬 |  | `domain/servers.js` |
| `consumeUrlHashToken` | 32 | 22 | 重写 | 读环境值、碰 DOM、存储或网络 | `domain/servers.js` `takeHashToken(loc, hist, store, tokenKey)`，由 `fleetStore` 在创建时调 |
| `utf8ToBase64Url` | 57 | 14 | 照搬 |  | `domain/servers.js` |
| `base64UrlToUtf8` | 72 | 17 | 照搬 |  | `domain/servers.js` |
| `isLoopbackOriginOrHost` | 90 | 11 | 照搬 |  | `domain/servers.js` |
| `maskTokenPreview` | 102 | 6 | 照搬 |  | `domain/servers.js` |
| `sanitizeStrictShareOrigin` | 109 | 6 | 照搬 |  | `domain/servers.js` |
| `encodeSiteSharePayload` | 116 | 34 | 照搬 |  | `domain/servers.js` |
| `normalizeParsedShareObject` | 151 | 26 | 照搬 |  | `domain/servers.js` |
| `parseSiteShareInput` | 178 | 61 | 照搬 |  | `domain/servers.js` |
| `planSiteShareMerge` | 240 | 54 | 照搬 |  | `domain/servers.js` |
| `consumeUrlHashImport` | 295 | 21 | 重写 | 读环境值、碰 DOM、存储或网络 | `domain/servers.js` `takeHashImport(loc, hist)`，由 `fleetStore` 在创建时调 |
| `isSiteName` | 320 | 6 | 照搬 |  | `domain/servers.js` |
| `loadCurSites` | 326 | 8 | 重写 | 碰 DOM、存储或网络 | `domain/servers.js` `parseCurSites(raw)` |
| `rememberedSite` | 334 | 5 | 重写 | 经由调用：碰 DOM、存储或网络 | `domain/servers.js` `rememberedSiteIn(all, base)`；`fleetStore.rememberedSite` |
| `rememberSite` | 340 | 6 | 重写 | 碰 DOM、存储或网络 | `domain/servers.js` `withRememberedSite(all, base, name)`；`fleetStore.rememberSite` |
| `loadSavedServers` | 366 | 23 | 重写 | 碰 DOM、存储或网络、读环境值 | `domain/servers.js` `parseSavedServers(raw, origin)`；`fleetStore.loadSavedServers` |
| `saveServerEntry` | 390 | 24 | 重写 | 读环境值、读写顶层状态、碰 DOM、存储或网络 | `domain/servers.js` `upsertServerEntry(list, b, tok, meta)`；`fleetStore.saveServerEntry` |
| `getTokenForBase` | 415 | 5 | 重写 | 读环境值、读写顶层状态；经由调用：碰 DOM、存储或网络 | `fleetStore.getTokenForBase` |
| `getActiveToken` | 421 | 3 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络 | `fleetStore.getActiveToken` |
| `renderServerSelect` | 425 | 27 | 重写 | 拼 HTML、读环境值、读写顶层状态；经由调用：碰 DOM、存储或网络 | `TopHeader.vue` 和 `UpgradeModal.vue` 的服务器下拉框（`fleetStore.serverChoices`） |
| `onModalTargetServerChange` | 453 | 27 | 重写 | 读写顶层状态；经由调用：拼 HTML、读环境值、碰 DOM、存储或网络 | `upgradeStore.onModalTargetServerChange(val)`（返回 false 时 `UpgradeModal.vue` 把下拉框放回当前服务器） |
| `applySidebarState` | 481 | 8 | 重写 | 经由调用：碰 DOM、存储或网络 | `uiStore.sidebarCollapsed`，`FleetSidebar.vue` |
| `toggleSidebar` | 490 | 7 | 重写 | 碰 DOM、存储或网络 | `uiStore.toggleSidebar` |
| `summarizeSiteHealth` | 506 | 3 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络、拼 HTML、读环境值 | `domain/status.js` `summarizeSiteHealth(st, agentInfo)` |
| `siteList` | 510 | 10 | 重写 | 读环境值；经由调用：碰 DOM、存储或网络 | `fleetStore.serverRows` |
| `renderFleetSidebar` | 521 | 33 | 重写 | 拼 HTML、读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络 | `FleetSidebar.vue` |
| `siteMarkHtml` | 555 | 4 | 重写 | 拼 HTML | `FleetSidebar.vue` 里的 `SiteMark` |
| `hasSitesCap` | 563 | 3 | 改签名 | 读写顶层状态 | `domain/servers.js` `hasSitesCap(agentInfo)` |
| `shownSites` | 567 | 5 | 改签名 | 读写顶层状态 | `domain/servers.js` `shownSites(siteRows)`；`fleetStore.sites` |
| `siteKey` | 573 | 3 | 照搬 |  | `domain/servers.js` |
| `siteTitle` | 576 | 3 | 照搬 |  | `domain/servers.js` |
| `curSiteName` | 580 | 5 | 改签名 | 读写顶层状态 | `domain/servers.js` `curSiteName(curSite, siteRows)` |
| `siteRowInfo` | 588 | 14 | 改签名 | 读写顶层状态 | `domain/servers.js` `siteRowInfo(row, ctx)` |
| `siteKidsHtml` | 604 | 27 | 重写 | 拼 HTML、读写顶层状态 | `FleetSidebar.vue` |
| `renderSiteSelect` | 633 | 15 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `TopHeader.vue` 的站点下拉框 |
| `onSiteSelectChange` | 649 | 3 | 重写 | 经由调用：读写顶层状态、读环境值、碰 DOM、存储或网络、拼 HTML | `TopHeader.vue` |
| `cfgTargetText` | 654 | 4 | 改签名 | 读写顶层状态、读环境值 | `domain/servers.js` `cfgTargetText(ctx)`（设置页在 M3 用上） |
| `upgradeOffWhy` | 662 | 3 | 改签名 | 读写顶层状态 | `domain/servers.js` `upgradeOffWhy(curSite)`（服务行的版本格、行菜单、`upgradeStore.entries` / `cmpSelect` 用） |
| `upgradeModalOpen` | 665 | 4 | 重写 | 经由调用：碰 DOM、存储或网络 | `uiStore.isModalOpen('svc-upgrade-modal')` |
| `renderUpgradeEntries` | 677 | 5 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络 | `upgradeStore.entries`（computed），按钮由 `views/overview/ServicesCard.vue` 画；弹窗里那行说明是 `upgradeStore.siteNote` |
| `renderSiteLevel` | 684 | 7 | 重写 | 经由调用：碰 DOM、存储或网络、读写顶层状态、读环境值、拼 HTML | 删除：站点清单和当前站点是响应式的，用到的地方自己跟着变 |
| `loadSites` | 693 | 18 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `fleetStore.loadSites` |
| `settleCurSite` | 714 | 19 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `fleetStore.settleCurSite` |
| `leaveLostSite` | 736 | 6 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `fleetStore.leaveLostSite` |
| `switchSite` | 744 | 5 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `fleetStore.switchSite` |
| `removeSavedServer` | 750 | 24 | 重写 | 碰 DOM、存储或网络、读写顶层状态；经由调用：读环境值、拼 HTML | `fleetStore.removeSavedServer`（升级密钥、版本清单、对比服务器的清理在 M4 接上） |
| `probeAllSites` | 775 | 36 | 重写 | 读写顶层状态、碰 DOM、存储或网络、读环境值；经由调用：拼 HTML | `fleetStore.probeAll`，请求在 `apiClient.probeSummary` |
| `switchTargetServer` | 816 | 51 | 重写 | 读环境值、读写顶层状态、碰 DOM、存储或网络；经由调用：拼 HTML | `fleetStore.switchTarget`，各 store 的清理和重新取数挂在 `onTargetSwitch` 上（顺序在 `stores/boot.ts`） |
| `onServerSelectChange` | 868 | 13 | 重写 | 经由调用：拼 HTML、读环境值、读写顶层状态、碰 DOM、存储或网络 | `TopHeader.vue` |
| `promptAddServer` | 882 | 16 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `fleetStore.promptAddServer` |
| `promptAddCompareServer` | 899 | 16 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `fleetStore.promptAddCompareServer`（对比下拉框里的「添加…」由 `upgradeStore.onCompareServerChange` 调） |
| `openEditServerModal` | 916 | 19 | 重写 | 读环境值、读写顶层状态；经由调用：碰 DOM、存储或网络 | `fleetStore.openEditServerModal` |
| `closeServerModal` | 936 | 5 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `fleetStore.closeServerModal` |
| `testServerModalConnection` | 942 | 80 | 重写 | 读环境值、读写顶层状态、碰 DOM、存储或网络 | `fleetStore.testServerForm`（输入框的值由 `ServerConnectModal.vue` 读了传进来；不经 api() 的请求走 `apiClient.rawRequest`） |
| `submitServerModal` | 1023 | 86 | 重写 | 读写顶层状态、读环境值、碰 DOM、存储或网络；经由调用：拼 HTML | `fleetStore.submitServerForm`；对比服务器改选、升级密钥挪地址这两步经 `onServerEdit` 的钩子（`boot.ts` 登记） |
| `copyTextWithFallback` | 1113 | 25 | 重写 | 读环境值、碰 DOM、存储或网络 | `services/clipboard.ts` 的 `copyText` |
| `collectShareSiteCandidates` | 1139 | 25 | 重写 | 读写顶层状态、碰 DOM、存储或网络、读环境值 | `fleetStore` 模块私有（当前站点好不好由 `statusStore` 经 `bindActiveSiteInfo` 给） |
| `getLocalAgentLanIps` | 1165 | 4 | 改签名 | 读写顶层状态 | 删除：旧代码里没有调用处 |
| `defaultHostIp` | 1170 | 15 | 改签名 | 读写顶层状态、读环境值 | `domain/servers.js` 的 `defaultHostIp(base, agentInfo, pageHostname)` |
| `ensureLocalAgentLanIps` | 1186 | 13 | 重写 | 碰 DOM、存储或网络、读写顶层状态 | `fleetStore` 模块私有 |
| `renderShareLoopbackHelper` | 1200 | 30 | 重写 | 拼 HTML、读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络 | `fleetStore` 模块私有（算 `shareForm` 的 loopShown、chips、listenWarn）；`ShareSitesModal.vue` 画 |
| `renderShareSiteChecklist` | 1231 | 15 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `fleetStore` 模块私有（出 `shareForm.rows`）；`ShareSitesModal.vue` 画 |
| `refreshShareOutput` | 1247 | 62 | 重写 | 拼 HTML、读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络 | `fleetStore.refreshShareOutput`（三个输入由 `ShareSitesModal.vue` 登记的 reader 现读） |
| `openShareSitesModal` | 1310 | 21 | 重写 | 读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络、拼 HTML | `fleetStore.openShareSitesModal` |
| `closeShareSitesModal` | 1332 | 3 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络 | `fleetStore.closeShareSitesModal` |
| `toggleAllShareSites` | 1336 | 6 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `fleetStore.toggleAllShareSites` |
| `onShareSelfHostInput` | 1343 | 3 | 重写 | 经由调用：拼 HTML、读写顶层状态、读环境值、碰 DOM、存储或网络 | `ShareSitesModal.vue`：地址框的 input 事件直接调 `fleetStore.refreshShareOutput` |
| `copyShareOutput` | 1347 | 15 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `fleetStore.copyShareOutput` |
| `switchManualToImportModal` | 1363 | 4 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络、拼 HTML、读环境值 | `fleetStore.switchManualToImport` |
| `switchImportToManualAdd` | 1368 | 4 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络 | `fleetStore.switchImportToManual` |
| `syncImportConfirmButton` | 1373 | 6 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `ImportSitesModal.vue`：按钮的字和灰不灰由 `fleetStore.importPicked` 的个数算出 |
| `renderImportPreviewList` | 1380 | 27 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `ImportSitesModal.vue`（`fleetStore.importForm.items`） |
| `probeImportCandidates` | 1408 | 48 | 重写 | 读写顶层状态、读环境值、碰 DOM、存储或网络 | `fleetStore.probeImportCandidates` |
| `applyParsedImportResult` | 1457 | 25 | 重写 | 读写顶层状态、碰 DOM、存储或网络、读环境值；经由调用：拼 HTML | `fleetStore` 模块私有 |
| `onImportInputChanged` | 1483 | 13 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `fleetStore.onImportInput` |
| `openImportSitesModal` | 1497 | 24 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `fleetStore.openImportSitesModal` |
| `closeImportSitesModal` | 1522 | 4 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `fleetStore.closeImportSitesModal` |
| `confirmImportSites` | 1527 | 50 | 重写 | 读写顶层状态、读环境值、碰 DOM、存储或网络；经由调用：拼 HTML | `fleetStore.confirmImportSites`；对比服务器重读、本页令牌换了以后的重新取数经 `onServerEdit` 的钩子 |
| `checkPendingHashImport` | 1578 | 7 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `stores/boot.ts` 的 `openPendingImport` → `fleetStore.openImportSitesModal` |

## c1-core.js（41 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `byId` | 4 | 1 | 重写 | 碰 DOM、存储或网络 | 删除：模板绑定取代按 id 改页面 |
| `esc` | 5 | 3 | 照搬 |  | `domain/core.js` |
| `safeUrl` | 8 | 23 | 改签名 | 读环境值 | `domain/core.js` `safeUrl(raw, origin)` |
| `icon` | 31 | 3 | 重写 | 拼 HTML | `components/icons/AppIcon.vue` |
| `sleep` | 34 | 1 | 照搬 |  | `domain/core.js` |
| `pad2` | 35 | 1 | 照搬 |  | `domain/core.js` |
| `fmtClock` | 36 | 1 | 照搬 |  | `domain/core.js` |
| `fmtNow` | 37 | 1 | 照搬 |  | `domain/core.js` |
| `parseTs` | 38 | 1 | 照搬 |  | `domain/core.js` |
| `fmtDateTime` | 39 | 6 | 照搬 |  | `domain/core.js` |
| `fmtDur` | 46 | 14 | 照搬 |  | `domain/core.js` |
| `fmtSpan` | 61 | 7 | 照搬 |  | `domain/core.js` |
| `fmtAgo` | 68 | 7 | 照搬 |  | `domain/core.js` |
| `fmtGb` | 75 | 1 | 照搬 |  | `domain/core.js` |
| `fmtMem` | 76 | 1 | 照搬 |  | `domain/core.js` |
| `fmtPct` | 77 | 1 | 照搬 |  | `domain/core.js` |
| `fmtFileSize` | 78 | 6 | 照搬 |  | `domain/core.js` |
| `hostOf` | 84 | 1 | 照搬 |  | `domain/core.js` |
| `timeoutSignal` | 85 | 6 | 照搬 |  | `domain/core.js` |
| `setText` | 93 | 1 | 重写 | 经由调用：碰 DOM、存储或网络 | 删除：模板绑定取代 |
| `setHtml` | 94 | 1 | 重写 | 经由调用：碰 DOM、存储或网络 | 删除：模板绑定取代 |
| `setTip` | 95 | 5 | 照搬 |  | `domain/core.js` |
| `setHidden` | 100 | 1 | 重写 | 经由调用：碰 DOM、存储或网络 | 删除：模板里绑 `.hidden` 类 |
| `setOff` | 102 | 7 | 重写 | 经由调用：碰 DOM、存储或网络 | 删除：模板里绑 `aria-disabled` 和 `data-tip` |
| `toast` | 257 | 29 | 重写 | 拼 HTML、碰 DOM、存储或网络 | `uiStore.toast`，`AppToast.vue` |
| `focusables` | 291 | 4 | 照搬 |  | `domain/core.js` |
| `showModal` | 295 | 13 | 重写 | 碰 DOM、存储或网络、读写顶层状态 | `uiStore.showModal`，`ModalFrame.vue` |
| `hideModal` | 308 | 10 | 重写 | 读写顶层状态、碰 DOM、存储或网络 | `uiStore.hideModal` |
| `askConfirm` | 338 | 17 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `uiStore.askConfirm`，`ConfirmModal.vue` |
| `settleConfirm` | 355 | 6 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `uiStore.settleConfirm` |
| `cancelConfirm` | 361 | 1 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络 | `uiStore.settleConfirm(false)` |
| `srvNow` | 399 | 1 | 改签名 | 读写顶层状态 | `domain/core.js` `srvNow(clockOffset)` |
| `syncThemeButton` | 404 | 6 | 重写 | 碰 DOM、存储或网络 | `TopHeader.vue`（跟着 `uiStore.dark`） |
| `toggleTheme` | 410 | 5 | 重写 | 碰 DOM、存储或网络 | `uiStore.toggleTheme` |
| `loginWithPassword` | 419 | 20 | 重写 | 读环境值、碰 DOM、存储或网络 | `services/apiClient.ts` `loginWithPassword` |
| `openTokenModal` | 440 | 13 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值 | `uiStore.openTokenModal`，`TokenLoginModal.vue` |
| `closeTokenModal` | 453 | 1 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络 | `uiStore.closeTokenModal` |
| `saveToken` | 454 | 35 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | `TokenLoginModal.vue` 的 `submit`，`stores/boot.ts` 的 `signIn` |
| `sitePath` | 497 | 7 | 照搬 |  | `domain/core.js` |
| `authFailText` | 509 | 3 | 照搬 |  | `domain/core.js` |
| `api` | 515 | 35 | 重写 | 读写顶层状态、读环境值、碰 DOM、存储或网络 | `services/apiClient.ts` `api(path, opts, target)`：旧的后两个参数合成 `target = { base, token }` |

## c2-status.js（119 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `newConn` | 6 | 1 | 照搬 |  | `domain/status.js` |
| `connState` | 8 | 8 | 改签名 | 读写顶层状态 | `domain/status.js` `connState(conn, needsToken, now)`；`statusStore.connNow` |
| `connErrText` | 16 | 6 | 改签名 | 读写顶层状态、读环境值 | `domain/status.js` `connErrText(e, timedOut, activeBase, host)` |
| `renderConn` | 22 | 33 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `statusStore.connView`，画在 `HeroStatusRow.vue` 和 `App.vue` |
| `retryNow` | 55 | 4 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `statusStore.retryNow` |
| `tickCode` | 68 | 5 | 照搬 |  | `domain/status.js` |
| `histKey` | 74 | 3 | 改签名 | 读写顶层状态 | `domain/status.js` `histKey(prefix, activeBase, curSite)`（历史曲线在 M2 用上） |
| `histLoad` | 77 | 9 | 重写 | 读写顶层状态、碰 DOM、存储或网络 | `statusStore.histLoad()`；存着的那段文字怎么读在 `domain/status.js` `histParse(raw, now)` |
| `histSave` | 86 | 4 | 重写 | 碰 DOM、存储或网络、读写顶层状态 | `statusStore.histSave()`（切换目标前、满 30 秒、离开页面时存一次） |
| `histNote` | 90 | 7 | 改签名 | 读写顶层状态 | `domain/status.js` `histNote(st, worst)`：两次采样之间出现过的最差状态原来记在顶层变量里，现在由入参给，`statusStore` 拿着 |
| `histSample` | 97 | 22 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `statusStore.histSample()`；一个采样点怎么算在 `domain/status.js` `histPoint(st, worst, now)` |
| `tickCells` | 121 | 11 | 改签名 | 读写顶层状态 | `domain/status.js` `tickCells(hist, pick, now)` |
| `ticksHtml` | 132 | 1 | 重写 | 拼 HTML | `components/common/TickCells.vue` |
| `sparkSvg` | 135 | 21 | 重写 | 拼 HTML | `components/common/SparkLine.vue`；曲线和参考线怎么算在 `domain/status.js` `sparkGeom(points, opts, now)` |
| `rootDisk` | 161 | 4 | 照搬 |  | `domain/status.js` |
| `systemDisk` | 165 | 4 | 照搬 |  | `domain/status.js` |
| `driveLetter` | 169 | 1 | 照搬 |  | `domain/status.js` |
| `enabledSvcs` | 170 | 1 | 照搬 |  | `domain/status.js` |
| `hasProc` | 171 | 1 | 照搬 |  | `domain/status.js` |
| `canStopSingleService` | 172 | 6 | 改签名 | 读写顶层状态 | `domain/status.js` `canStopSingleService(agentInfo)` |
| `singleStopDisabledTip` | 178 | 4 | 改签名 | 读写顶层状态 | `domain/status.js` `singleStopDisabledTip(agentInfo)` |
| `activeJob` | 182 | 4 | 照搬 |  | `domain/status.js` |
| `svcActing` | 186 | 1 | 照搬 |  | `domain/status.js` |
| `reasonPhrase` | 187 | 12 | 照搬 |  | `domain/status.js` |
| `backendNoDb` | 200 | 4 | 照搬 |  | `domain/status.js` |
| `backendUnresponsive` | 205 | 4 | 照搬 |  | `domain/status.js` |
| `stateWord` | 209 | 3 | 照搬 |  | `domain/status.js` |
| `noteStateSince` | 214 | 13 | 改签名 | 读写顶层状态 | `domain/status.js` `noteStateSince(since, st, now, clockOffset)`，`statusStore` 每收到一份状态调一次 |
| `waitingMs` | 227 | 4 | 改签名 | 读写顶层状态 | `domain/status.js` `waitingMs(since, s, now)`；`statusStore.waitingMsOf(s)` |
| `diskTrend` | 232 | 11 | 改签名 | 读写顶层状态 | `domain/status.js` `diskTrend(hist)` |
| `deriveProblems` | 245 | 82 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `domain/status.js` `deriveProblems(st, trend, live, ctx)`：每个问题的 `act` 从闭包改成「做什么」的描述，由 `statusStore` 执行（M2） |
| `deriveOverall` | 328 | 18 | 照搬 |  | `domain/status.js` |
| `siteNameOf` | 347 | 3 | 照搬 |  | `domain/status.js` |
| `siteInfo` | 350 | 7 | 照搬 |  | `domain/status.js` |
| `svcIcon` | 364 | 9 | 重写 | 拼 HTML | `components/icons/SvcIcon.vue` |
| `flagHtml` | 373 | 3 | 重写 | 拼 HTML | `components/common/FlagText.vue` |
| `kpiTone` | 376 | 4 | 重写 | 经由调用：碰 DOM、存储或网络 | `views/overview/KpiCardsGrid.vue`（卡片的色调类由模板绑定） |
| `setLink` | 381 | 18 | 重写 | 经由调用：碰 DOM、存储或网络、读环境值 | `components/layout/HeroStatusRow.vue`（外链的地址、置灰和原因由模板绑定） |
| `rsServerDownReason` | 399 | 7 | 照搬 |  | `domain/status.js` |
| `hostPortUrl` | 406 | 9 | 改签名 | 读写顶层状态、读环境值 | `domain/status.js` `hostPortUrl(port, activeBase, origin)` |
| `serviceWebUrl` | 415 | 8 | 改签名 | 经由调用：读环境值、读写顶层状态 | `domain/status.js` `serviceWebUrl(s, st, activeBase, origin)` |
| `plantUiLinks` | 425 | 8 | 改签名 | 经由调用：读环境值 | `domain/status.js` `plantUiLinks(st, origin)` |
| `fmtShortTime` | 433 | 6 | 照搬 |  | `domain/status.js` |
| `runAct` | 439 | 10 | 重写 | 碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | `statusStore.runAct(act)` |
| `runProblemAct` | 449 | 1 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `components/pops/ProblemListPop.vue`（点第几项就做当前问题清单里的第几项，和旧实现一样，见 legacy-changes.md 的 L6） |
| `heroSet` | 451 | 9 | 重写 | 拼 HTML；经由调用：碰 DOM、存储或网络 | `components/layout/HeroStatusRow.vue` |
| `heroFix` | 460 | 11 | 重写 | 经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `components/layout/HeroStatusRow.vue` |
| `renderAll` | 472 | 4 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | 不再需要：各组件跟着 `statusStore.ctx`（结论、问题、趋势的计算结果）自己更新，每秒的重算由 `statusStore.tick()` 带动 |
| `renderStatus` | 477 | 32 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：拼 HTML、读环境值 | `statusStore` 收到状态的那一段：记下状态、记各服务从什么时候开始等、采样、看最近做完的任务、读通知 |
| `renderEmpty` | 510 | 51 | 重写 | 拼 HTML、读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络 | 各组件自己的「还没拿到状态」分支：`HeroStatusRow.vue`、`KpiCardsGrid.vue`、`ServicesCard.vue`、`RoomSummaryCard.vue`、`QueueView.vue` |
| `roomWord` | 562 | 3 | 照搬 |  | `domain/status.js` |
| `roomPhaseWord` | 565 | 3 | 照搬 |  | `domain/status.js` |
| `roomReinitCompleting` | 570 | 3 | 照搬 |  | `domain/status.js` |
| `roomBusy` | 575 | 5 | 照搬 |  | `domain/status.js` |
| `roomNum` | 580 | 3 | 照搬 |  | `domain/status.js` |
| `roomClock` | 584 | 5 | 照搬 |  | `domain/status.js` |
| `roomDur` | 590 | 7 | 照搬 |  | `domain/status.js` |
| `roomTook` | 597 | 3 | 照搬 |  | `domain/status.js` |
| `roomProgressText` | 601 | 4 | 照搬 |  | `domain/status.js` |
| `roomReinitResult` | 606 | 10 | 照搬 |  | `domain/status.js` |
| `roomReinitHeadline` | 617 | 16 | 照搬 |  | `domain/status.js` |
| `roomReinitHint` | 634 | 7 | 照搬 |  | `domain/status.js` |
| `roomFunnelText` | 642 | 5 | 照搬 |  | `domain/status.js` |
| `roomRuleText` | 648 | 8 | 照搬 |  | `domain/status.js` |
| `roomView` | 660 | 47 | 照搬 |  | `domain/status.js` |
| `setRoomLines` | 707 | 4 | 重写 | 经由调用：碰 DOM、存储或网络 | `views/overview/RoomSummaryCard.vue`（那几行字由模板画） |
| `renderRoom` | 711 | 40 | 重写 | 经由调用：碰 DOM、存储或网络 | `views/overview/RoomSummaryCard.vue`；显示什么由照搬的 `roomView()` 算 |
| `renderTop` | 751 | 14 | 重写 | 读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络 | `TopHeader.vue` |
| `renderHero` | 766 | 43 | 重写 | 经由调用：拼 HTML、碰 DOM、存储或网络、读写顶层状态、读环境值 | `components/layout/HeroStatusRow.vue` |
| `renderSubRow` | 810 | 27 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `components/layout/HeroStatusRow.vue` |
| `openDriftList` | 837 | 5 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `components/pops/DriftListPop.vue`，由 `HeroStatusRow.vue` 用 `ui.popOpen` 打开 |
| `openProblemList` | 842 | 7 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `components/pops/ProblemListPop.vue`，由 `HeroStatusRow.vue` 用 `ui.popOpen` 打开 |
| `openNoticeList` | 849 | 9 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `components/pops/NoticeListPop.vue`，由 `HeroStatusRow.vue` 用 `ui.popOpen` 打开 |
| `renderJobBanner` | 859 | 15 | 重写 | 经由调用：碰 DOM、存储或网络、读写顶层状态 | `components/layout/JobBanner.vue` |
| `cjkSpace` | 874 | 3 | 照搬 |  | `domain/status.js` |
| `jobLabel` | 877 | 1 | 照搬 |  | `domain/status.js` |
| `jobWho` | 878 | 3 | 照搬 |  | `domain/status.js` |
| `renderKpis` | 882 | 156 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `views/overview/KpiCardsGrid.vue` |
| `recentFails` | 1039 | 5 | 照搬 |  | `domain/status.js` |
| `openFailList` | 1044 | 11 | 重写 | 拼 HTML、读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络 | `components/pops/FailListPop.vue`，由 `KpiCardsGrid.vue`、`QueueView.vue` 用 `ui.popOpen` 打开 |
| `svcBusyWord` | 1057 | 18 | 照搬 |  | `domain/status.js` |
| `svcStateCell` | 1075 | 27 | 重写 | 拼 HTML；经由调用：读写顶层状态 | `views/overview/ServiceRow.vue` |
| `splitCleanServiceVersion` | 1102 | 16 | 照搬 |  | `domain/status.js` |
| `compactServiceBuildTag` | 1119 | 34 | 照搬 |  | `domain/status.js` |
| `sameServiceVersion` | 1156 | 11 | 照搬 |  | `domain/status.js` |
| `normalizeServiceVersionCell` | 1168 | 58 | 照搬 |  | `domain/status.js` |
| `describeCandidateComparison` | 1227 | 63 | 照搬 |  | `domain/status.js` |
| `renderServiceVersionCell` | 1291 | 74 | 重写 | 拼 HTML | `views/overview/ServiceVersionCell.vue` |
| `hasWatchdogCap` | 1368 | 3 | 改签名 | 读写顶层状态 | `domain/status.js` `hasWatchdogCap(agentInfo)` |
| `watchdogToggleView` | 1372 | 15 | 照搬 |  | `domain/status.js` |
| `renderWatchdogToggle` | 1387 | 8 | 重写 | 经由调用：碰 DOM、存储或网络 | `views/overview/ServicesCard.vue`；开关的几种状态由照搬的 `watchdogToggleView()` 算 |
| `watchdogLine` | 1398 | 28 | 照搬 |  | `domain/status.js` |
| `watchdogLineHtml` | 1426 | 6 | 重写 | 拼 HTML | `views/overview/ServiceRow.vue` |
| `svcRow` | 1433 | 59 | 重写 | 拼 HTML、读写顶层状态；经由调用：读环境值 | `views/overview/ServiceRow.vue` |
| `patchRows` | 1492 | 16 | 重写 | 拼 HTML | 不再需要：`ServicesCard.vue` 的行按服务名带 key 画，框架只改变了的格子 |
| `renderServices` | 1508 | 13 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `views/overview/ServicesCard.vue` |
| `openSvcMenu` | 1521 | 41 | 重写 | 拼 HTML、读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络 | `components/pops/ServiceRowMenu.vue`，由 `ServiceRow.vue` 用 `ui.popOpen` 打开 |
| `renderFooter` | 1563 | 9 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `FooterBar.vue` |
| `loadAgentInfo` | 1576 | 15 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `fleetStore.loadAgentInfo` |
| `siteGone` | 1594 | 3 | 改签名 | 读写顶层状态 | `domain/status.js` `siteGone(e, curSite)` |
| `siteGoneWhy` | 1598 | 3 | 照搬 |  | `domain/status.js` |
| `fetchNotices` | 1602 | 24 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `statusStore`（内部函数，同名）；最近的通知在 `statusStore.recentNotices` |
| `restartStatusPoll` | 1631 | 5 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `statusStore.restartStatusPoll` |
| `pollStatus` | 1636 | 52 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | `statusStore` 的 `pollStatus` |
| `ingestStatus` | 1691 | 22 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `statusStore` 的 `ingestStatus`（M1 只记快照和时差；历史、通知、任务盯守在 M2） |
| `seedDoctor` | 1714 | 19 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `jobsStore`（内部函数，同名） |
| `handleBusyStopJob` | 1734 | 27 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `jobsStore`（内部函数，同名） |
| `onJobFinished` | 1762 | 27 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `jobsStore`（内部函数，同名），由 `jobsStore.noteLastJob(lj)` 调 |
| `jobFailText` | 1791 | 4 | 照搬 |  | `domain/status.js` |
| `startedPlantUiAct` | 1797 | 8 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `jobsStore.startedPlantUiAct(j)` |
| `plantUiAutoOpenBlocker` | 1807 | 9 | 照搬 |  | `domain/status.js` |
| `isLoopbackHost` | 1816 | 4 | 照搬 |  | `domain/status.js` |
| `plantUiAfterStart` | 1821 | 8 | 改签名 | 经由调用：读环境值 | `domain/status.js` `plantUiAfterStart(j, st, origin)` |
| `withPlantUiNote` | 1829 | 3 | 照搬 |  | `domain/status.js` |
| `openPlantUiWaitingTab` | 1835 | 9 | 重写 | 碰 DOM、存储或网络 | `statusStore`（内部函数，同名） |
| `settlePlantUiOpen` | 1845 | 17 | 改签名 | 读写顶层状态；经由调用：读环境值 | `domain/status.js` `settlePlantUiOpen(pending, j, lastStatus, origin)` |
| `dropPlantUiOpens` | 1863 | 9 | 改签名 | 读写顶层状态 | `domain/status.js` `dropPlantUiOpens(pending)` |
| `reportDoctor` | 1872 | 21 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `jobsStore`（内部函数，同名） |
| `tick` | 1893 | 5 | 重写 | 碰 DOM、存储或网络；经由调用：读写顶层状态、拼 HTML、读环境值 | `stores/boot.ts` 里每秒的定时：`statusStore.tick()`（采样）、`uiStore.tick()`、`fleetStore.refreshSaved()` |

## c3-actions.js（33 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `logLv` | 13 | 4 | 照搬 |  | `domain/status.js` |
| `logPush` | 17 | 1 | 改签名 | 读写顶层状态 | `logStore`（内部函数，同名） |
| `hlText` | 18 | 14 | 重写 | 拼 HTML | `domain/status.js` `hlParts(text, q)` 切成「命中 / 没命中」几段，`LogCard.vue` 用 `<mark>` 画 |
| `logText` | 34 | 5 | 照搬 |  | `domain/status.js` |
| `logRowHtml` | 39 | 7 | 重写 | 拼 HTML、读写顶层状态 | `views/overview/LogCard.vue`（模板） |
| `renderLogJump` | 46 | 5 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML | `logStore`（内部函数，同名）：算 `jumpShow`、`jumpLabel`，按钮由 `LogCard.vue` 画 |
| `onLogSearchInput` | 51 | 6 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML | `views/overview/LogCard.vue` `onSearchInput()` |
| `renderLogs` | 57 | 54 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `logStore.renderLogs(incremental?)`：只算要显示哪些行，画和滚动由 `LogCard.vue` 做 |
| `onLogScroll` | 111 | 9 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML | `views/overview/LogCard.vue` `onScroll()` → `logStore.onScroll(atBottom)` |
| `jumpLogBottom` | 120 | 7 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML | `logStore.jumpBottom()`，滚动由 `LogCard.vue` 做 |
| `pollAllLogSources` | 128 | 48 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `logStore`（内部函数，同名） |
| `pollLogs` | 177 | 65 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | `logStore`（内部函数，同名），由 `logStore.startPolling()` 起 |
| `setPillState` | 243 | 7 | 重写 | 碰 DOM、存储或网络 | `views/overview/LogCard.vue`（按钮的选中类和 aria-pressed 由模板绑定） |
| `resetLogs` | 250 | 5 | 改签名 | 读写顶层状态 | `logStore.resetLogs()` |
| `setLogSource` | 255 | 9 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `logStore.setLogSource(src)` |
| `focusLog` | 264 | 6 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：拼 HTML、读环境值 | `logStore.focusLog(src)`，把卡片滚进视野由 `LogCard.vue` 做 |
| `setLogLevel` | 270 | 5 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML | `logStore.setLogLevel(lv)` |
| `togglePauseLog` | 275 | 7 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `logStore.togglePauseLog()` |
| `clearLogs` | 282 | 4 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络 | `logStore.clearLogs()` |
| `errWhy` | 292 | 4 | 改签名 | 读写顶层状态、读环境值 | `domain/status.js` `errWhy(e, activeBase, host)` |
| `actErrText` | 296 | 1 | 改签名 | 经由调用：读写顶层状态、读环境值 | `domain/status.js` `actErrText(what, e, activeBase, host)` |
| `jobIdOf` | 297 | 4 | 照搬 |  | `domain/status.js` |
| `runJob` | 301 | 25 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `jobsStore.runJob` |
| `confirmRebuildRooms` | 326 | 10 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络、读环境值、拼 HTML | `statusStore.confirmRebuildRooms()` |
| `confirmDown` | 336 | 14 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `statusStore.confirmDown()` |
| `refreshNow` | 350 | 5 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络 | `statusStore.refreshNow` |
| `toggleQueue` | 355 | 15 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `statusStore.toggleQueue()` |
| `toggleWatchdog` | 371 | 14 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `statusStore.toggleWatchdog()` |
| `resumeWatchdog` | 385 | 13 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `statusStore.resumeWatchdog(svc)` |
| `openFrontend` | 398 | 10 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | `statusStore.openFrontend()` |
| `openServiceWeb` | 408 | 20 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：拼 HTML、读环境值 | `statusStore.openServiceWeb(svc, switchLog)` |
| `switchView` | 430 | 16 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：拼 HTML、读环境值 | `uiStore.switchView`；各页进页时的取数用 `uiStore.onEnterView` 登记 |
| `goDbnums` | 446 | 1 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络、拼 HTML、读环境值 | `HeroStatusRow.vue` 里直接 `uiStore.switchView('dbnums')` |

## d-dbnums.js（17 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `dbnumModelRank` | 3 | 3 | 照搬 |  | `domain/dbnums.js` |
| `compareDbnums` | 6 | 18 | 照搬 |  | `domain/dbnums.js` |
| `sortDbnums` | 24 | 9 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络 | `dbnumsStore.sortBy` |
| `syncDbnumsSortHead` | 33 | 11 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `DbnumsView.vue` 的表头（`aria-sort`、`data-dir` 跟着 `dbnumsStore.sort` 画） |
| `loadDbnums` | 44 | 17 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `dbnumsStore.loadDbnums` |
| `isDesignDb` | 61 | 4 | 照搬 |  | `domain/dbnums.js` |
| `renderDbnums` | 65 | 24 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `DbnumsView.vue`（行是 `dbnumsStore.rows`） |
| `dbnumRows` | 89 | 1 | 重写 | 经由调用：碰 DOM、存储或网络 | 删除：这一屏的行就是 `dbnumsStore.rows` |
| `markDbRow` | 90 | 5 | 照搬 |  | `domain/dbnums.js` |
| `toggleDb` | 95 | 9 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `dbnumsStore.toggle` |
| `toggleAllDbnums` | 104 | 9 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `dbnumsStore.toggleAll` |
| `roomGateText` | 113 | 9 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `domain/dbnums.js` 的 `roomGateText(b, allow)`（状态里的 backend 和那个勾改成入参） |
| `syncDbnumSel` | 122 | 46 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `dbnumsStore` 算出来的 `gate`、`selText`、`runBtn`、`initAllBtn`、`allBox` |
| `syncRoomGate` | 170 | 7 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | 删除：门禁跟着状态算（`dbnumsStore.gate`），房间几样没变时页面不动 |
| `uninitializedDbnums` | 177 | 3 | 改签名 | 读写顶层状态 | `domain/dbnums.js` 的 `uninitializedDbnums(list)` |
| `triggerInitAllDbnums` | 180 | 33 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `dbnumsStore.triggerInitAll` |
| `triggerDbnums` | 213 | 27 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `dbnumsStore.triggerGenerate` |

## d2-rooms.js（41 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `roomsCompare` | 15 | 3 | 照搬 |  | `domain/rooms.js` |
| `roomsInt` | 19 | 3 | 照搬 |  | `domain/rooms.js` |
| `roomsRows` | 24 | 18 | 照搬 |  | `domain/rooms.js` |
| `roomsTerm` | 43 | 3 | 照搬 |  | `domain/rooms.js` |
| `roomsMatch` | 47 | 3 | 照搬 |  | `domain/rooms.js` |
| `roomsLibKey` | 51 | 3 | 照搬 |  | `domain/rooms.js` |
| `roomsFilter` | 55 | 6 | 照搬 |  | `domain/rooms.js` |
| `roomsSort` | 63 | 14 | 照搬 |  | `domain/rooms.js` |
| `roomsSummary` | 78 | 9 | 照搬 |  | `domain/rooms.js` |
| `roomsSummaryText` | 89 | 7 | 照搬 |  | `domain/rooms.js` |
| `roomsLibOptions` | 97 | 10 | 照搬 |  | `domain/rooms.js` |
| `roomsCountCell` | 108 | 4 | 照搬 |  | `domain/rooms.js` |
| `roomsNorm` | 115 | 16 | 照搬 |  | `domain/rooms.js` |
| `roomsKeepOld` | 134 | 3 | 照搬 |  | `domain/rooms.js` |
| `roomsStale` | 138 | 3 | 照搬 |  | `domain/rooms.js` |
| `roomsLive` | 144 | 14 | 照搬 |  | `domain/rooms.js` |
| `roomsLagging` | 159 | 3 | 照搬 |  | `domain/rooms.js` |
| `roomsCase` | 164 | 12 | 照搬 |  | `domain/rooms.js` |
| `roomsLine` | 177 | 4 | 照搬 |  | `domain/rooms.js` |
| `roomsNote` | 182 | 14 | 照搬 |  | `domain/rooms.js` |
| `roomsListNotes` | 197 | 14 | 照搬 |  | `domain/rooms.js` |
| `roomsEmptyWhy` | 212 | 7 | 照搬 |  | `domain/rooms.js` |
| `roomsView` | 221 | 47 | 照搬 |  | `domain/rooms.js` |
| `roomsTake` | 288 | 11 | 改签名 | 读写顶层状态 | `domain/rooms.js` 的 `roomsTake(s, last, list)`（这一页的状态改成入参） |
| `roomsAutoDue` | 310 | 42 | 照搬 |  | `domain/rooms.js` |
| `roomsAutoRead` | 353 | 9 | 重写 | 读写顶层状态；经由调用：拼 HTML、读环境值、碰 DOM、存储或网络 | `roomsStore` 模块私有的 `autoRead` |
| `loadRooms` | 364 | 41 | 重写 | 读写顶层状态；经由调用：拼 HTML、读环境值、碰 DOM、存储或网络 | `roomsStore.loadRooms` |
| `enterRooms` | 406 | 3 | 重写 | 读写顶层状态；经由调用：拼 HTML、读环境值、碰 DOM、存储或网络 | `roomsStore.enterRooms`（`boot.ts` 里进房间页时调） |
| `resetRooms` | 411 | 15 | 重写 | 读写顶层状态；经由调用：拼 HTML、读环境值、碰 DOM、存储或网络 | `roomsStore.resetForTarget`（切换目标的钩子） |
| `syncRoomsView` | 427 | 14 | 重写 | 读写顶层状态；经由调用：拼 HTML、读环境值、碰 DOM、存储或网络 | `roomsStore.syncRoomsView`（`statusStore` 每次拿到状态时调） |
| `roomsRowHtml` | 443 | 12 | 重写 | 拼 HTML | `RoomsView.vue` 的表身 |
| `roomsNoteHtml` | 455 | 5 | 重写 | 拼 HTML | `RoomsView.vue` 的说明区（「重试」点了调 `roomsStore.loadRooms(true)`） |
| `roomsAfterPaint` | 472 | 3 | 重写 | 碰 DOM、存储或网络 | `composables/useChunkedList.ts` 的 `afterPaint`（同样是 requestAnimationFrame 里再 setTimeout 0） |
| `roomsRowsInView` | 476 | 5 | 重写 | 碰 DOM、存储或网络 | `RoomsView.vue` 交给 `useChunkedList` 的 `inView` |
| `roomsPaintBody` | 481 | 21 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `composables/useChunkedList.ts`（头一批 300 行、每批 400 行，行和画着的一样就不动） |
| `renderRooms` | 502 | 30 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `roomsStore` 的 `touch()` 和 `view`（`roomsView` 的结果），由 `RoomsView.vue` 画 |
| `sortRooms` | 533 | 9 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络 | `roomsStore.sortBy` |
| `setRoomsOnlyEmpty` | 542 | 4 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络 | `roomsStore.setOnlyEmpty` |
| `openRoomsLibs` | 547 | 8 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `components/pops/RoomsLibsPop.vue`（`RoomsView.vue` 的「所在库」按钮打开） |
| `toggleRoomsLib` | 555 | 7 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络 | `roomsStore.toggleLib` |
| `clearRoomsLibs` | 562 | 4 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络 | `roomsStore.clearLibs` |

## e-jobs.js（6 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `jobStateHtml` | 2 | 12 | 重写 | 拼 HTML | `views/jobs/JobStateCell.vue` |
| `loadJobs` | 14 | 25 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `jobsStore.loadJobs()`，列表由 `views/jobs/JobsView.vue` 画 |
| `doctorHtml` | 39 | 15 | 重写 | 拼 HTML | `views/jobs/DoctorReport.vue` |
| `upgradeReportHtml` | 54 | 25 | 重写 | 拼 HTML | `views/jobs/UpgradeReport.vue` |
| `viewJobOut` | 79 | 49 | 重写 | 拼 HTML、读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值 | `jobsStore.viewJobOut(id)`，结果区由 `views/jobs/JobsView.vue` 画 |
| `showJob` | 128 | 5 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `jobsStore.showJob(id)` |

## e2-queue.js（23 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `qPct` | 6 | 4 | 照搬 |  | `domain/queue.js` |
| `qNum` | 10 | 3 | 照搬 |  | `domain/queue.js` |
| `qClock` | 14 | 4 | 照搬 |  | `domain/queue.js` |
| `qIntentWord` | 19 | 3 | 照搬 |  | `domain/queue.js` |
| `qIntentTone` | 22 | 3 | 照搬 |  | `domain/queue.js` |
| `qSourceWord` | 25 | 3 | 照搬 |  | `domain/queue.js` |
| `qTypeWord` | 28 | 4 | 照搬 |  | `domain/queue.js` |
| `qRange` | 33 | 9 | 照搬 |  | `domain/queue.js` |
| `qStageWord` | 43 | 13 | 照搬 |  | `domain/queue.js` |
| `qSteps` | 61 | 35 | 照搬 |  | `domain/queue.js` |
| `qBars` | 98 | 26 | 照搬 |  | `domain/queue.js` |
| `qLinkWait` | 125 | 7 | 照搬 |  | `domain/queue.js` |
| `qStatus` | 134 | 17 | 照搬 |  | `domain/queue.js` |
| `qTableRows` | 152 | 20 | 照搬 |  | `domain/queue.js` |
| `qRowHtml` | 172 | 9 | 重写 | 拼 HTML | `views/queue/QueueView.vue`（队列表的行；行的内容由照搬的 `qTableRows()` 算） |
| `qBarHtml` | 181 | 8 | 重写 | 拼 HTML | `views/queue/QueueRunningCard.vue` |
| `isDataPhase` | 190 | 1 | 照搬 |  | `domain/queue.js` |
| `qRunHtml` | 192 | 26 | 重写 | 拼 HTML | `views/queue/QueueRunningCard.vue` |
| `qTookLabel` | 219 | 4 | 照搬 |  | `domain/queue.js` |
| `qRecentSummaryHtml` | 224 | 17 | 重写 | 拼 HTML | `views/queue/QueueRecentList.vue` |
| `qRecentHtml` | 242 | 15 | 重写 | 拼 HTML | `views/queue/QueueRecentList.vue` |
| `qMiniBars` | 258 | 7 | 重写 | 拼 HTML | `views/overview/KpiCardsGrid.vue`（「后端任务」卡里的两根小条） |
| `renderQueue` | 266 | 66 | 重写 | 拼 HTML；经由调用：读写顶层状态、碰 DOM、存储或网络 | `views/queue/QueueView.vue`；页签角标在 `components/layout/TopHeader.vue` |

## f-svc.js（5 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `svcLabel` | 2 | 4 | 改签名 | 读写顶层状态 | `domain/status.js` `svcLabel(svc, lastStatus)` |
| `upSvcName` | 7 | 4 | 改签名 | 读写顶层状态 | `upgradeStore` 模块私有的 `upSvcName` |
| `startSingleService` | 12 | 10 | 重写 | 读环境值、读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML | `statusStore.startSingleService(svc)` |
| `stopSingleService` | 22 | 15 | 重写 | 经由调用：读写顶层状态、拼 HTML、碰 DOM、存储或网络、读环境值 | `statusStore.stopSingleService(svc)` |
| `restartSingleService` | 38 | 15 | 重写 | 经由调用：读写顶层状态、拼 HTML、碰 DOM、存储或网络、读环境值 | `statusStore.restartSingleService(svc)` |

## f2-config.js（46 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `isLocalServiceRunning` | 16 | 3 | 照搬 |  | `domain/config.js` |
| `setCfgNavActive` | 20 | 7 | 重写 | 碰 DOM、存储或网络 | `ConfigView.vue` 的分组按钮（`active` 亮在哪一组，`class`、`aria-pressed` 跟着画） |
| `syncCfgOffsets` | 31 | 8 | 重写 | 碰 DOM、存储或网络 | `ConfigView.vue` 的 `syncOffsets`（登记给 `configStore`，进设置页、窗口改大小时调） |
| `spyConfigGroups` | 41 | 12 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `ConfigView.vue` 的 `spy`（主栏和整页滚动时每帧最多一次） |
| `initConfigGroups` | 54 | 14 | 重写 | 碰 DOM、存储或网络、读写顶层状态；经由调用：拼 HTML | `ConfigView.vue` 的 `onMounted`（各组的服务图标是模板里的 `SvcIcon`） |
| `renderConfigGroupStates` | 69 | 18 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `configStore` 模块私有的 `takeGroupStates`（读到设置时摆一次），由 `ConfigView.vue` 画 |
| `gotoConfigGroup` | 90 | 10 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `configStore.gotoConfigGroup`（`boot.ts` 登记给 `uiStore.onGotoConfigGroup`） |
| `scrollToConfigGroup` | 102 | 15 | 重写 | 读写顶层状态、碰 DOM、存储或网络 | `ConfigView.vue` 的 `scrollTo`（登记给 `configStore`） |
| `openServiceConfig` | 119 | 4 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：拼 HTML、读环境值 | `uiStore.openServiceConfig`（M2），定位到哪一组由 `configStore.gotoConfigGroup` 接上 |
| `openRoomsConfig` | 125 | 17 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：拼 HTML、读环境值 | 删除：旧代码里没有地方调用 |
| `setSelectValueWithFallback` | 143 | 12 | 重写 | 碰 DOM、存储或网络 | `configStore.versions`（设置里写的版本不在下拉框里就补一项）+ `ConfigView.vue` 写值 |
| `renderConfigExtras` | 156 | 39 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `configStore` 模块私有的 `takeExtras`（`lockBanner`、`drift`、`guardItems`），由 `ConfigView.vue` 画 |
| `roomKeywordsParse` | 197 | 7 | 照搬 |  | `domain/config.js` |
| `roomKeywordsError` | 205 | 9 | 照搬 |  | `domain/config.js` |
| `roomNounError` | 214 | 6 | 照搬 |  | `domain/config.js` |
| `roomPanelDepthError` | 220 | 7 | 照搬 |  | `domain/config.js` |
| `roomNameRuleError` | 227 | 9 | 照搬 |  | `domain/config.js` |
| `roomsUpdate` | 240 | 54 | 照搬 |  | `domain/config.js` |
| `roomsConfigNote` | 295 | 9 | 照搬 |  | `domain/config.js` |
| `applyRoomRulePreset` | 325 | 23 | 重写 | 经由调用：碰 DOM、存储或网络、读写顶层状态 | `roomsStore.applyPreset` |
| `toggleRoomsRulePanel` | 349 | 7 | 重写 | 经由调用：碰 DOM、存储或网络 | `roomsStore.toggleRulePanel` |
| `loadRoomsRuleConfig` | 358 | 14 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络 | `roomsStore.loadRuleConfig` |
| `renderRoomsPanel` | 373 | 23 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `views/rooms/RoomRulePanel.vue`（看到 `roomsStore.panels[prefix].fill` 换了就把值写进输入框） |
| `renderRoomsConfig` | 396 | 7 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `roomsStore.takeConfigRooms` |
| `syncRoomsConfig` | 403 | 21 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `roomsStore.setOn`（下面那句在同步时算，置灰由面板按开关算） |
| `readRoomsForm` | 424 | 29 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `roomsStore.readRoomsForm`（五栏和开关从面板登记的读表单里取，契约 C10） |
| `previewRoomRules` | 455 | 41 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `roomsStore.previewRules` |
| `plantUiRoomUrl` | 497 | 13 | 改签名 | 读写顶层状态；经由调用：读环境值 | `domain/config.js` 的 `plantUiRoomUrl(refno, st, origin)` |
| `openPlantUiRoom` | 511 | 8 | 重写 | 碰 DOM、存储或网络；经由调用：读写顶层状态、读环境值、拼 HTML | `roomsStore.openPlantUiRoom` |
| `openPlantUiRoomRow` | 520 | 6 | 重写 | 经由调用：碰 DOM、存储或网络、读写顶层状态、读环境值、拼 HTML | 删除：行里的房间号按钮直接带着这一行的编号调 `roomsStore.openPlantUiRoom` |
| `renderRoomPreview` | 527 | 31 | 重写 | 拼 HTML；经由调用：碰 DOM、存储或网络 | `roomsStore` 模块私有的 `showPreview`，由 `RoomRulePanel.vue` 画 |
| `pushRoomRules` | 560 | 32 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `roomsStore` 模块私有的 `pushRules` |
| `saveRoomRulesOnly` | 593 | 4 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `roomsStore.saveRulesOnly` |
| `saveAndReinitRooms` | 598 | 15 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `roomsStore.saveAndReinit` |
| `renderConfigNameLock` | 616 | 4 | 重写 | 经由调用：碰 DOM、存储或网络 | `configStore.nameLocked` 和 `nameNote`（`ConfigView.vue` 的 `readonly` 和说明） |
| `loadConfig` | 622 | 49 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `configStore.loadConfig` |
| `readConfigForm` | 672 | 10 | 重写 | 经由调用：碰 DOM、存储或网络 | `configStore.readConfigForm`（从 `ConfigView.vue` 登记的读表单里取，契约 C10） |
| `readServicesForm` | 683 | 16 | 重写 | 经由调用：碰 DOM、存储或网络、读写顶层状态、读环境值 | `configStore.readServicesForm` |
| `svcWord` | 703 | 4 | 照搬 |  | `domain/config.js` |
| `validateProjectAndPorts` | 708 | 66 | 照搬 |  | `domain/config.js` |
| `waitJobDone` | 776 | 38 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络 | `jobsStore.waitJobDone`（换了目标时绑定在旧纪元上的请求抛 StaleResponse） |
| `portsClashWithSites` | 818 | 17 | 照搬 |  | `domain/config.js` |
| `sitePortsClashNow` | 840 | 11 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络 | `configStore.sitePortsClashNow` |
| `saveClashNote` | 854 | 7 | 照搬 |  | `domain/config.js` |
| `saveConfigOnly` | 862 | 65 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `configStore.saveConfigOnly` |
| `saveAndRedeploy` | 928 | 87 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `configStore.saveAndRedeploy` |

## f3-site.js（45 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `getSiteTarget` | 4 | 8 | 重写 | 读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络 | `siteStore.getSiteTarget`（目标服务器和令牌从向导的输入框读，经 `bindSiteForm` 登记的读函数） |
| `siteCreateGate` | 18 | 8 | 照搬 |  | `domain/siteGate.js` |
| `siteGateNow` | 39 | 6 | 改签名 | 读写顶层状态 | `siteStore.siteGateNow` |
| `readSiteGate` | 50 | 13 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络 | `siteStore` 模块私有 |
| `renderSiteGate` | 67 | 37 | 重写 | 读环境值、读写顶层状态；经由调用：碰 DOM、存储或网络 | `siteStore.renderSiteGate`（写 `view` 里闸门和主按钮那几栏，`CreateSiteModal.vue` 照着画） |
| `renderSiteStage` | 107 | 11 | 重写 | 经由调用：碰 DOM、存储或网络 | `siteStore` 模块私有（写 `view` 里哪一块收着） |
| `siteGateGoConfig` | 119 | 4 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络、拼 HTML、读环境值 | `siteStore.siteGateGoConfig` |
| `siteGateGoImport` | 124 | 4 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络、拼 HTML、读环境值 | `siteStore.siteGateGoImport`（调 `fleetStore.openImportSitesModal`） |
| `setSiteRooms` | 130 | 4 | 重写 | 经由调用：碰 DOM、存储或网络 | `siteStore` 模块私有 |
| `fillSiteFormFromConfig` | 136 | 26 | 重写 | 经由调用：碰 DOM、存储或网络、读写顶层状态、读环境值 | `siteStore` 模块私有（经 `bindSiteForm` 登记的写函数填输入框） |
| `fillSiteFormFromDefaults` | 166 | 20 | 重写 | 经由调用：碰 DOM、存储或网络、读写顶层状态、读环境值 | `siteStore` 模块私有（同上） |
| `renderSiteDefaults` | 191 | 22 | 重写 | 经由调用：碰 DOM、存储或网络 | `siteStore` 模块私有 |
| `readSiteDefaults` | 215 | 7 | 重写 | 经由调用：读写顶层状态、读环境值、碰 DOM、存储或网络 | `siteStore` 模块私有 |
| `connectSiteTarget` | 223 | 51 | 重写 | 读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络、拼 HTML | `siteStore.connectSiteTarget` |
| `openSiteModal` | 275 | 43 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `siteStore.openSiteModal`（顶栏「创建站点」和概览「开始配置…」调） |
| `closeSiteModal` | 320 | 4 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `siteStore.closeSiteModal` |
| `applySitePreset` | 325 | 14 | 重写 | 经由调用：读写顶层状态、读环境值、碰 DOM、存储或网络 | `siteStore.applySitePreset` |
| `probeSitePath` | 340 | 35 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `siteStore.probeSitePath` |
| `setSiteFieldMsg` | 380 | 5 | 重写 | 经由调用：碰 DOM、存储或网络 | `siteStore` 模块私有的 `setFieldMsg`（写 `view` 里那一栏的提示） |
| `fillSitePick` | 386 | 12 | 重写 | 碰 DOM、存储或网络 | `siteStore` 模块私有（写 `view.namePick` / `view.mdbPick`，下拉框由 `CreateSiteModal.vue` 画） |
| `siteProjectFolder` | 399 | 3 | 重写 | 经由调用：碰 DOM、存储或网络 | `siteStore` 模块私有 |
| `clearSiteMdbs` | 403 | 6 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `siteStore` 模块私有 |
| `resetSitePicks` | 410 | 6 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `siteStore.resetSitePicks` |
| `loadSiteProjects` | 417 | 33 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `siteStore.loadSiteProjects` |
| `syncSiteProjectPick` | 451 | 4 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `siteStore` 模块私有 |
| `onSiteProjectEdited` | 456 | 4 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络、读环境值 | `siteStore.onSiteProjectEdited` |
| `pickSiteProject` | 461 | 6 | 重写 | 经由调用：碰 DOM、存储或网络、读写顶层状态、读环境值 | `siteStore.pickSiteProject` |
| `loadSiteMdbs` | 468 | 26 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `siteStore.loadSiteMdbs` |
| `syncSiteMdbPick` | 500 | 20 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `siteStore.syncSiteMdbPick` |
| `pickSiteMdb` | 521 | 5 | 重写 | 经由调用：碰 DOM、存储或网络、读写顶层状态 | `siteStore.pickSiteMdb` |
| `siteMdbProblem` | 529 | 6 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `siteStore.siteMdbProblem` |
| `readSiteServices` | 538 | 23 | 重写 | 经由调用：碰 DOM、存储或网络、读写顶层状态、读环境值 | `siteStore.readSiteServices` |
| `createAndStartSite` | 562 | 128 | 重写 | 读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络、拼 HTML | `siteStore.createAndStartSite`（`compat/walkBridge.ts` 挂到 `window` 上给走查场景用） |
| `siteCreateSummary` | 695 | 12 | 照搬 |  | `domain/siteGate.js` |
| `createNewSite` | 710 | 42 | 重写 | 读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络、拼 HTML | `siteStore` 模块私有 |
| `siteJobActive` | 759 | 3 | 照搬 |  | `domain/siteGate.js` |
| `renderSiteJob` | 765 | 10 | 重写 | 经由调用：碰 DOM、存储或网络 | `siteStore` 模块私有（写 `view` 里进度那几栏） |
| `followSiteJob` | 778 | 39 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `siteStore` 模块私有（等任务走 `jobsStore.waitJobDone`） |
| `resumeSiteJob` | 820 | 7 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `siteStore` 模块私有 |
| `cancelSiteCreate` | 829 | 16 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `siteStore.cancelSiteCreate` |
| `finishSiteJob` | 848 | 34 | 重写 | 读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络、拼 HTML | `siteStore` 模块私有 |
| `siteFwRuleName` | 884 | 4 | 照搬 |  | `domain/siteGate.js` |
| `siteFwCommand` | 890 | 4 | 照搬 |  | `domain/siteGate.js` |
| `renderSiteDone` | 897 | 10 | 重写 | 经由调用：碰 DOM、存储或网络 | `siteStore` 模块私有（写 `view.doneTitle` / `view.donePorts`；焦点和选中由 `CreateSiteModal.vue` 照序号做） |
| `copySiteFwCommand` | 908 | 10 | 重写 | 经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `siteStore.copySiteFwCommand`（经 `services/clipboard.ts` 的 `copyText`） |

## g1-sha256.js（16 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `Sha256` | 4 | 90 | 照搬 |  | `domain/sha256.js` |
| `sha256Bytes` | 95 | 5 | 照搬 |  | `domain/sha256.js` |
| `sha256Hex` | 101 | 5 | 照搬 |  | `domain/sha256.js` |
| `hmacSha256` | 107 | 19 | 照搬 |  | `domain/sha256.js` |
| `parseHexKeyBytes` | 127 | 7 | 照搬 |  | `domain/sha256.js` |
| `scanRsServerCommit` | 135 | 17 | 照搬 |  | `domain/sha256.js` |
| `extractExeMetaFromChunk` | 153 | 43 | 照搬 |  | `domain/sha256.js` |
| `findReleaseComponent` | 197 | 9 | 照搬 |  | `domain/sha256.js` |
| `analyzeLocalSingleFile` | 207 | 60 | 照搬 |  | `domain/sha256.js` |
| `analyzeFrontendDirFiles` | 268 | 40 | 照搬 |  | `domain/sha256.js` |
| `normalizeFrontendDirItems` | 309 | 14 | 照搬 |  | `domain/sha256.js` |
| `normalizeSemverTuple` | 324 | 5 | 照搬 |  | `domain/sha256.js` |
| `compareSemverStr` | 330 | 9 | 照搬 |  | `domain/sha256.js` |
| `diffUiMeta` | 340 | 15 | 照搬 |  | `domain/sha256.js` |
| `computeClientVersionDiff` | 356 | 23 | 照搬 |  | `domain/sha256.js` |
| `fmtBytesMB` | 380 | 6 | 照搬 |  | `domain/sha256.js` |

## g-upgrade-open.js（15 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `hasSvcUpgradeDiff` | 9 | 12 | 改签名 | 读写顶层状态 | `upgradeStore` 模块私有（读它自己的版本、对比和本地候选） |
| `setCmpFieldTone` | 22 | 5 | 重写 | 经由调用：碰 DOM、存储或网络 | `upgradeStore` 的 `view.newVer` 等几格的 `tone`，类名由 `UpgradeModal.vue` 拼 |
| `artifactBuildText` | 28 | 3 | 照搬 |  | `domain/upgrade.js` |
| `artifactTimeText` | 32 | 4 | 照搬 |  | `domain/upgrade.js` |
| `runStateSig` | 40 | 3 | 照搬 |  | `domain/upgrade.js` |
| `syncUpgradeModalRunState` | 43 | 5 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `upgradeStore.syncUpgradeModalRunState`（`statusStore` 每收到一份状态调一次） |
| `fmtBytesWithDelta` | 49 | 10 | 照搬 |  | `domain/upgrade.js` |
| `syncUpgradeTabs` | 60 | 17 | 重写 | 拼 HTML、碰 DOM、存储或网络、读写顶层状态 | `upgradeStore.syncUpgradeTabs`（写 `view.tabs`） |
| `upgradeSiteNoteText` | 79 | 6 | 改签名 | 读写顶层状态 | `upgradeStore.siteNote`（computed，跟着站点清单变） |
| `renderUpgradeSiteNote` | 85 | 5 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络 | `UpgradeModal.vue` 直接画 `upgradeStore.siteNote` |
| `openUpgradeModal` | 91 | 16 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `upgradeStore.openUpgradeModal`（服务行的版本标签、行菜单、「服务」卡片的「版本推送…」调） |
| `closeUpgradeModal` | 108 | 12 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `upgradeStore.closeUpgradeModal` |
| `switchUpgradeSvc` | 121 | 12 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `upgradeStore.switchUpgradeSvc` |
| `renderReleaseHistoryHtml` | 134 | 9 | 重写 | 拼 HTML | `upgradeStore` 导出的 `releaseHistoryView(items)`（返回行，`UpgradeModal.vue` 用模板画，不拼 HTML） |
| `renderUpgradeModal` | 144 | 222 | 重写 | 拼 HTML、读写顶层状态、读环境值；经由调用：碰 DOM、存储或网络 | `upgradeStore.renderUpgradeModal`（写 `view`，`UpgradeModal.vue` 照着画；什么时候重画和旧实现一样） |

## g2-upgrade-cmp.js（19 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `onUpgradeKeyInput` | 14 | 5 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `upgradeStore.onUpgradeKeyInput`（密钥框的值由 `UpgradeModal.vue` 登记的读函数现读） |
| `renderUpgradeKeyStatus` | 20 | 50 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `upgradeStore` 模块私有（写 `view.keyCls` / `view.keyText`） |
| `loadUpgradeInventory` | 71 | 16 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `upgradeStore.loadUpgradeInventory` |
| `loadUpgradeHistory` | 88 | 15 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `upgradeStore.loadUpgradeHistory` |
| `onPickReleaseDir` | 104 | 91 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `upgradeStore.onPickReleaseDir(files)` |
| `resolveEffectivePeerServer` | 196 | 25 | 改签名 | 读环境值 | `domain/upgrade.js` `resolveEffectivePeerServer(activeBaseVal, prefVal, savedList, origin)` |
| `renderCompareServerSelects` | 222 | 34 | 重写 | 拼 HTML、读环境值、读写顶层状态；经由调用：碰 DOM、存储或网络 | `upgradeStore.cmpSelect`（选项、选中项、停用和原因；弹窗里那个不停用，提示用 `peerTip`），下拉框由 `views/overview/ServicesCard.vue` 和 `UpgradeModal.vue` 画 |
| `onCompareServerChange` | 257 | 11 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：拼 HTML、读环境值 | `upgradeStore.onCompareServerChange(val)` |
| `updatePkgCompareSummary` | 271 | 13 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `upgradeStore.updatePkgCompareSummary` |
| `updatePeerCompareSummary` | 285 | 35 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `upgradeStore.updatePeerCompareSummary()` |
| `loadPeerServerVersions` | 321 | 46 | 重写 | 读写顶层状态、读环境值；经由调用：拼 HTML、碰 DOM、存储或网络 | `upgradeStore.loadPeerServerVersions(silent)`（弹窗开着时读完重画弹窗） |
| `refreshVersionsAndPeer` | 368 | 4 | 重写 | 经由调用：读写顶层状态、读环境值、拼 HTML、碰 DOM、存储或网络 | `upgradeStore.refreshVersionsAndPeer()` |
| `switchToPeerServerUpgrade` | 373 | 12 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | `upgradeStore.switchToPeerServerUpgrade`（横幅上的「切到 … 执行升级 →」） |
| `loadServiceVersions` | 386 | 24 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `upgradeStore.loadServiceVersions(silent)`（弹窗开着时读完重画弹窗） |
| `onPickSingleUpgradeFile` | 411 | 21 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `upgradeStore.onPickSingleUpgradeFile(files)`（清掉文件框的选择由 `UpgradeModal.vue` 做） |
| `onPickFrontendDir` | 433 | 25 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `upgradeStore.onPickFrontendDir(files)` |
| `handleComparePackageDir` | 459 | 64 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `upgradeStore.handleComparePackageDir(files)`（「服务」卡片上的「对比本地包…」） |
| `compareServerPath` | 524 | 48 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `upgradeStore.compareServerPath(stageAlso)` |
| `clearServiceStage` | 573 | 17 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `upgradeStore.clearServiceStage` |

## h-upgrade-progress.js（4 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `appendUpLog` | 2 | 7 | 重写 | 经由调用：碰 DOM、存储或网络 | `upgradeStore` 模块私有（写 `view.logs`，滚到底由 `UpgradeModal.vue` 照 `view.logSeq` 做） |
| `noteUpStep` | 11 | 4 | 重写 | 经由调用：碰 DOM、存储或网络 | `upgradeStore` 模块私有 |
| `setUpgradeBusy` | 16 | 8 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `upgradeStore` 模块私有（忙闲是 `upgradeStore.upgradeBusy`） |
| `setUploadProgress` | 25 | 6 | 重写 | 经由调用：碰 DOM、存储或网络 | `upgradeStore` 模块私有（写 `view.progress*`） |

## g3-upgrade-exec.js（15 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `svcPushUse` | 8 | 20 | 照搬 |  | `domain/upgrade.js` |
| `buildUpgradeUseHeaders` | 29 | 63 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `upgradeStore` 模块私有（用例经 `probe.signHeaders` 调） |
| `buildSvcPushHeaders` | 93 | 3 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络、读环境值、拼 HTML | `upgradeStore` 模块私有 |
| `localKeyIdSafe` | 97 | 3 | 照搬 |  | `domain/upgrade.js` |
| `postSvcSigned` | 101 | 6 | 重写 | 经由调用：读写顶层状态、碰 DOM、存储或网络、读环境值、拼 HTML | `upgradeStore` 模块私有 |
| `postSvcFollowingJob` | 111 | 45 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `upgradeStore` 模块私有 |
| `uploadChunkRaw` | 158 | 37 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | `upgradeStore` 模块私有（发请求用 `apiClient.rawUpload`，401 经 `fleetStore.requireAuth` 和 api() 一样处理） |
| `uploadLocalSelectionToStage` | 196 | 62 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `upgradeStore` 模块私有 |
| `pushSelectedToStage` | 259 | 19 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `upgradeStore.pushSelectedToStage` |
| `waitUpgradeJobResilient` | 279 | 24 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络 | `upgradeStore` 模块私有 |
| `uploadReleaseBlob` | 305 | 28 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值 | `upgradeStore` 模块私有（发请求用 `apiClient.rawUpload`） |
| `executeReleaseUpgrade` | 334 | 107 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `upgradeStore` 模块私有（整包页签上的 `pushAndUpgradeSelected` 调） |
| `executeReleaseRollback` | 442 | 37 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `upgradeStore` 模块私有（整包页签上的 `rollbackServiceVersion` 调） |
| `pushAndUpgradeSelected` | 480 | 52 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `upgradeStore.pushAndUpgradeSelected` |
| `rollbackServiceVersion` | 533 | 40 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `upgradeStore.rollbackServiceVersion` |

## j-collab.js（188 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `collabIdOk` | 7 | 3 | 照搬 |  | `domain/collabPlan.js` |
| `collabFitId` | 10 | 6 | 照搬 |  | `domain/collabPlan.js` |
| `collabCodeKey` | 16 | 3 | 照搬 |  | `domain/collabPlan.js` |
| `collabHost` | 19 | 10 | 照搬 |  | `domain/collabPlan.js` |
| `collabServerId` | 29 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `collabMemberKey` | 34 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `collabSiteArg` | 39 | 6 | 照搬 |  | `domain/collabPlan.js` |
| `collabApiBase` | 45 | 4 | 照搬 |  | `domain/collabPlan.js` |
| `defaultLocation` | 49 | 7 | 照搬 |  | `domain/collabPlan.js` |
| `brokerHostFor` | 56 | 6 | 照搬 |  | `domain/collabPlan.js` |
| `collabAdvertiseFor` | 62 | 7 | 照搬 |  | `domain/collabPlan.js` |
| `collabAdvertiseOk` | 69 | 12 | 照搬 |  | `domain/collabPlan.js` |
| `collabBrokerHostOk` | 81 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `collabDbList` | 86 | 10 | 照搬 |  | `domain/collabPlan.js` |
| `collabMemberName` | 96 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `validateCollabPlan` | 101 | 66 | 照搬 |  | `domain/collabPlan.js` |
| `collabEntryVisible` | 167 | 3 | 照搬 |  | `domain/collabPlan.js` |
| `collabCandidateSite` | 170 | 27 | 照搬 |  | `domain/collabPlan.js` |
| `collabCandidates` | 197 | 29 | 照搬 |  | `domain/collabPlan.js` |
| `collabGroupSig` | 226 | 7 | 照搬 |  | `domain/collabPlan.js` |
| `mergeGroups` | 233 | 33 | 照搬 |  | `domain/collabPlan.js` |
| `collabDefaultGroupId` | 266 | 3 | 照搬 |  | `domain/collabPlan.js` |
| `collabBrokerReady` | 269 | 8 | 照搬 |  | `domain/collabPlan.js` |
| `collabBrokerChoices` | 277 | 14 | 照搬 |  | `domain/collabPlan.js` |
| `collabMemberBlock` | 291 | 10 | 照搬 |  | `domain/collabPlan.js` |
| `collabGroupIdConflict` | 301 | 12 | 照搬 |  | `domain/collabPlan.js` |
| `collabRevFor` | 313 | 9 | 照搬 |  | `domain/collabPlan.js` |
| `collabPlanRev` | 322 | 14 | 照搬 |  | `domain/collabPlan.js` |
| `collabUsername` | 336 | 3 | 照搬 |  | `domain/collabPlan.js` |
| `collabBuildGroup` | 339 | 30 | 照搬 |  | `domain/collabPlan.js` |
| `collabStripSecrets` | 369 | 11 | 照搬 |  | `domain/collabPlan.js` |
| `collabHasSecretKey` | 380 | 10 | 照搬 |  | `domain/collabPlan.js` |
| `collabMemberBody` | 390 | 21 | 照搬 |  | `domain/collabPlan.js` |
| `collabHex` | 411 | 10 | 照搬 |  | `domain/collabPlan.js` |
| `collabGenerateSecrets` | 421 | 4 | 照搬 |  | `domain/collabPlan.js` |
| `collabMemberByKey` | 425 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `planSteps` | 430 | 47 | 照搬 |  | `domain/collabPlan.js` |
| `collabRetryPlan` | 477 | 36 | 照搬 |  | `domain/collabPlan.js` |
| `collabRemoveSteps` | 513 | 14 | 照搬 |  | `domain/collabPlan.js` |
| `collabDissolveSteps` | 527 | 11 | 照搬 |  | `domain/collabPlan.js` |
| `collabBroadcastSteps` | 538 | 3 | 照搬 |  | `domain/collabPlan.js` |
| `collabWithoutMember` | 541 | 4 | 照搬 |  | `domain/collabPlan.js` |
| `convergence` | 545 | 20 | 照搬 |  | `domain/collabPlan.js` |
| `collabRelayWord` | 565 | 8 | 照搬 |  | `domain/collabPlan.js` |
| `collabConnWord` | 573 | 6 | 照搬 |  | `domain/collabPlan.js` |
| `collabLagSummary` | 579 | 22 | 照搬 |  | `domain/collabPlan.js` |
| `collabLagText` | 601 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `collabAccountNeedsStart` | 606 | 4 | 照搬 |  | `domain/collabPlan.js` |
| `collabApplyPrior` | 610 | 19 | 照搬 |  | `domain/collabPlan.js` |
| `collabUnwrap` | 629 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `collabGroupOf` | 634 | 6 | 照搬 |  | `domain/collabPlan.js` |
| `collabErrMessage` | 640 | 8 | 照搬 |  | `domain/collabPlan.js` |
| `collabClassifyBackend` | 648 | 6 | 照搬 |  | `domain/collabPlan.js` |
| `collabActivateUncertain` | 654 | 6 | 照搬 |  | `domain/collabPlan.js` |
| `collabOpLabel` | 660 | 20 | 照搬 |  | `domain/collabPlan.js` |
| `collabPollDue` | 680 | 4 | 照搬 |  | `domain/collabPlan.js` |
| `collabDissolveMatch` | 684 | 3 | 照搬 |  | `domain/collabPlan.js` |
| `collabSameMember` | 687 | 7 | 照搬 |  | `domain/collabPlan.js` |
| `collabStepRequest` | 694 | 50 | 照搬 |  | `domain/collabPlan.js` |
| `collabCoverRequest` | 744 | 12 | 照搬 |  | `domain/collabPlan.js` |
| `collabPollActivate` | 756 | 14 | 照搬 |  | `domain/collabPlan.js` |
| `collabExecStep` | 770 | 35 | 照搬 |  | `domain/collabPlan.js` |
| `collabRunSteps` | 805 | 68 | 照搬 |  | `domain/collabPlan.js` |
| `collabRunDeploy` | 873 | 14 | 照搬 |  | `domain/collabPlan.js` |
| `collabPrecheck` | 887 | 26 | 照搬 |  | `domain/collabPlan.js` |
| `collabServerList` | 946 | 12 | 重写 | 读环境值、读写顶层状态；经由调用：碰 DOM、存储或网络 | `collabStore` 模块私有（`serverList()`） |
| `collabProjectByKey` | 958 | 4 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(collabProjects, key)`） |
| `collabDraftMember` | 962 | 5 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(collabDraft, key)`） |
| `collabOpenBucket` | 967 | 5 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(collabProjects, collabGroupKey)`）；`collabStore.openBucket()` 现取状态调它 |
| `collabAllGroups` | 972 | 8 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(collabProjects)`） |
| `collabDraftBroker` | 980 | 13 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(collabDraft, collabFleet)`） |
| `collabIntendGroupId` | 993 | 5 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(collabDraft)`） |
| `collabStoredView` | 998 | 7 | 重写 | 碰 DOM、存储或网络 | `collabStore` 模块私有（`storedView()`，键名登记在 `storageKeys.ts` 的 `COLLAB_VIEW_KEY`） |
| `collabShellKey` | 1005 | 4 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `({ collabStage, collabDraft, collabGroupKey })`） |
| `collabSummaryText` | 1009 | 9 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `({ collabStage, collabSecrets, collabBusy, collabLive, collabResult, collabFleet })`）；`collabStore.summaryText()` 现取状态调它，密钥只看有没有 |
| `collabBtn` | 1018 | 5 | 重写 | 拼 HTML | `views/collab/CollabBtn.vue` |
| `collabToolsHtml` | 1023 | 21 | 重写 | 读写顶层状态；经由调用：拼 HTML | `views/collab/CollabTools.vue`（「刷新」按 `collabStore.painted.fleetBusy` 画，legacy-changes L11） |
| `collabStepsHtml` | 1044 | 19 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabSteps.vue` |
| `collabPill` | 1063 | 3 | 重写 | 拼 HTML | `views/collab/CollabPill.vue` |
| `collabBackendPill` | 1066 | 6 | 重写 | 经由调用：拼 HTML | `views/collab/CollabMembers.vue` 里的 `backendPill()` |
| `collabListHtml` | 1072 | 89 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabOverview.vue` |
| `collabBrokerCardHtml` | 1161 | 32 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabBrokerCard.vue`（画出来时取快照；还没选中继时顺手选上第一台能选的，和旧实现一样） |
| `collabMembersHtml` | 1193 | 19 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabMembers.vue`（画出来时取快照） |
| `collabPatchMembersMeta` | 1212 | 14 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `collabStore` 模块私有的 `patchMembersMeta()`（修补次数记在 `s.membersMetaSeq`），`views/collab/CollabMembers.vue`、`views/collab/CollabBrokerCard.vue` 按它重画徽标、页脚和单选高亮 |
| `collabBrokerHtml` | 1226 | 3 | 重写 | 拼 HTML；经由调用：读写顶层状态 | `views/collab/CollabWizard.vue` 里 broker 阶段那一支 |
| `collabFirewallText` | 1229 | 8 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(collabDraft, collabFleet)`）；`collabStore.firewallText()` |
| `collabDbsHtml` | 1237 | 15 | 重写 | 拼 HTML | `views/collab/CollabDbs.vue`（按重画记号换 key） |
| `collabAssignCheckBoxHtml` | 1253 | 26 | 重写 | 拼 HTML；经由调用：读写顶层状态 | `views/collab/CollabCheckBox.vue` |
| `collabMemberIssueText` | 1280 | 9 | 照搬 |  | `domain/collabPlan.js` |
| `collabAssignHtml` | 1289 | 26 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabAssign.vue`（卡片标题和输入框画出来时取快照） |
| `collabCheckHtml` | 1315 | 3 | 重写 | 拼 HTML；经由调用：读写顶层状态 | `views/collab/CollabWizard.vue` 里 check 阶段那一支（`views/collab/CollabCheckBox.vue` 加 frozen） |
| `collabPrecheckHtml` | 1318 | 28 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabPrecheck.vue` |
| `collabMemberLabel` | 1346 | 7 | 改签名 | 读写顶层状态 | `views/collab/CollabPrecheck.vue` 里的 `memberLabel()` |
| `collabProgressHtml` | 1353 | 53 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabProgress.vue` |
| `collabSetHtml` | 1406 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `collabSetView` | 1411 | 5 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：拼 HTML、读环境值 | `collabStore.setView` |
| `collabServerNameOf` | 1416 | 8 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(collabFleet, origin)`） |
| `collabStatusEntries` | 1424 | 15 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(collabSnap, open)`）；`collabStore.statusEntries(open)` |
| `collabLinkUp` | 1439 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `collabAllQuiet` | 1444 | 10 | 照搬 |  | `domain/collabPlan.js` |
| `collabDeadItems` | 1454 | 7 | 照搬 |  | `domain/collabPlan.js` |
| `collabDeadCount` | 1461 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `collabInboxTotals` | 1466 | 13 | 照搬 |  | `domain/collabPlan.js` |
| `collabLagTotals` | 1479 | 14 | 照搬 |  | `domain/collabPlan.js` |
| `collabClock` | 1493 | 5 | 照搬 |  | `domain/collabPlan.js` |
| `collabInboxWord` | 1498 | 10 | 照搬 |  | `domain/collabPlan.js` |
| `collabKpi` | 1508 | 8 | 重写 | 拼 HTML | `views/collab/CollabKpi.vue` |
| `collabStatusTopHtml` | 1516 | 32 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabStatus.vue` 里的顶栏 |
| `collabKpisHtml` | 1548 | 25 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabStatus.vue` 里的四张指标卡（`views/collab/CollabKpi.vue`） |
| `collabMemberHeadHtml` | 1573 | 10 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabStatus.vue` 里的成员卡片头（列表 / 拓扑切换） |
| `collabPreviewWord` | 1583 | 18 | 改签名 | 读写顶层状态 | `views/collab/statusModel.ts`（参数改为 `(collabDoctor, entry)`） |
| `collabExpandHtml` | 1601 | 31 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabExpand.vue` |
| `collabStatusListHtml` | 1632 | 28 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabStatusList.vue` |
| `collabRecentItems` | 1660 | 15 | 照搬 |  | `domain/collabPlan.js` |
| `collabRecentRow` | 1675 | 16 | 重写 | 拼 HTML | `views/collab/CollabRecent.vue` 里的每一行 |
| `collabRecentHtml` | 1691 | 17 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabRecent.vue` |
| `collabDefineHtml` | 1708 | 17 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabDefine.vue` |
| `collabBrokerFace` | 1725 | 24 | 改签名 | 读写顶层状态 | `views/collab/statusModel.ts`（参数改为 `({ collabSnap, collabFleet }, open, entries)`） |
| `collabTopoFaces` | 1749 | 30 | 改签名 | 读写顶层状态 | `views/collab/statusModel.ts`（参数改为 `({ collabLiveState, collabFleet }, entries)`） |
| `collabEdgeDetailHtml` | 1779 | 41 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabTopoDetail.vue` 里的 `edgeDetail()` |
| `collabNodeDetailHtml` | 1820 | 15 | 重写 | 拼 HTML | `views/collab/CollabTopoDetail.vue` 里的 `nodeDetail()` |
| `collabTopoDetailHtml` | 1835 | 24 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabTopoDetail.vue` |
| `collabPaintTopo` | 1859 | 40 | 重写 | 拼 HTML、读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值 | `views/collab/CollabStatus.vue`（布局和连线随重画算、记进 `s.topoCache`）加 `views/collab/CollabTopoCanvas.vue`（重画后用 topoMount 就地更新） |
| `collabStatusShellHtml` | 1899 | 8 | 重写 | 拼 HTML | `views/collab/CollabStatus.vue` |
| `collabPaintStatus` | 1907 | 36 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值 | `views/collab/CollabStatus.vue`（各块跟着 paint 重画；列表视图不动拓扑，拓扑视图不动列表） |
| `collabDoctorHtml` | 1943 | 14 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabDoctor.vue` |
| `collabShellHtml` | 1957 | 10 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabView.vue`（按外壳键换 key）和 `views/collab/CollabWizard.vue` |
| `collabSlotHtml` | 1967 | 6 | 重写 | 读写顶层状态；经由调用：拼 HTML | `views/collab/CollabView.vue`、`views/collab/CollabWizard.vue` 里的 `[data-collab-slot]` |
| `renderCollab` | 1973 | 25 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore.render()`（重画计数 `paint` 加一）加 `views/collab/CollabView.vue`（摘要、工具栏、按外壳键换内容） |
| `collabPaintAssignPreview` | 1998 | 61 | 重写 | 拼 HTML、读写顶层状态；经由调用：碰 DOM、存储或网络 | `views/collab/CollabAssign.vue`（校验、徽标、错误跟着重画算；拓扑预览在 `paintPreview()`） |
| `collabFillDbs` | 2059 | 12 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML | `views/collab/CollabAssign.vue`（重画记号 `data-stamp` 变了才重建 `views/collab/CollabDbs.vue`） |
| `collabPlanFromDraft` | 2071 | 38 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `({ collabDraft, collabFleet, collabSecrets })`）；`collabStore.planFromDraft()` |
| `collabReadBrokerDom` | 2109 | 8 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `collabStore` 模块私有（`readBrokerDom()`）：组标识和端口经 `bindCollabDom` 登记的读法现读（契约 C10） |
| `collabReadAssignDom` | 2117 | 20 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `collabStore` 模块私有（`readAssignDom()`）：地址输入框和库勾选框经 `bindCollabDom` 登记的读法现读（契约 C10） |
| `collabPatchBrokerMsg` | 2137 | 11 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `collabStore` 模块私有（`patchBrokerMsg()`）：算出提示写进 `s.brokerMsg`，由向导画 |
| `collabFillSteps` | 2148 | 8 | 重写 | 拼 HTML；经由调用：碰 DOM、存储或网络 | `modals/CollabOpModal.vue`（步骤在 `collabStore.s.op`） |
| `collabOpShow` | 2156 | 7 | 重写 | 经由调用：碰 DOM、存储或网络 | `modals/CollabOpModal.vue`（哪一块显示看 `collabStore.s.opKind`） |
| `collabOpSync` | 2163 | 13 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `collabStore.opOkOn()`（确定按钮能不能点，解散时现读页面上的输入框）和 `collabStore.opSync()`（重画） |
| `collabOpCancel` | 2176 | 4 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络 | `collabStore.opCancel`（收起弹窗走 `uiStore.hideModal`） |
| `collabOpOpenDissolve` | 2180 | 25 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML | `collabStore.opOpenDissolve`（标题、步骤、确定按钮写进 `s.op`，打开走 `uiStore.showModal`） |
| `collabOpOpenRemove` | 2205 | 21 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore.opOpenRemove`（同上） |
| `collabOpOpenRotate` | 2226 | 19 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore.opOpenRotate`（同上） |
| `collabOpOk` | 2245 | 11 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `collabStore.opOk` |
| `collabFillHosts` | 2256 | 8 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(collabDraft, collabFleet)`） |
| `collabMakeDraft` | 2264 | 34 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `(project, mode, collabSecrets)`），返回新草稿和要留的密钥；`collabStore` 模块私有的 `makeDraft()` 写回状态并清掉预检、下发、收敛的结果 |
| `collabLoadDbnums` | 2298 | 18 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore` 模块私有（`loadDbnums()`，读完 `render()`） |
| `collabEnsureDbnums` | 2316 | 8 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore` 模块私有（`ensureDbnums()`） |
| `collabProbeSite` | 2324 | 53 | 重写 | 经由调用：读环境值、读写顶层状态、碰 DOM、存储或网络 | `collabStore` 模块私有（`probeSite()`） |
| `collabProbeServer` | 2377 | 37 | 重写 | 经由调用：读环境值、读写顶层状态、碰 DOM、存储或网络 | `collabStore` 模块私有（`probeServer()`） |
| `collabRefreshEntry` | 2414 | 14 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore.refreshEntry`（页签显隐写进 `collabStore.tabVisible`） |
| `collabRefreshFleet` | 2428 | 18 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore.refreshFleet` |
| `collabSend` | 2446 | 7 | 重写 | 经由调用：读写顶层状态、读环境值、碰 DOM、存储或网络 | `collabStore` 模块私有（`send()`） |
| `collabIo` | 2453 | 14 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore` 模块私有（`io()`） |
| `collabStartPrecheck` | 2467 | 21 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore.startPrecheck` |
| `collabStartDeploy` | 2488 | 22 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore.startDeploy` |
| `collabServerCapsOf` | 2510 | 11 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `({ collabFleet, agentInfo }, member)`） |
| `collabReadSnap` | 2521 | 32 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络 | `collabStore` 模块私有（`readSnap()`） |
| `collabWaitConverge` | 2553 | 31 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore` 模块私有（`waitConverge()`） |
| `collabReadBroker` | 2584 | 10 | 重写 | 经由调用：读写顶层状态、读环境值、碰 DOM、存储或网络 | `collabStore` 模块私有（`readBroker()`） |
| `collabRefreshStatus` | 2594 | 24 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore.refreshStatus` |
| `collabRefreshLiveOnly` | 2619 | 56 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore.refreshLiveOnly`（保持 legacy-changes L10 的表现） |
| `collabStatusPlan` | 2675 | 31 | 改签名 | 读写顶层状态；经由调用：读环境值 | `domain/collabPlan.js`（手写段，参数改为 `({ collabProjects, collabGroupKey, collabFleet, collabSecrets, location })`）；`collabStore.statusPlan()` |
| `collabBrokerBase` | 2706 | 7 | 改签名 | 读写顶层状态、读环境值 | `domain/collabPlan.js`（手写段，参数改为 `({ collabFleet, location }, group)`） |
| `collabRunOpList` | 2713 | 9 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore` 模块私有（`runOpList()`） |
| `collabGoWizard` | 2722 | 14 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore.goWizard` |
| `collabGoStatus` | 2736 | 11 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore.goStatus` |
| `collabOnAct` | 2747 | 154 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore.onAct(act, ctx)`：按钮和它外层的 data-* 由视图取好传进来，带 aria-disabled 的按钮由视图先拦掉（和旧的委托一样） |
| `collabNext` | 2901 | 42 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore.next` |
| `collabConfirmDeploy` | 2943 | 12 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore.confirmDeploy` |
| `collabRetryFrom` | 2955 | 8 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `collabStore.retryFrom` |
| `collabRotate` | 2963 | 9 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore.rotate` |
| `collabBroadcast` | 2972 | 13 | 重写 | 经由调用：读写顶层状态、读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore.broadcast` |
| `collabRemove` | 2985 | 15 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore.remove` |
| `collabDissolve` | 3000 | 19 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore.dissolve` |
| `collabRetryInbox` | 3019 | 26 | 重写 | 经由调用：读写顶层状态、读环境值、拼 HTML、碰 DOM、存储或网络 | `collabStore.retryInbox` |
| `collabRetryMemberDead` | 3045 | 10 | 重写 | 经由调用：读写顶层状态、读环境值、拼 HTML、碰 DOM、存储或网络 | `collabStore.retryMemberDead` |
| `collabSelectedEdge` | 3055 | 7 | 改签名 | 读写顶层状态 | `domain/collabPlan.js`（手写段，参数改为 `({ collabTopoSel, collabTopoCache })`） |
| `collabRetrySelected` | 3062 | 12 | 重写 | 经由调用：读写顶层状态、读环境值、拼 HTML、碰 DOM、存储或网络 | `collabStore.retrySelected` |
| `collabPushLocations` | 3074 | 16 | 重写 | 经由调用：读写顶层状态、读环境值、拼 HTML、碰 DOM、存储或网络 | `collabStore.pushLocations` |
| `collabCover` | 3090 | 23 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络、读环境值 | `collabStore.cover` |
| `collabToggleDoctor` | 3113 | 19 | 重写 | 读写顶层状态；经由调用：读环境值、碰 DOM、存储或网络、拼 HTML | `collabStore.toggleDoctor` |
| `collabCopyFw` | 3132 | 12 | 重写 | 读环境值；经由调用：读写顶层状态、拼 HTML、碰 DOM、存储或网络 | `collabStore.copyFw`（和旧实现一样只用 `navigator.clipboard`，写不进去让人自己复制） |
| `collabOnField` | 3144 | 20 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML | `collabStore.onField` |
| `collabOnDb` | 3164 | 13 | 重写 | 读写顶层状态；经由调用：拼 HTML、碰 DOM、存储或网络 | `collabStore.onDb`（勾选框外层的高亮由视图跟着勾选框画） |
| `enterCollab` | 3177 | 9 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、拼 HTML、读环境值 | `collabStore.enter`（`boot()` 里登记给 `uiStore.onEnterView('collab', …)`） |
| `collabLiveTick` | 3186 | 6 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | `collabStore.liveTick` |
| `collabTick` | 3192 | 11 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | `collabStore.tick` |
| `collabBoot` | 3203 | 31 | 重写 | 读写顶层状态；经由调用：碰 DOM、存储或网络、读环境值、拼 HTML | `collabStore.boot`（点击、输入的委托在视图里） |

## j2-collab-topo.js（12 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `topoLayout` | 7 | 162 | 照搬 |  | `domain/collabTopo.js` |
| `topoEdges` | 170 | 105 | 照搬 |  | `domain/collabTopo.js` |
| `topoEdgeState` | 276 | 113 | 照搬 |  | `domain/collabTopo.js` |
| `topoByKey` | 390 | 8 | 照搬 |  | `domain/collabTopo.js` |
| `topoDropMissing` | 399 | 9 | 照搬 |  | `domain/collabTopo.js` |
| `topoPlace` | 409 | 6 | 照搬 |  | `domain/collabTopo.js` |
| `topoSlot` | 416 | 5 | 照搬 |  | `domain/collabTopo.js` |
| `topoPathD` | 422 | 6 | 照搬 |  | `domain/collabTopo.js` |
| `topoArrowPoints` | 429 | 15 | 照搬 |  | `domain/collabTopo.js` |
| `topoEnsureCard` | 445 | 20 | 重写 | 拼 HTML、碰 DOM、存储或网络 | `views/collab/topoMount.ts`（固定结构改用 DOM 接口拼） |
| `topoEnsureEdge` | 466 | 27 | 重写 | 碰 DOM、存储或网络 | `views/collab/topoMount.ts` |
| `topoMount` | 494 | 160 | 重写 | 拼 HTML、碰 DOM、存储或网络 | `views/collab/topoMount.ts`（「查看 →」按钮改用 DOM 接口拼） |

## j3-collab-live.js（13 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `livePollMs` | 8 | 19 | 照搬 |  | `domain/collabLive.js` |
| `liveFallback` | 29 | 88 | 照搬 |  | `domain/collabLive.js` |
| `liveMerge` | 119 | 609 | 照搬 |  | `domain/collabLive.js` |
| `liveEvents` | 730 | 175 | 照搬 |  | `domain/collabLive.js` |
| `collabReducedMotion` | 914 | 7 | 改签名 | 读环境值 | `collabStore` 模块私有（`reducedMotion()`） |
| `collabClearReplayTimers` | 923 | 6 | 改签名 | 读写顶层状态 | `collabStore` 模块私有（`clearReplayTimers()`） |
| `collabScheduleSyntheticReplay` | 931 | 51 | 重写 | 读写顶层状态；经由调用：读环境值、拼 HTML、碰 DOM、存储或网络 | `collabStore` 模块私有（`scheduleSyntheticReplay()`，每帧 `render()`） |
| `collabFmtBytes` | 983 | 7 | 照搬 |  | `domain/collabLive.js` |
| `collabLiveSideHtml` | 992 | 69 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabLiveSide.vue` |
| `collabLiveBarHtml` | 1063 | 24 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabLiveBar.vue` |
| `collabGuideModel` | 1096 | 179 | 照搬 |  | `domain/collabLive.js` |
| `collabGuideCardHtml` | 1277 | 41 | 重写 | 拼 HTML、读写顶层状态 | `views/collab/CollabGuideCard.vue` |
| `collabStepTipHtml` | 1320 | 26 | 重写 | 拼 HTML | `views/collab/CollabSteps.vue` |

## i-init.js（2 个）

| 名字 | 行 | 行数 | 分类 | 原因 | 去向 |
|---|---:|---:|---|---|---|
| `startLoops` | 4 | 15 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | `stores/boot.ts` `startLoops` |
| `bindUi` | 21 | 139 | 重写 | 读写顶层状态、碰 DOM、存储或网络；经由调用：读环境值、拼 HTML | 删除：各组件在模板里绑自己的事件；整页的监听在 `uiStore.installGlobalListeners` 和 `stores/boot.ts`（M1 已接：侧栏、页面可见性、地址栏变化；其余随各里程碑） |
