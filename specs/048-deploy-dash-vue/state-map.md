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
| `editingServerBase` | 359 | let | `''` | 6 | | |
| `shareModalSelected` | 360 | let | `new Set()` | 6 | | |
| `shareLastEncoded` | 361 | let | `null` | 2 | | |
| `importPlannedItems` | 362 | let | `[]` | 6 | | |
| `importSelectedIdx` | 363 | let | `new Set()` | 7 | | |
| `importProbeSeq` | 364 | let | `0` | 3 | | |

## c1-core.js（34 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `modalStack` | 290 | const | `[]` | 2 | `uiStore.modalStack` |  |
| `confirmResolve` | 337 | let | `null` | 2 | 模块私有（`uiStore`） |  |
| `lastSeq` | 366 | let | `0` | 3 | 模块私有（`statusStore`） |  |
| `lastInstance` | 367 | let | `''` | 3 | 模块私有（`statusStore`） |  |
| `lastNoticeSeq` | 368 | let | `0` | 6 | | |
| `noticeReady` | 369 | let | `false` | 4 | | |
| `noticeFetching` | 370 | let | `false` | 1 | | |
| `recentNotices` | 371 | let | `[]` | 5 | | |
| `lastStatus` | 372 | let | `null` | 49 | `statusStore.lastStatus` | 整体替换，不做深层代理（S6） |
| `agentInfo` | 373 | let | `null` | 19 | `fleetStore.agentInfo` | 属于「当前目标」：有没有多站点能力要看它 |
| `logSource` | 374 | let | `'backend'` | 5 | | |
| `logLevel` | 375 | let | `'all'` | 2 | | |
| `logAfter` | 376 | let | `-1` | 2 | | |
| `logLines` | 377 | let | `[]` | 6 | | |
| `logPaused` | 378 | let | `false` | 3 | | |
| `dbnumsList` | 379 | let | `[]` | 8 | | |
| `selectedDbnums` | 380 | let | `new Set()` | 7 | | |
| `svcVersions` | 381 | let | `{}` | 16 | | |
| `svcCompareMap` | 382 | let | `{}` | 12 | | |
| `localComparisons` | 383 | let | `{}` | 14 | | |
| `pkgCmpArts` | 384 | let | `null` | 4 | | |
| `cmpServerPref` | 386 | let | `localStorage.getItem(CMP_SERVER_KEY) \|\| ''` | 6 | | |
| `addingForCompare` | 387 | let | `false` | 5 | | |
| `peerCompare` | 388 | let | `{ base: null, host: '', role: '', loading: f…` | 6 | | |
| `upgradeInventory` | 389 | let | `{}` | 6 | | |
| `upgradeHistory` | 390 | let | `{}` | 3 | | |
| `releaseSelection` | 391 | let | `null` | 4 | | |
| `upgradeKeys` | 392 | let | `{}` | 7 | | |
| `upgradeModalSvc` | 393 | let | `'backend'` | 16 | | |
| `upgradeBusy` | 394 | let | `false` | 11 | | |
| `fleetCache` | 395 | let | `{}` | 6 | `fleetStore.fleetCache` |  |
| `curView` | 396 | let | `'overview'` | 16 | `uiStore.curView` |  |
| `needsToken` | 397 | let | `false` | 10 | `statusStore.needsToken` |  |
| `clockOffset` | 398 | let | `0` | 3 | `statusStore.clockOffset` |  |

