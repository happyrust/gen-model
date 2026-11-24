# Implementation Plan: 部署面板服务器站点配置分享链接与客户机快速导入同步（Spec 040）

**Spec**: `specs/040-deploy-dash-site-share-import/spec.md`

---

## 1. 组件边界与依赖关系（Components & Dependencies）

1. **协议与代理层（`deploy-dash-proto` + `deploy-agent`）**：
   - 在 `AgentInfo`（`misc.rs`）新增向后兼容字段 `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub lan_ips: Vec<String>`；
   - 在 `server.rs` 新增无外发流量的本机非回环 IPv4 探测函数 `detect_local_lan_ipv4s(listen: SocketAddr) -> Vec<String>`（结合监听地址、UDP 路由表首选出站网卡与主机名解析去重），由 `/v1/info` 返回给前端。
2. **站点存储与编解码纯函数层（`tools/deploy-dash/web/build/c0-servers.js`）**：
   - 扩展 `loadSavedServers` / `saveServerEntry` 兼容持久化 `{ base, token, name, note }`，不破坏旧版仅含 `{ base, token }` 的 `localStorage` 数据；
   - 新增零 DOM 依赖纯函数：`isLoopbackHost`、`utf8ToBase64Url`、`base64UrlToUtf8`、`maskTokenPreview`、`encodeSiteSharePayload`、`parseSiteShareInput`（兼容 `#import=`、`aios-site://`、单机 `#token=`、JSON、多行 `IP:端口`）、`planSiteShareMerge`、`consumeUrlHashImport`。
3. **UI 与事件委托层（`b-body.html` + `a2-extra.css` + `c0-servers.js` + `i-init.js`）**：
   - 新增 `#i-share`、`#i-copy` SVG 符号；
   - 左侧「站点」栏：头部增加分享按钮、每行增加单站点快速分享按钮、底部按钮改为高频的「连接 / 导入站点…」（打开导入弹窗或单机连接弹窗）；`#server-modal` 补充可选「备注名称」与「粘贴分享链接导入…」切换入口；
   - 新增 `#site-share-modal`（多选站点、回环地址防呆 + `lan_ips` 快捷候选芯片 + `127.0.0.1` 代理监听提醒、默认勾选含访问令牌及安全警告、一键复制客户机链接与 `aios-site://` 口令）；
   - 新增 `#site-import-modal`（粘贴自动解析、勾选预览、脱敏令牌标签、并发 `/v1/ping`+`/v1/info` 在线探测、无损合并导入与可选自动切换）；
   - `i-init.js` 在首屏启动与 `hashchange` 时调用 `checkPendingHashImport()`，第一时间擦除地址栏 `#import=` 并弹出确认预览。
4. **测试与交付验证层（`tests/web-unit.js` + `build.js` + Release 热更）**：
   - 覆盖编解码往返、5 种输入格式、恶意 URL 拦截、地址栏脱敏、无损合并与回环识别单测；
   - 重编 `deploy-agent` / `deploy-dash` 并通过独立进程脚本无损热替换 `127.0.0.1:8600`。

---

## 2. 实施顺序与校验检查点（Order & Checkpoints）

1. **Step 1（协议与后端）** → `misc.rs` + `server.rs`（完成后由后续统一带锁编译验证）；
2. **Step 2（核心纯函数与存储）** → `c0-servers.js` 数据层与分享/导入控制器；
3. **Step 3（HTML / CSS / 初始化挂载）** → `b-body.html` + `a2-extra.css` + `i-init.js`；
4. **Checkpoint A（前端组装与单测）** → `node tools/deploy-dash/web/build/build.js --write` & `--check` + `node tools/deploy-dash/tests/web-unit.js` 100% 通过；
5. **Checkpoint B（Rust 编译、单测与热更新）** → 经 `output\ops\with-build-lock.ps1` 编译并运行测试，无损热更 `127.0.0.1:8600`，实测 `/v1/info` 的 `lan_ips` 与首页新功能生效且 4 个业务服务 PID 不变。

---

## 3. 风险与缓解策略（Risks & Mitigations）

- **风险 1：服务器代理仅监听 `127.0.0.1:8600` 时分享出去客户机连不上**  
  *缓解*：`#site-share-modal` 检查 `agentInfo.listen` 是否以 `127.` 开头，若是则在回环 IP 替换框旁明确提示管理员需将服务器代理监听改为 `0.0.0.0:8600`（并开放防火墙 8600 端口）客户机才能跨机访问。
- **风险 2：分享链接不含令牌时导入冲掉客户机已保存的有效令牌**  
  *缓解*：`planSiteShareMerge` 严格规定当 `incoming.token === ''` 且本地已有 `existing.token` 时保留原令牌，并在预览列表标注 `保留本地原令牌`。
- **风险 3：Windows PowerShell 热更代理时子进程继承句柄卡住 `exec`**  
  *缓解*：复用 `tools/deploy-dash/target/test-run/` 下的独立重拉脚本模式重定向日志并脱离管道，确保命令毫秒级返回且零中断 4 个业务服务。
