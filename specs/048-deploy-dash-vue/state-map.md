# 状态去向表（Spec 048）

由 `web-vue/scripts/inventory.mjs --write` 生成骨架，之后手工维护。重新生成会覆盖手工填的内容，所以默认不覆盖已有文件。

旧面板的顶层可变状态共 135 个：`let` 130 个，当容器或缓存用的 `const` 5 个。每个都要在「去向」里填下面四种之一（plan.md §3.5）：

- `xxStore.字段`：进某个 store
- `组件局部`：只有一个组件用
- `模块私有`：只在一个模块内用，不需要响应式
- `删除`：只为省 DOM 写入而存在的缓存等，新架构不需要

「引用」是用到它的顶层函数个数。

## c0-servers.js（14 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `token` | 347 | let | `consumeUrlHashToken() \|\| localStorage.getIte…` | 8 | `fleetStore.token` | 本页所在那台服务器的令牌 |
| `pendingBootImport` | 348 | let | `consumeUrlHashImport()` | 1 | 模块私有（`fleetStore`） | 由 `takePendingImport()` 取走 |
| `activeBase` | 349 | let | `normalizeServerBase(localStorage.getItem(ACT…` | 82 | `fleetStore.activeBase` |  |
| `curSite` | 353 | let | `rememberedSite(activeBase)` | 18 | `fleetStore.curSite` |  |
| `siteRows` | 355 | let | `null` | 7 | `fleetStore.siteRows` | 整体替换，不做深层代理 |
| `sitesSeq` | 356 | let | `0` | 1 | 模块私有（`fleetStore`） |  |
| `switchEpoch` | 357 | let | `0` | 54 | `fleetStore.epoch` | 只由 `switchTarget()` 加一（S1）；旧代码到处比它，现在由 `apiClient` 统一判断（S2） |
| `probingSites` | 358 | let | `false` | 1 | 模块私有（`fleetStore`） |  |
| `editingServerBase` | 359 | let | `''` | 6 | 模块私有（`fleetStore`） | 连接框打开时记下「在编辑哪一台」，关框时清掉 |
| `shareModalSelected` | 360 | let | `new Set()` | 6 | 模块私有（`fleetStore` 的 `shareSelected`） | 清单画出来那一刻的勾选另记在 `shareForm.rows` 的 checked0 里 |
| `shareLastEncoded` | 361 | let | `null` | 2 | 模块私有（`fleetStore` 的 `shareLast`） |  |
| `importPlannedItems` | 362 | let | `[]` | 6 | `fleetStore.importForm.items` | 旧实现挂在数组上的 activeHint 改成模块私有的 `importActiveHint` |
| `importSelectedIdx` | 363 | let | `new Set()` | 7 | `fleetStore.importPicked` |  |
| `importProbeSeq` | 364 | let | `0` | 3 | 模块私有（`fleetStore`） | 见「纪元与序号计数器」 |