## c2-status.js（15 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `conn` | 7 | let | `newConn()` | 5 | `statusStore.conn` |  |
| `hist` | 65 | let | `[]` | 7 | | |
| `histWorst` | 66 | let | `{}` | 3 | | |
| `histLastAt` | 67 | let | `0` | 2 | | |
| `histSavedAt` | 67 | let | `0` | 2 | | |
| `stateSince` | 213 | let | `{}` | 3 | | |
| `doctorFinding` | 244 | let | `null` | 5 | | |
| `curProblems` | 361 | let | `[]` | 4 | | |
| `activeSiteInfo` | 362 | let | `null` | 5 | `statusStore.activeSiteInfo` | 改成计算值，不再在画页面时顺手赋值 |
| `statusEpoch` | 1630 | let | `0` | 2 | 模块私有（`statusStore`） |  |
| `statusAbort` | 1630 | let | `null` | 2 | 模块私有（`statusStore`） |  |
| `myJobs` | 1689 | const | `new Set()` | 4 | `jobsStore.myJobs` |  |
| `jobWatchReady` | 1690 | let | `false` | 2 | | |
| `lastJobId` | 1690 | let | `null` | 2 | | |
| `plantUiPending` | 1833 | const | `new Map()` | 3 | | |

## c3-actions.js（12 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `logEpoch` | 7 | let | `0` | 4 | | |
| `logLoaded` | 7 | let | `false` | 5 | | |
| `logErr` | 7 | let | `''` | 5 | | |
| `logFollow` | 8 | let | `true` | 6 | | |
| `logUnseen` | 8 | let | `0` | 6 | | |
| `logUid` | 8 | let | `0` | 3 | | |
| `logAbort` | 8 | let | `null` | 2 | | |
| `logFile` | 8 | let | `''` | 3 | | |
| `logCleared` | 8 | let | `false` | 5 | | |
| `logDom` | 9 | let | `{ key: '', upto: 0, rows: false }` | 2 | | |
| `allLogCursors` | 10 | let | `{}` | 2 | | |
| `logSearchTimer` | 11 | let | `0` | 1 | | |

## d-dbnums.js（2 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `dbnumsErr` | 1 | let | `''` | 2 | | |
| `dbnumsSort` | 2 | const | `{ key: 'dbnum', desc: false }` | 3 | | |

## d2-rooms.js（3 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `roomsSt` | 271 | const | `{ list: null, // 手里的清单：最近一次读成（state = ok）的那份…` | 12 | | |
| `roomsPaintSeq` | 470 | let | `0` | 1 | | |
| `roomsPaintCond` | 471 | let | `''` | 1 | | |

## e-jobs.js（1 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `selectedJobId` | 1 | let | `null` | 4 | | |

## f2-config.js（9 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `lastConfigGuard` | 4 | let | `null` | 4 | | |
| `lastConfigRooms` | 6 | let | `null` | 2 | | |
| `cfgFlashTimer` | 10 | let | `0` | 1 | | |
| `cfgSpyLockUntil` | 11 | let | `0` | 2 | | |
| `cfgLoading` | 13 | let | `null` | 3 | | |
| `cfgSaving` | 14 | let | `false` | 2 | | |
| `roomsRuleConfigLoading` | 357 | let | `false` | 1 | | |
| `roomRulePreviewing` | 454 | let | `false` | 1 | | |
| `roomRuleSaving` | 559 | let | `false` | 3 | | |

## f3-site.js（8 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `siteGateSeq` | 28 | let | `0` | 3 | | |
| `sitePassedBase` | 33 | let | `null` | 4 | | |
| `siteMode` | 37 | let | `''` | 2 | | |
| `siteProjSeq` | 378 | let | `0` | 2 | | |
| `siteMdbSeq` | 378 | let | `0` | 2 | | |
| `siteProjects` | 378 | let | `[]` | 3 | | |
| `siteMdbs` | 378 | let | `[]` | 4 | | |
| `siteRun` | 755 | let | `null` | 5 | | |

## g-upgrade-open.js（1 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `upgradeRunSig` | 39 | let | `''` | 2 | | |

