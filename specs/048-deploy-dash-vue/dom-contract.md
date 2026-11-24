# 页面契约台账（Spec 048）

由 `web-vue/scripts/inventory.mjs --write` 生成骨架，之后手工维护。重新生成会覆盖手工填的内容，所以默认不覆盖已有文件。

走查场景（4 份，238 步）依赖的页面元素和全局名。规则见 plan.md §3.6 的 C1–C9。机器可读的名单在 `web-vue/scripts/dom-contract.json`，由 `verify-dom-contract.mjs` 校验。

## 元素 id（92 个）

| id | 里程碑 | 所在组件 |
|---|---|---|
| `btn-create-site` | M4 | |
| `btn-open-upgrade` | M2 | |
| `btn-pkg-compare` | M2 | |
| `btn-refresh-versions` | M2 | |
| `btn-site-done` | M4 | |
| `btn-theme` | M1 | |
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
| `cmp-server-select` | M2 | |
| `confirm-body` | M1 | |
| `confirm-modal` | M1 | |
| `confirm-ok` | M1 | |
| `confirm-title` | M1 | |
| `conn-text` | M1 | |
| `fleet-rows` | M1 | |
| `hero-count` | M2 | |
| `hero-fix-btn` | M2 | |
| `hero-title` | M2 | |
| `link-api` | M2 | |
| `link-be` | M2 | |
| `login-password` | M1 | |
| `pop` | M1 | |
| `preset-local` | M4 | |
| `rooms-body` | M3 | |
| `rooms-notes` | M3 | |
| `rooms-summary` | M3 | |
| `services-card` | M2 | |
| `services-tbody` | M2 | |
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
| `site-select-wrap` | M1 | |
| `site-target-host` | M4 | |
| `svc-upgrade-modal` | M4 | |
| `target-site-select` | M1 | |
| `tip` | M1 | |
| `toasts` | M1 | |
| `token-err` | M1 | |
| `token-modal` | M1 | |
| `token-modal-title` | M1 | |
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
| `view-config` | M1 | |
| `view-jobs` | M1 | |
| `view-overview` | M1 | |
| `view-rooms` | M1 | |
| `wd-desc` | M2 | |
| `wd-switch` | M2 | |
| `wd-toggle` | M2 | |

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
| `getActiveToken` | 函数（c0-servers.js） | 29 | |
| `curSite` | let 变量（c0-servers.js） | 8 | |
| `api` | 函数（c1-core.js） | 4 | |
| `Tip` | const 变量（c1-core.js） | 3 | |
| `siteRows` | let 变量（c0-servers.js） | 3 | |
| `loadAgentInfo` | 函数（c2-status.js） | 2 | |
| `agentInfo` | let 变量（c1-core.js） | 2 | |
| `siteMode` | let 变量（f3-site.js） | 2 | |
| `switchView` | 函数（c3-actions.js） | 2 | |
| `curView` | let 变量（c1-core.js） | 2 | |
| `isLocalServiceRunning` | 函数（f2-config.js） | 1 | |
| `createAndStartSite` | 函数（f3-site.js） | 1 | |

## 豁免表

旧页面有、新页面决定不保留的 id，在这里登记原因（契约 C1）。

| id | 原因 | 登记于 |
|---|---|---|