## c1-core.js（34 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `modalStack` | 290 | const | `[]` | 2 | `uiStore.modalStack` |  |
| `confirmResolve` | 337 | let | `null` | 2 | 模块私有（`uiStore`） |  |
| `lastSeq` | 366 | let | `0` | 3 | 模块私有（`statusStore`） |  |
| `lastInstance` | 367 | let | `''` | 3 | 模块私有（`statusStore`） |  |
| `lastNoticeSeq` | 368 | let | `0` | 6 | 模块私有（`statusStore`） | 已经看过的通知序号；别处要比它时用 `statusStore.lastNoticeSeq()` 读 |
| `noticeReady` | 369 | let | `false` | 4 | 模块私有（`statusStore`） |  |
| `noticeFetching` | 370 | let | `false` | 1 | 模块私有（`statusStore`） |  |
| `recentNotices` | 371 | let | `[]` | 5 | `statusStore.recentNotices` | 整体替换，不做深层代理（S6） |
| `lastStatus` | 372 | let | `null` | 49 | `statusStore.lastStatus` | 整体替换，不做深层代理（S6） |
| `agentInfo` | 373 | let | `null` | 19 | `fleetStore.agentInfo` | 属于「当前目标」：有没有多站点能力要看它 |
| `logSource` | 374 | let | `'backend'` | 5 | `logStore.logSource` |  |
| `logLevel` | 375 | let | `'all'` | 2 | `logStore.logLevel` |  |
| `logAfter` | 376 | let | `-1` | 2 | 模块私有（`logStore`） | 读日志的游标 |
| `logLines` | 377 | let | `[]` | 6 | 模块私有（`logStore`） | 缓冲里的行；要显示的那些算出来放在 `logStore.rows` |
| `logPaused` | 378 | let | `false` | 3 | `logStore.logPaused` |  |
| `dbnumsList` | 379 | let | `[]` | 8 | `dbnumsStore.list` | 整体替换（shallowRef），切换目标时清空 |
| `selectedDbnums` | 380 | let | `new Set()` | 7 | `dbnumsStore.selected` | 次序是勾的先后，生成时请求里的库号照这个次序；切换目标时清空 |
| `svcVersions` | 381 | let | `{}` | 16 | `upgradeStore.svcVersions` | 整体替换；弹窗里的写入（上传、升级、回滚、从路径暂存返回的 entry）也是换一份新对象 |
| `svcCompareMap` | 382 | let | `{}` | 12 | `upgradeStore.svcCompareMap` | 按路径对比的结果；整体替换 |
| `localComparisons` | 383 | let | `{}` | 14 | `upgradeStore.localComparisons` | 对比本地包、选本地文件的结果；整体替换 |
| `pkgCmpArts` | 384 | let | `null` | 4 | `upgradeStore.pkgCmpArts` | 「对比本地包」认出的候选 |
| `cmpServerPref` | 386 | let | `localStorage.getItem(CMP_SERVER_KEY) \|\| ''` | 6 | `upgradeStore.cmpServerPref` |  |
| `addingForCompare` | 387 | let | `false` | 5 | 模块私有（`fleetStore` 的 `serverForCompare`） | 连接框是不是「添加待升级/对比服务器」打开的 |
| `peerCompare` | 388 | let | `{ base: null, host: '', role: '', loading: f…` | 6 | `upgradeStore.peerCompare` | 整体替换 |
| `upgradeInventory` | 389 | let | `{}` | 6 | 模块私有（`upgradeStore`） | 按服务器记；移除服务器时丢掉；用例经 `probe` 看 |
| `upgradeHistory` | 390 | let | `{}` | 3 | 模块私有（`upgradeStore`） | 按服务器记；移除服务器时丢掉 |
| `releaseSelection` | 391 | let | `null` | 4 | 模块私有（`upgradeStore`） | 切换服务器时丢掉（`resetForTarget`） |
| `upgradeKeys` | 392 | let | `{}` | 7 | 模块私有（`upgradeStore`） | 只在内存里，不进 store 的状态、不写浏览器存储；移除服务器时丢掉，编辑时改了地址跟着挪（`fleetStore.onServerEdit` 的 `moved`）；用例经 `probe.hasKey` 只看有没有 |
| `upgradeModalSvc` | 393 | let | `'backend'` | 16 | `upgradeStore.upgradeModalSvc` |  |
| `upgradeBusy` | 394 | let | `false` | 11 | `upgradeStore.upgradeBusy` |  |
| `fleetCache` | 395 | let | `{}` | 6 | `fleetStore.fleetCache` |  |
| `curView` | 396 | let | `'overview'` | 16 | `uiStore.curView` |  |
| `needsToken` | 397 | let | `false` | 10 | `statusStore.needsToken` |  |
| `clockOffset` | 398 | let | `0` | 3 | `statusStore.clockOffset` |  |