## j-collab.js（28 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `collabStage` | 917 | let | `'list'` | 25 | | |
| `collabFleet` | 918 | let | `null` | 9 | | |
| `collabProjects` | 919 | let | `[]` | 6 | | |
| `collabDraft` | 920 | let | `null` | 29 | | |
| `collabSecrets` | 921 | let | `null` | 15 | | |
| `collabBusy` | 922 | let | `false` | 14 | | |
| `collabEpoch` | 923 | let | `0` | 17 | | |
| `collabEntryEpoch` | 924 | let | `0` | 1 | | |
| `collabFleetBusy` | 925 | let | `false` | 2 | | |
| `collabTickN` | 926 | let | `0` | 1 | | |
| `collabPrecheckRows` | 927 | let | `null` | 5 | | |
| `collabResult` | 928 | let | `null` | 6 | | |
| `collabLive` | 929 | let | `''` | 4 | | |
| `collabGroupKey` | 930 | let | `''` | 5 | | |
| `collabSnap` | 931 | let | `null` | 10 | | |
| `collabDoctor` | 932 | let | `null` | 5 | | |
| `collabViewMode` | 933 | let | `collabStoredView()` | 4 | | |
| `collabMemberOpen` | 934 | let | `''` | 5 | | |
| `collabTopoSel` | 935 | let | `''` | 6 | | |
| `collabTopoCache` | 936 | let | `null` | 4 | | |
| `collabOpKind` | 937 | let | `''` | 6 | | |
| `collabOpMember` | 938 | let | `''` | 4 | | |
| `collabOpened` | 939 | let | `false` | 1 | | |
| `collabConverge` | 940 | let | `null` | 4 | | |
| `collabBooted` | 941 | let | `false` | 1 | | |
| `collabStatusInFlight` | 942 | let | `false` | 2 | | |
| `collabRefreshSeq` | 943 | let | `0` | 2 | | |
| `collabReplayTimers` | 944 | let | `[]` | 2 | | |

## j3-collab-live.js（6 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `collabLivePaused` | 909 | let | `false` | 3 | | |
| `collabLiveOnlyActive` | 910 | let | `false` | 2 | | |
| `collabLiveState` | 911 | let | `null` | 7 | | |
| `collabLiveEvents` | 912 | let | `[]` | 2 | | |
| `collabGuideOpen` | 1092 | let | `null` | 3 | | |
| `collabGuideStep` | 1093 | let | `0` | 2 | | |

## i-init.js（2 个）

| 名字 | 行 | 声明 | 初值 | 引用 | 去向 | 说明 |
|---|---:|---|---|---:|---|---|
| `loopsStarted` | 1 | let | `false` | 1 | 模块私有（`stores/boot.ts`） |  |
| `probeTickCounter` | 2 | let | `0` | 1 | 模块私有（`stores/boot.ts`） |  |

## 纪元与序号计数器

旧代码靠这些计数器丢弃迟到的响应。新代码按 plan.md §3.5 的规则 S1–S3 处理。这里逐个写明由哪种机制接替：`fleetStore.epoch`、`useLatest`，或者它其实是游标而不是守卫。

| 名字 | 分片 | 引用 | 接替机制 |
|---|---|---:|---|
| `sitesSeq` | c0-servers.js | 1 | |
| `switchEpoch` | c0-servers.js | 54 | |
| `importProbeSeq` | c0-servers.js | 3 | |
| `lastSeq` | c1-core.js | 3 | |
| `lastNoticeSeq` | c1-core.js | 6 | |
| `statusEpoch` | c2-status.js | 2 | |
| `logEpoch` | c3-actions.js | 4 | |
| `roomsPaintSeq` | d2-rooms.js | 1 | |
| `siteGateSeq` | f3-site.js | 3 | |
| `siteProjSeq` | f3-site.js | 2 | |
| `siteMdbSeq` | f3-site.js | 2 | |
| `collabEpoch` | j-collab.js | 17 | |
| `collabEntryEpoch` | j-collab.js | 1 | |
| `collabRefreshSeq` | j-collab.js | 2 | |

## 定时器调用点

轮询和延时的周期、暂停条件要逐个照抄（规则 S5）。「接替」里填 `usePolling`、组件内的延时，或者删除。

