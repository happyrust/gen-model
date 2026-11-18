# Task Breakdown: 部署面板服务器站点配置分享链接与客户机快速导入同步（Spec 040）

**Spec**: `specs/040-deploy-dash-site-share-import/spec.md`  
**Plan**: `specs/040-deploy-dash-site-share-import/tasks/plan.md`

---

## Tasks

- [x] **T001 — 后端 `/v1/info` 补充本机非回环局域网 IPv4 候选列表（`lan_ips`）**
  - **Acceptance**: `AgentInfo` 新增可选字段 `lan_ips: Vec<String>`（空时省略序列化保持向后兼容），`h_info` 自动返回去重后的本机非回环局域网 IPv4 地址。
  - **Verify**: `cargo test`（经 `with-build-lock.ps1`）及热更后 `GET http://127.0.0.1:8600/v1/info` 验证 `lan_ips` 非空且不含 `127.*`。
  - **Files**: `tools/deploy-dash/deploy-dash-proto/src/misc.rs`, `tools/deploy-dash/deploy-agent/src/server.rs`

- [x] **T002 — 站点别名持久化与分享编解码/多格式解析/无损合并纯函数**
  - **Acceptance**: `loadSavedServers` / `saveServerEntry` 兼容持久化 `{ base, token, name, note }`；实现 `isLoopbackHost`、`utf8ToBase64Url`、`base64UrlToUtf8`、`maskTokenPreview`、`encodeSiteSharePayload`、`parseSiteShareInput`（支持 `#import=`、`aios-site://`、单机 `#token=`、JSON、多行 `IP:端口`）、`planSiteShareMerge`、`consumeUrlHashImport`（立即擦除地址栏 `#import` 且保留其余 hash 参数）。
  - **Verify**: `node tools/deploy-dash/tests/web-unit.js` 纯函数断言全过。
  - **Files**: `tools/deploy-dash/web/build/c0-servers.js`

- [x] **T003 — 分享导出弹窗、导入预览弹窗与左侧「站点」栏快捷入口实现**
  - **Acceptance**:
    1. 左侧栏头部提供「分享/导出站点」按钮、每个站点行悬停提供「分享此站点」图标按钮、左侧栏底部主按钮调整为「连接 / 导入站点…」；
    2. `#server-modal` 增加可选「备注名称」输入框与「粘贴分享链接快速导入…」一键切换；
    3. `#site-share-modal` 支持多选站点、回环地址防呆与 `lan_ips` 芯片点选、默认勾选含访问令牌及安全提示、一键复制客户机链接与 `aios-site://` 口令；
    4. `#site-import-modal` 支持粘贴实时解析與 URL `#import=` 自动唤醒、并发 `/v1/ping`+`/v1/info` 连通性探测、令牌掩码预览与勾选确认导入。
  - **Verify**: `node tools/deploy-dash/web/build/build.js --write` & `--check` 零报错。
  - **Files**: `tools/deploy-dash/web/build/b-body.html`, `tools/deploy-dash/web/build/a2-extra.css`, `tools/deploy-dash/web/build/c0-servers.js`, `tools/deploy-dash/web/build/i-init.js`

- [x] **T004 — 补齐前端/后端单测并编译热更新 `127.0.0.1:8600` 面板**
  - **Acceptance**: `web-unit.js` 覆盖编解码往返、5 种输入格式、恶意协议拒绝、地址栏擦除、无令牌不冲掉本地原令牌、回环识别等全部用例；Release 二进制无损热替换 `127.0.0.1:8600` 且 4 个业务服务零中断。
  - **Verify**: `node tools/deploy-dash/tests/web-unit.js` 全量通过；`/v1/info` 与首页 HTML 校验通过；`/v1/status` 4 个业务服务 PID 不变。
  - **Files**: `tools/deploy-dash/tests/web-unit.js`, `tools/deploy-dash/deploy-agent/src/dashboard.html`, `specs/040-deploy-dash-site-share-import/tasks/todo.md`

- [x] **T005 — 浏览器实机验收 + 服务端 CLI `share-link` 与客户端 `import-sites / export-sites`（`servers.toml` DPAPI）双端全打通**
  - **Acceptance**: 浏览器实测 `#site-share-modal` 与 `#site-import-modal` 零控制台报错、预览解析与令牌掩码准确；`deploy-dash-agent share-link` 支持无浏览器终端一键生成同构分享链接；`deploy-dash import-sites / export-sites` 支持将分享链接同步进 `%LOCALAPPDATA%\AiosDeployDash\servers.toml`（Windows DPAPI 加密令牌，无令牌不冲掉本地原令牌）。
  - **Verify**: `share_bundle_codec` 与 `import_and_export_sites_roundtrip_via_client_store` Rust 单测通过；Release 二进制热更至 `127.0.0.1:8600`（`PID 14208`）实机 CLI 与状态校验通过。
  - **Files**: `tools/deploy-dash/deploy-agent/src/install.rs`, `tools/deploy-dash/deploy-dash/src/headless_agent.rs`, `tools/deploy-dash/deploy-dash/src/main.rs`