## c2-status.js（15 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `conn` | 7 | let | `newConn()` | 5 | `statusStore.conn` |  |
| `hist` | 65 | let | `[]` | 7 | `statusStore.hist` | 整体替换，不做深层代理（S6） |
| `histWorst` | 66 | let | `{}` | 3 | 模块私有（`statusStore`） |  |
| `histLastAt` | 67 | let | `0` | 2 | 模块私有（`statusStore`） |  |
| `histSavedAt` | 67 | let | `0` | 2 | 模块私有（`statusStore`） |  |
| `stateSince` | 213 | let | `{}` | 3 | 模块私有（`statusStore`） | 各服务从什么时候起是现在这个状态；外面用 `statusStore.waitingMsOf(s)` |
| `doctorFinding` | 244 | let | `null` | 5 | `jobsStore.doctorFinding` |  |
| `curProblems` | 361 | let | `[]` | 4 | `statusStore.ctx.problems` | 改成计算值。问题清单浮层打开时拿当时的一份来画，点的时候按当前的清单做（旧行为，见 legacy-changes.md 的 L6） |
| `activeSiteInfo` | 362 | let | `null` | 5 | `statusStore.activeSiteInfo` | 改成计算值，不再在画页面时顺手赋值 |
| `statusEpoch` | 1630 | let | `0` | 2 | 模块私有（`statusStore`） |  |
| `statusAbort` | 1630 | let | `null` | 2 | 模块私有（`statusStore`） |  |
| `myJobs` | 1689 | const | `new Set()` | 4 | `jobsStore.myJobs` |  |
| `jobWatchReady` | 1690 | let | `false` | 2 | 模块私有（`jobsStore`） |  |
| `lastJobId` | 1690 | let | `null` | 2 | 模块私有（`jobsStore`） |  |
| `plantUiPending` | 1833 | const | `new Map()` | 3 | `jobsStore.plantUiPending` | 普通的 Map，不需要响应式 |

## c3-actions.js（12 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `logEpoch` | 7 | let | `0` | 4 | 模块私有（`logStore`） |  |
| `logLoaded` | 7 | let | `false` | 5 | 模块私有（`logStore`） |  |
| `logErr` | 7 | let | `''` | 5 | 模块私有（`logStore`） |  |
| `logFollow` | 8 | let | `true` | 6 | `logStore.logFollow` |  |
| `logUnseen` | 8 | let | `0` | 6 | `logStore.logUnseen` |  |
| `logUid` | 8 | let | `0` | 3 | 模块私有（`logStore`） |  |
| `logAbort` | 8 | let | `null` | 2 | 模块私有（`logStore`） |  |
| `logFile` | 8 | let | `''` | 3 | 模块私有（`logStore`） |  |
| `logCleared` | 8 | let | `false` | 5 | 模块私有（`logStore`） |  |
| `logDom` | 9 | let | `{ key: '', upto: 0, rows: false }` | 2 | 模块私有（`logStore`） | 记着上一次显示用的筛选条件和显示到第几行，用来判断能不能只接上新行；不再代表页面上的元素 |
| `allLogCursors` | 10 | let | `{}` | 2 | 模块私有（`logStore`） |  |
| `logSearchTimer` | 11 | let | `0` | 1 | 组件局部（`LogCard.vue` 的 `searchTimer`） |  |

## d-dbnums.js（2 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `dbnumsErr` | 1 | let | `''` | 2 | `dbnumsStore.err` | 和旧实现一样切换目标时不清 |
| `dbnumsSort` | 2 | const | `{ key: 'dbnum', desc: false }` | 3 | `dbnumsStore.sort` |  |

## d2-rooms.js（3 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `roomsSt` | 271 | const | `{ list: null, // 手里的清单：最近一次读成（state = ok）的那份…` | 12 | `roomsStore` 模块私有的 `st`（`peek()` 只读看） | 不做响应式（清单上千行，S6）：旧代码调 `renderRooms()` 的地方调 `touch()`，页面按 `roomsView` 重算；切换目标时清掉，搜索词和排序留着 |
| `roomsPaintSeq` | 470 | let | `0` | 1 | `useChunkedList` 私有的 `seq` | 补到一半又要画别的，旧的那一轮看到序号变了自己停下 |
| `roomsPaintCond` | 471 | let | `''` | 1 | `useChunkedList` 私有的 `lastCond` | 条件变了表滚回顶上；条件没变时头一批写到眼下看着的那一行 |

## e-jobs.js（1 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `selectedJobId` | 1 | let | `null` | 4 | `jobsStore.selectedJobId` |  |