| 位置 | 所在函数 | 种类 | 调用 | 周期与暂停条件 | 接替 |
|---|---|---|---|---|---|
| c1-core.js:34 | `sleep` | setTimeout | `setTimeout(r, ms)` | | |
| c1-core.js:88 | `timeoutSignal` | setTimeout | `setTimeout(() => c.abort(), ms)` | | |
| c1-core.js:150 | `Tip` | setTimeout | `setTimeout(() => { if (cur === t && document.contains(t)) show(t); }, ` | | |
| c1-core.js:283 | `toast` | setTimeout | `setTimeout(() => t.remove(), ttl)` | | |
| c2-status.js:1643 | `pollStatus` | setTimeout | `setTimeout(() => { timedOut = true; ctl.abort(); }, STATUS_TIMEOUT)` | | |
| c2-status.js:1770 | `onJobFinished` | setTimeout | `setTimeout(() => loadServiceVersions(true), 1500)` | | |
| c3-actions.js:55 | `onLogSearchInput` | setTimeout | `setTimeout(() => renderLogs(), 180)` | | |
| c3-actions.js:184 | `pollLogs` | setTimeout | `setTimeout(() => ctl.abort(), 15000)` | | |
| d2-rooms.js:473 | `roomsAfterPaint` | setTimeout | `setTimeout(fn, 0)` | | |
| f2-config.js:98 | `gotoConfigGroup` | setTimeout | `setTimeout(go, 1500)` | | |
| f2-config.js:113 | `scrollToConfigGroup` | setTimeout | `setTimeout(() => el.classList.remove('flash'), 1600)` | | |
| j-collab.js:2842 | `collabOnAct` | setTimeout | `setTimeout(() => { const runBox = byId('q-run'); const rec` | | |
| j-collab.js:2849 | `collabOnAct` | setTimeout | `setTimeout(() => target.classList.remove('ct-flash-highlight'), 1800)` | | |
| j-collab.js:3231 | `collabBoot` | setInterval | `setInterval(collabTick, 10000)` | | |
| j-collab.js:3232 | `collabBoot` | setInterval | `setInterval(collabLiveTick, 2000)` | | |
| j3-collab-live.js:978 | `collabScheduleSyntheticReplay` | setTimeout | `setTimeout(applyFrame, offsetMs)` | | |
| i-init.js:9 | `startLoops` | setInterval | `setInterval(tick, 1000)` | | |
| i-init.js:10 | `startLoops` | setInterval | `setInterval(() => { if (document.hidden && (++probeTickCounter %` | | |

## 浏览器存储的键

键名和值的格式不能变（页面契约 C7）。「值的格式」从旧代码抄出。

| 存储 | 键 | 操作 | 位置 | 值的格式 | 接管的 store |
|---|---|---|---|---|---|
| localStorage | `aios_agent_token` | getItem、setItem | c0-servers.js:347 c0-servers.js:395 c0-servers.js:781 c0-servers.js:1142 等 8 处 | | |
| localStorage | `aios_agent_username` | setItem、getItem | c0-servers.js:1069 c1-core.js:449 c1-core.js:472 | | |
| localStorage | `aios_collab_status_view` | getItem、setItem | j-collab.js:1000 j-collab.js:1413 | | |
| localStorage | `aios_dash_active_server` | getItem、setItem | c0-servers.js:349 c0-servers.js:825 | | |
| localStorage | `aios_dash_cmp_server` | removeItem、setItem、getItem | c0-servers.js:766 c0-servers.js:1078 c1-core.js:386 g2-upgrade-cmp.js:264 等 5 处 | | |
| localStorage | `aios_dash_cur_sites` | getItem、setItem | c0-servers.js:328 c0-servers.js:344 | | |
| localStorage | `aios_dash_servers` | getItem、setItem | c0-servers.js:368 c0-servers.js:411 c0-servers.js:758 c0-servers.js:1064 等 5 处 | | |
| localStorage | `aios_dash_sidebar_collapsed` | setItem、getItem | c0-servers.js:495 i-init.js:161 | | |
| localStorage | `aios_dash_theme` | setItem | c1-core.js:412 | | |
| sessionStorage | `（计算得出）histKey()` | getItem、setItem | c2-status.js:80 c2-status.js:87 | | |