## f2-config.js（9 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `lastConfigGuard` | 4 | let | `null` | 4 | `configStore.guardCfg` | 读到设置时换；保存前校验端口是否在保护名单里 |
| `lastConfigRooms` | 6 | let | `null` | 2 | `roomsStore.configRooms`（shallowRef） | 两套规则面板共用；设置页那一块跟着它显隐 |
| `cfgFlashTimer` | 10 | let | `0` | 1 | `ConfigView.vue` 私有的 `flashTimer` |  |
| `cfgSpyLockUntil` | 11 | let | `0` | 2 | `ConfigView.vue` 私有的 `spyLockUntil` | 跳到某一组以后 900 毫秒内滚动不改亮的按钮 |
| `cfgLoading` | 13 | let | `null` | 3 | `configStore` 模块私有的 `loading`（`isLoading()` 只读看） | 跳到某一组要等它读完；只认最后一次读取 |
| `cfgSaving` | 14 | let | `false` | 2 | `configStore.saving` | 两个保存按钮共用；「保存并重新部署」跟着置灰 |
| `roomsRuleConfigLoading` | 357 | let | `false` | 1 | 模块私有（`roomsStore`） |  |
| `roomRulePreviewing` | 454 | let | `false` | 1 | 模块私有的 `previewingAny`（`roomsStore`） | 两套面板共用；按钮置灰看每套面板自己的 `previewing` |
| `roomRuleSaving` | 559 | let | `false` | 3 | 模块私有的 `savingAny`（`roomsStore`） | 两套面板共用；按钮置灰看每套面板自己的 `saving` |

## f3-site.js（8 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `siteGateSeq` | 28 | let | `0` | 3 | 模块私有的序号（`siteStore`） | 见下面的「纪元与序号计数器」 |
| `sitePassedBase` | 33 | let | `null` | 4 | 模块私有（`siteStore`） | 闸门放行时记下是哪台服务器；提交时对不上就重新判一次 |
| `siteMode` | 37 | let | `''` | 2 | `siteStore.siteMode`（ref） | 走查场景要读，`compat/walkBridge.ts` 以 `window.siteMode` 只读暴露 |
| `siteProjSeq` | 378 | let | `0` | 2 | 模块私有的序号（`siteStore`） | 见下面的「纪元与序号计数器」 |
| `siteMdbSeq` | 378 | let | `0` | 2 | 模块私有的序号（`siteStore`） | 见下面的「纪元与序号计数器」 |
| `siteProjects` | 378 | let | `[]` | 3 | 模块私有（`siteStore`） | 下拉框画的是 `view.namePick` |
| `siteMdbs` | 378 | let | `[]` | 4 | 模块私有（`siteStore`） | 下拉框画的是 `view.mdbPick`；旧用例直接给这个变量赋值，新用例经 `probe.setMdbs` |
| `siteRun` | 755 | let | `null` | 5 | 模块私有（`siteStore`） | 正在跟的那次新建；用例经 `probe.running` 看有没有 |

## g-upgrade-open.js（1 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `upgradeRunSig` | 39 | let | `''` | 2 | 模块私有（`upgradeStore`） | 上次画弹窗时这个服务的运行状态，`syncUpgradeModalRunState` 拿它比 |

## j-collab.js（28 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `collabStage` | 917 | let | `'list'` | 25 | `collabStore.s.stage` | 协同的页面状态是一份不做深层响应的普通对象 `s`（名字去掉 `collab` 前缀），改完调 `render()`（旧的 `renderCollab()`）让视图重画，重画时机和旧实现一样 |
| `collabFleet` | 918 | let | `null` | 9 | `collabStore.s.fleet` | |
| `collabProjects` | 919 | let | `[]` | 6 | `collabStore.s.projects` | |
| `collabDraft` | 920 | let | `null` | 29 | `collabStore.s.draft` | 草稿上挂着下发计划 `_plan`，计划里带着密钥（和旧实现一样只在内存） |
| `collabSecrets` | 921 | let | `null` | 15 | 模块私有（`collabStore` 的 `secrets`，不进 `s`） | 不进任何存储；视图只经 `hasSecrets()` 看有没有，用例查下发后两份浏览器存储里没有密钥 |
| `collabBusy` | 922 | let | `false` | 14 | `collabStore.s.busy` | |
| `collabEpoch` | 923 | let | `0` | 17 | `collabStore.s.epoch` | 见下面的「纪元与序号计数器」 |
| `collabEntryEpoch` | 924 | let | `0` | 1 | `collabStore.s.entryEpoch` | 见下面的「纪元与序号计数器」 |
| `collabFleetBusy` | 925 | let | `false` | 2 | `collabStore.s.fleetBusy` | 「刷新」按钮按 `collabStore.painted.fleetBusy`（重画那一刻的值）画，和旧页面一样灰到下一次重画，见 legacy-changes L11 |
| `collabTickN` | 926 | let | `0` | 1 | `collabStore.s.tickN` | |
| `collabPrecheckRows` | 927 | let | `null` | 5 | `collabStore.s.precheckRows` | |
| `collabResult` | 928 | let | `null` | 6 | `collabStore.s.result` | |
| `collabLive` | 929 | let | `''` | 4 | `collabStore.s.live` | |
| `collabGroupKey` | 930 | let | `''` | 5 | `collabStore.s.groupKey` | |
| `collabSnap` | 931 | let | `null` | 10 | `collabStore.s.snap` | |
| `collabDoctor` | 932 | let | `null` | 5 | `collabStore.s.doctor` | |
| `collabViewMode` | 933 | let | `collabStoredView()` | 4 | `collabStore.s.viewMode` | 初值读 `aios_collab_status_view`（`storedView()`） |
| `collabMemberOpen` | 934 | let | `''` | 5 | `collabStore.s.memberOpen` | |
| `collabTopoSel` | 935 | let | `''` | 6 | `collabStore.s.topoSel` | |
| `collabTopoCache` | 936 | let | `null` | 4 | `collabStore.s.topoCache` | 拓扑视图画图时写 |
| `collabOpKind` | 937 | let | `''` | 6 | `collabStore.s.opKind` | 操作弹窗里哪一块显示看它；弹窗的标题、步骤、确定按钮在 `s.op`，开关走 `uiStore.showModal` / `hideModal` |
| `collabOpMember` | 938 | let | `''` | 4 | `collabStore.s.opMember` | |
| `collabOpened` | 939 | let | `false` | 1 | `collabStore.s.opened` | |
| `collabConverge` | 940 | let | `null` | 4 | `collabStore.s.converge` | |
| `collabBooted` | 941 | let | `false` | 1 | `collabStore.s.booted` | |
| `collabStatusInFlight` | 942 | let | `false` | 2 | `collabStore.s.statusInFlight` | |
| `collabRefreshSeq` | 943 | let | `0` | 2 | `collabStore.s.refreshSeq` | 见下面的「纪元与序号计数器」 |
| `collabReplayTimers` | 944 | let | `[]` | 2 | 模块私有（`collabStore` 的 `replayTimers`） | |

## j3-collab-live.js（6 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `collabLivePaused` | 909 | let | `false` | 3 | `collabStore.s.livePaused` | |
| `collabLiveOnlyActive` | 910 | let | `false` | 2 | `collabStore.s.liveOnlyActive` | |
| `collabLiveState` | 911 | let | `null` | 7 | `collabStore.s.liveState` | 合成回放就地改它再 `render()` |
| `collabLiveEvents` | 912 | let | `[]` | 2 | `collabStore.s.liveEvents` | |
| `collabGuideOpen` | 1092 | let | `null` | 3 | `collabStore.s.guideOpen` | |
| `collabGuideStep` | 1093 | let | `0` | 2 | `collabStore.s.guideStep` | |

## i-init.js（2 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `loopsStarted` | 1 | let | `false` | 1 | 模块私有（`stores/boot.ts`） |  |
| `probeTickCounter` | 2 | let | `0` | 1 | 模块私有（`stores/boot.ts`） |  |

## 纪元与序号计数器

旧代码靠这些计数器丢弃迟到的响应。新代码按 plan.md §3.5 的规则 S1–S3 处理。这里逐个写明由哪种机制接替：`fleetStore.epoch`、`useLatest`，或者它其实是游标而不是守卫。

| 名字 | 分片 | 引用 | 接替机制 |
|---|---|---:|---|
| `sitesSeq` | c0-servers.js | 1 | 模块私有的序号（`fleetStore`）：读站点清单只认最后发的那一次 |
| `switchEpoch` | c0-servers.js | 54 | `fleetStore.epoch`：只由 `switchTarget()` 加一（S1），迟到的答复由 `apiClient` 统一丢弃（S2） |
| `importProbeSeq` | c0-servers.js | 3 | 模块私有的序号（`fleetStore`）：导入预览的探测只采纳最后一次，重新解析或关框时加一。这些请求指定了服务器，不绑定 `fleetStore.epoch` |
| `lastSeq` | c1-core.js | 3 | 是游标不是守卫：状态的序号，下一轮带着去问（`statusStore` 模块私有） |
| `lastNoticeSeq` | c1-core.js | 6 | 是游标不是守卫：已经看过的通知序号（`statusStore` 模块私有） |
| `statusEpoch` | c2-status.js | 2 | 模块私有的纪元（`statusStore`）：重起状态轮询时加一，旧的那一轮循环自己退出；换目标后迟到的答复另由 `fleetStore.epoch` 挡 |
| `logEpoch` | c3-actions.js | 4 | 模块私有的纪元（`logStore`）：换来源、换目标、代理重启时加一，路上的答复作废 |
| `roomsPaintSeq` | d2-rooms.js | 1 | 模块私有的序号（`useChunkedList`）：补画的那一轮看到序号变了自己停下；房间清单的读取另有 `st.reads` 只认最后发的一次，换目标后迟到的答复由 `fleetStore.epoch` 挡 |
| `siteGateSeq` | f3-site.js | 3 | 模块私有的序号（`siteStore`）：打开向导、连目标服务器、提交时加一，读闸门的答复只认最后一次。这些请求指定了服务器，换目标后迟到的答复由代码自己比对 `fleetStore.epoch` 丢弃（和旧代码比对 `switchEpoch` 一样） |
| `siteProjSeq` | f3-site.js | 2 | 模块私有的序号（`siteStore`）：读工程下拉只认最后发的一次，清下拉时加一；另自己比对 `fleetStore.epoch` |
| `siteMdbSeq` | f3-site.js | 2 | 模块私有的序号（`siteStore`）：MDB 下拉只认清空以后发的那一次；另自己比对 `fleetStore.epoch` |
| `collabEpoch` | j-collab.js | 17 | `collabStore.s.epoch`，和旧实现一样自己核对：预检、下发、组上的操作、打开组状态、回列表时加一，路上的答复和下发引擎（`io.alive()`）看到变了就作废。协同的请求都指定了服务器，不绑定 `fleetStore.epoch` |
| `collabEntryEpoch` | j-collab.js | 1 | `collabStore.s.entryEpoch`：只读各台能力决定页签显隐的那一轮，只认最后发的一次 |
| `collabRefreshSeq` | j-collab.js | 2 | `collabStore.s.refreshSeq`：组状态的全量刷新和拓扑的实况刷新共用，只认最后发的一次；全量在途时实况让路（`s.statusInFlight`） |

## 定时器调用点

轮询和延时的周期、暂停条件要逐个照抄（规则 S5）。「接替」里填 `usePolling`、组件内的延时，或者删除。

| 位置 | 所在函数 | 种类 | 调用 | 周期与暂停条件 | 接替 |
|---|---|---|---|---|---|
| c1-core.js:34 | `sleep` | setTimeout | `setTimeout(r, ms)` | 按调用处给的毫秒数等一次 | 照搬：`domain/core.js` `sleep(ms)` |
| c1-core.js:88 | `timeoutSignal` | setTimeout | `setTimeout(() => c.abort(), ms)` | 按调用处给的毫秒数，到时中止请求（探测各台服务器 4 秒，立即刷新 5 秒；连接服务器弹窗里的几处在 M4） | 照搬：`domain/core.js` `timeoutSignal(ms)`，由 `services/apiClient.ts` 用 |
| c1-core.js:150 | `Tip` | setTimeout | `setTimeout(() => { if (cur === t && document.contains(t)) show(t); }, ` | 鼠标停留 350 毫秒后出提示框；键盘焦点马上出 | `uiStore` 的提示框（`tipArm`，同样的延时） |
| c1-core.js:283 | `toast` | setTimeout | `setTimeout(() => t.remove(), ttl)` | 出错的消息留 10 秒，其余 4.5 秒；指明一直留着的不自动消失 | `uiStore.toast()`（同样的时长） |
| c2-status.js:1643 | `pollStatus` | setTimeout | `setTimeout(() => { timedOut = true; ctl.abort(); }, STATUS_TIMEOUT)` | 一次状态请求最多等 40 秒（长轮询最长挂 25 秒，再宽限 15 秒） | `statusStore` 的状态轮询（同样的超时，常量 `STATUS_TIMEOUT` 照搬） |
| c2-status.js:1770 | `onJobFinished` | setTimeout | `setTimeout(() => loadServiceVersions(true), 1500)` | 启停类任务做完 1.5 秒后重读一次服务版本 | `jobsStore` 的 `onJobFinished`（同样的延时） |
| c3-actions.js:55 | `onLogSearchInput` | setTimeout | `setTimeout(() => renderLogs(), 180)` | 输入停 180 毫秒再筛；清空搜索词不等 | 组件内的延时：`LogCard.vue` `onSearchInput()` |
| c3-actions.js:184 | `pollLogs` | setTimeout | `setTimeout(() => ctl.abort(), 15000)` | 一次日志请求最多等 15 秒 | `logStore` 的日志轮询（同样的超时） |
| d2-rooms.js:473 | `roomsAfterPaint` | setTimeout | `setTimeout(fn, 0)` | 房间表每补一批（400 行）前等浏览器画完上一批：requestAnimationFrame 里再 setTimeout 0；要画别的时旧的那一轮自己停 | `composables/useChunkedList.ts` 的 `afterPaint`（同样的 requestAnimationFrame + setTimeout 0） |
| f2-config.js:98 | `gotoConfigGroup` | setTimeout | `setTimeout(go, 1500)` | 跳到某一组时设置还在读：最多等 1.5 秒就照样滚，已经滚过的不再滚 | `configStore.gotoConfigGroup` 里同样的 1.5 秒 |
| f2-config.js:113 | `scrollToConfigGroup` | setTimeout | `setTimeout(() => el.classList.remove('flash'), 1600)` | 刚跳到的那一组闪 1.6 秒；再跳一次重新计时 | `ConfigView.vue` 的 `scrollTo`（同样的 1.6 秒） |
| j-collab.js:2842 | `collabOnAct` | setTimeout | `setTimeout(() => { const runBox = byId('q-run'); const rec` | 点实况里的增量任务切到任务页以后等 60 毫秒，滚到正在跑的那一栏（或最近的记录）并让它闪一下 | `collabStore.onAct('go-task')` 里同样的 60 毫秒 |
| j-collab.js:2849 | `collabOnAct` | setTimeout | `setTimeout(() => target.classList.remove('ct-flash-highlight'), 1800)` | 闪 1.8 秒后去掉闪烁 | `collabStore.onAct('go-task')` 里同样的 1.8 秒 |
| j-collab.js:3231 | `collabBoot` | setInterval | `setInterval(collabTick, 10000)` | 每 10 秒一次：标签页在后台时 6 次才做一次；在看组状态（不忙）就重读组状态，否则每 6 次（一分钟）在看列表时重读列表、不在协同页时只读各台能力决定页签显隐 | `collabStore.boot()` 里同样的 10 秒定时：`collabStore.tick()` |
| j-collab.js:3232 | `collabBoot` | setInterval | `setInterval(collabLiveTick, 2000)` | 每 2 秒一次：在协同页、组状态的拓扑视图、实况没暂停、标签页在前台、不忙时只读各成员的实况；全量刷新在途时让路 | `collabStore.boot()` 里同样的 2 秒定时：`collabStore.liveTick()` |
| j3-collab-live.js:978 | `collabScheduleSyntheticReplay` | setTimeout | `setTimeout(applyFrame, offsetMs)` | 小文件在两次轮询之间落盘时，按 0 / 400 / 800 / 1400 毫秒分四帧回放到拓扑上；系统要求减少动态效果时不回放；下一次刷新先清掉没放完的 | `collabStore` 的 `scheduleSyntheticReplay()`（同样的四个时刻） |
| i-init.js:9 | `startLoops` | setInterval | `setInterval(tick, 1000)` | 每秒一次；标签页在后台时不做 | `stores/boot.ts` `startLoops()` 里每秒的定时：`statusStore.tick()`、`uiStore.tick()`、`fleetStore.refreshSaved()` |
| i-init.js:10 | `startLoops` | setInterval | `setInterval(() => { if (document.hidden && (++probeTickCounter %` | 每 10 秒探测一遍各台服务器；标签页在后台时每 6 次才做一次（每分钟） | `stores/boot.ts` `startLoops()` 里 10 秒的定时：`fleetStore.probeAll()` |

## 浏览器存储的键

键名和值的格式不能变（页面契约 C7）。「值的格式」从旧代码抄出。

| 存储 | 键 | 操作 | 位置 | 值的格式 | 接管的 store |
|---|---|---|---|---|---|
| localStorage | `aios_agent_token` | getItem、setItem | c0-servers.js:347 c0-servers.js:395 c0-servers.js:781 c0-servers.js:1142 等 8 处 | 令牌原文（本页所在那台服务器的） | `fleetStore` |
| localStorage | `aios_agent_username` | setItem、getItem | c0-servers.js:1069 c1-core.js:449 c1-core.js:472 | 上次登录用的账号名 | `fleetStore` |
| localStorage | `aios_collab_status_view` | getItem、setItem | j-collab.js:1000 j-collab.js:1413 | `topo` 或 `list`：组状态上次看的是拓扑还是列表；读到别的值按列表 | `collabStore` |
| localStorage | `aios_dash_active_server` | getItem、setItem | c0-servers.js:349 c0-servers.js:825 | 正看着的服务器地址（规范化后的 `http://主机:端口`）；本页所在的那台存空串 | `fleetStore` |
| localStorage | `aios_dash_cmp_server` | removeItem、setItem、getItem | c0-servers.js:766 c0-servers.js:1078 c1-core.js:386 g2-upgrade-cmp.js:264 等 5 处 | `__none__`（不对比）、`__local__`（比本页所在的那台）或一台服务器的地址；没选过就没有这个键 | `upgradeStore`（从列表移除那台服务器时，`fleetStore` 通知它清掉） |
| localStorage | `aios_dash_cur_sites` | getItem、setItem | c0-servers.js:328 c0-servers.js:344 | JSON 对象：键是服务器地址（本页所在的那台是 `local`），值是上次看的站点名；看默认站点就不记 | `fleetStore` |
| localStorage | `aios_dash_servers` | getItem、setItem | c0-servers.js:368 c0-servers.js:411 c0-servers.js:758 c0-servers.js:1064 等 5 处 | JSON 数组，每项 `{ base, token, username, name, note }`（别名最长 64 字，备注最长 120 字） | `fleetStore` |
| localStorage | `aios_dash_sidebar_collapsed` | setItem、getItem | c0-servers.js:495 i-init.js:161 | `1` 收起，`0` 展开 | `uiStore` |
| localStorage | `aios_dash_theme` | setItem | c1-core.js:412 | `dark` 或 `light` | `uiStore` 写；读在 index.html 开头的内联脚本里（首帧之前，和旧页面一样） |
| sessionStorage | `（计算得出）histKey()` | getItem、setItem | c2-status.js:80 c2-status.js:87 | 键是 `aios_dash_hist:` 加服务器地址（本页所在的那台是 `local`），看别的站点时再加 `\|站点名小写`；值是 JSON `{ v: 1, samples: [采样点] }` | `statusStore` |
