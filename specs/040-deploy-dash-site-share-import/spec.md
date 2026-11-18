# Spec: 部署面板服务器站点配置分享链接与客户机快速导入同步 — V1

**Feature Directory**: `specs/040-deploy-dash-site-share-import/`  
**Created**: 2026-11-18  
**Status**: Approved（已按推荐方案确认，进入实施）  
**Input**: 用户需求：「现在我还需要加一个快速同步服务器的配置。比如我导入一个分享的链接，就可以快速导入客户机运行的这个面板程序，从而实现快速的站点添加。使用 `spec-driven-development` 技能。」

---

## 0. 现状核查与默认假设（Assumptions Surface First）

核查现有代码（`tools/deploy-dash/web/build/{b-body.html,c0-servers.js,f3-site.js,i-init.js}`、`tools/deploy-dash/deploy-agent/src/{server.rs,install.rs}` 及客户端存储 `tools/deploy-dash/deploy-dash/src/client_store.rs`），当前站点管理存在以下断点：
1. **缺少分享导出与批量导入链路**：`c0-servers.js` 的 `SERVERS_KEY`（`localStorage['aios_dash_servers']`）仅存 `{ base, token }`（连自定义站点别名/备注都未持久化），且 `consumeUrlHashToken` 仅处理单机当前源的 `#token=<tok>`，不支持导出或导入远端服务器配置分享链接。
2. **侧栏「添加站点」入口语义错位**：左侧栏底部 `添加站点…`（`b-body.html:61`）实际打开的是 15 个字段的重型 E3D 部署初始化向导 `openSiteModal()`，而真正用于「在客户机面板里把远端服务器加进站点列表」的轻量入口藏在顶栏下拉框最底部的 `+ 指定服务器 IP…`，且每次只能手敲 1 台 IP 和令牌。
3. **本机地址（`127.0.0.1`）直接分享易踩坑**：管理员在服务器本机打开 `http://127.0.0.1:8600` 生成分享链接时，若原样把 `127.0.0.1:8600` 导出给客户机，客户机导入后会连回客户机自己而非目标服务器。

### ASSUMPTIONS I'M MAKING（当前默认假设，如有出入请直接指正）
1. **主交付端为 Web 监控部署面板（`dashboard.html`）**：客户机运行 `deploy-dash-agent.exe`（默认监听 `http://127.0.0.1:8600`）并在浏览器中使用面板管理多台远端服务器站点；同时可在服务端 CLI（`show-token`）及可选的本机 `%LOCALAPPDATA%\AiosDeployDash\servers.toml` 做联动（见文末 Open Questions）。
2. **「同步服务器的配置以快速添加站点」指同步「远端站点连接配置清单」**：包含各站点的 `地址:端口（base）`、`显示名称/备注（name / note）`、`可选访问令牌（token）`，使新客户机导入一条分享链接即可把 1 台或多台服务器瞬间加入左侧「站点」列表并连通管理（而非覆盖客户机本地磁盘的 `stack.toml` E3D 工程目录）。
3. **分享载荷采用 URL Hash 自包含编码（零外网依赖、零服务端日志泄漏）**：分享链接使用 `#import=<base64url(JSON)>`（例如 `http://127.0.0.1:8600/#import=...`）及短口令 `aios-site://...`。浏览器不会把 `#` 后面的 Hash 发送给 HTTP 服务端，且前端读取后立即用 `history.replaceState` 从地址栏擦除，防止令牌留在历史记录或截图中。
4. **升级签名私钥（`upgradeKeys`）绝不进入分享链接**：分享链接最多可选携带 `agent.token`（Bearer 访问令牌，导出时有显式开关控制）；高权限的 64 位十六进制升级签名密钥坚持「仅内存输入、绝不随链接外发」。

---

## 1. Objective（目标与用户场景）

让运维或开发人员能够从任意已配好的部署面板（或刚部署好的目标服务器）**一键生成分享链接 / 分享口令**，发送给另一台客户机；客户机只需**点开链接**或在面板内**粘贴分享链接**，即可在预览连通性后将 1 台或多台服务器站点快速同步添加到客户机面板的「站点」列表中。

### User Story 1 — 一键生成单站点或全量站点分享链接（Priority: P1）
管理员在自己的面板上已添加好若干台服务器（或正在某台服务器面板上），点击「分享站点配置」，勾选要分享的站点及是否附带访问令牌，即可一键复制分享链接发给同事。
- **Acceptance 1.1**：支持勾选 1 台或全部站点生成单条分享链接（`http://127.0.0.1:8600/#import=<base64url>`）及纯口令串（`aios-site://<base64url>`）。
- **Acceptance 1.2**：当被分享站点是当前面板且浏览器地址为回环地址（`127.0.0.1` / `localhost` / `[::1]`）时，界面醒目提示并要求填入（或从 `/v1/info` 辅助带出）客户机可达的局域网/公网 IP，禁止静默导出 `127.0.0.1` 误导客户机。
- **Acceptance 1.3**：提供清晰的「包含访问令牌」开关（开启时附安全提示；关闭时仅导出地址、端口与站点别名，客户机导入后按需补填令牌或只读查看 `--no-auth` 站点）。

### User Story 2 — 客户机通过点击链接或粘贴口令快速导入添加站点（Priority: P1）
客户机运行着部署面板（如 `http://127.0.0.1:8600`）：
- **方式 A（直点链接）**：用户在客户机浏览器打开收到的 `http://127.0.0.1:8600/#import=...`（若客户机面板端口非 `8600`，也可直接粘贴到已打开的面板中）；
- **方式 B（面板内粘贴导入）**：用户在左侧「站点」栏点击「导入 / 连接站点」，粘贴分享链接、`aios-site://...` 口令、单机直连带参链接 `http://192.168.1.20:8600/#token=xxx` 或 `IP:端口` 文本。
- **Acceptance 2.1**：URL Hash 中的 `#import=...` 在页面初始化或 `hashchange` 时被立即消费并从地址栏无痕擦除（保留其他无关 Hash 参数），**不自动静默覆盖已有令牌**，而是弹出「导入服务器站点预览」确认框。
- **Acceptance 2.2**：导入预览框展示解析出的每台站点（名称、标准化 `origin`、是否自带令牌、与本地现有站点的关系：`新增` / `更新已有` / `完全一致`），并自动并发请求 `/v1/ping` + `/v1/info` 展示实时在线状态与远端站点名。
- **Acceptance 2.3**：点击「确认导入（N 台）」后，批量写入本地站点列表（支持持久化站点自定义别名 `alias` 与备注 `note`），刷新左侧栏与所有「目标服务器 / 对比服务器」下拉框；若仅导入 1 台（或载荷指定了默认激活站点），支持一键切换过去。

### User Story 3 — 左侧「站点」栏添加入口语义理顺（Priority: P2）
- **Acceptance 3.1**：左侧「站点」栏头部与底部操作精简直观：底部主按钮改为高频的「连接 / 导入站点…」（支持粘贴分享链接或填 IP 快速加远端服务器），顶栏保留「创建站点」（E3D 工程初始化向导），不再让想加远端站点的用户误入 15 项工程创建表单。

---

## 2. Tech Stack

- **Web 前端**：原生无框架 HTML5 + CSS Variables + ES2020 分片脚本（`tools/deploy-dash/web/build/*`，由 `build.js` 零依赖组装进 `tools/deploy-dash/deploy-agent/src/dashboard.html`）。
- **编码与校验**：UTF-8 `TextEncoder` / `TextDecoder` + URL-safe Base64（`base64url`，无 `+` `/` `=` 转义烦恼），严格经 `normalizeServerBase()` 与 `safeUrl()` 白名单协议校验（仅放行 `http:` / `https:`，拒绝 `javascript:` / `data:` / 反斜杠欺骗）。
- **服务端（按需最小改动）**：Rust 2024（`stable` 工具链），`deploy-agent`（可选在 `/v1/info` 补充本机非回环局域网网卡 IPv4 候选列表供分享当前回环站点时一键选用，并在 `show-token` CLI 同时打印一条 `aios-site://` / `#token=` 快速导入串）。

---

## 3. Commands

```powershell
# 1. 组装 Web 单文件面板并做逐字节一致性与顶层符号检查
node tools/deploy-dash/web/build/build.js --write
node tools/deploy-dash/web/build/build.js --check

# 2. 运行 Web 前端全量单元测试（纯 Node VM 沙箱）
node tools/deploy-dash/tests/web-unit.js

# 3. 编译无界面代理与客户端二进制（必须在仓库上级目录经构建锁以 stable 工具链执行）
$env:RUSTUP_TOOLCHAIN='stable'
pwsh -NoProfile -File output\ops\with-build-lock.ps1 -Who deploy-dash -WorkDir D:\work\plant-code\old `
  -Log D:\work\plant-code\old\gen-model\tools\deploy-dash\target\build-agent.log `
  -CargoArgs 'build,-p,deploy-agent,-p,deploy-dash,--offline,--release,--manifest-path,D:\work\plant-code\old\gen-model\tools\deploy-dash\Cargo.toml' `
  -Jobs 2 -StartCommitFreeGb 14

# 4. 运行 deploy-agent / deploy-dash Rust 单元测试（如有改动 Rust 代码时执行）
$env:RUSTUP_TOOLCHAIN='stable'
pwsh -NoProfile -File output\ops\with-build-lock.ps1 -Who deploy-dash -WorkDir D:\work\plant-code\old `
  -Log D:\work\plant-code\old\gen-model\tools\deploy-dash\target\test-agent.log `
  -CargoArgs 'test,-p,deploy-agent,-p,deploy-dash,--offline,--manifest-path,D:\work\plant-code\old\gen-model\tools\deploy-dash\Cargo.toml' `
  -Jobs 2 -StartCommitFreeGb 14
```

---

## 4. Project Structure

```text
specs/040-deploy-dash-site-share-import/
  ├── spec.md              → 本规范文档（Phase 1）
  └── tasks/
      ├── plan.md          → 技术实施计划（Phase 2，审批后生成）
      └── todo.md          → 可验证任务拆解清单（Phase 3，审批后生成）

tools/deploy-dash/
  ├── web/build/
  │   ├── a-head.html      → 分享/导入弹窗、站点预览行与安全提示条样式
  │   ├── b-body.html      → #i-share / #i-copy SVG 符号、侧栏分享/导入按钮、#site-share-modal 与增强版添加/导入弹窗
  │   ├── c0-servers.js    → 站点存储扩展（兼容 alias/note）、encodeSiteSharePayload / parseSiteShareInput / consumeUrlHashImport、导出与批量导入预览逻辑
  │   └── i-init.js        → 启动及 hashchange 时的 #import 消费挂载与站点行分享委托
  ├── deploy-agent/src/
  │   ├── dashboard.html   → build.js 生成的内嵌单页产物
  │   └── install.rs       → （可选）show-token 附带打印单站点快速导入串
  └── tests/
      └── web-unit.js      → 分享编解码、多格式链接解析、恶意 URL 拦截、地址栏脱敏擦除、去重合并单测
```

---

## 5. Code Style

遵循 `tools/deploy-dash/web/build/` 现有原生 ES2020 无框架约定：纯函数优先（便于 `tests/web-unit.js` 通过 `grab()` 抽入 `vm` 沙箱直测）、所有拼入 HTML 的外部字段一律经 `esc()` 转义、绝不在日志或 DOM 明文直接裸露完整令牌：

```js
// 示例：安全解析多种格式的分享链接 / 口令 / 单机带参 URL
function parseSiteShareInput(raw) {
  const text = String(raw || '').trim();
  if (!text) return { ok: false, error: '请先粘贴分享链接或站点配置串' };
  let b64 = '';
  if (/^aios-site:\/\//i.test(text)) {
    b64 = text.replace(/^aios-site:\/\/(?:import\/?)?/i, '').trim();
  } else if (text.includes('#')) {
    const hashStr = text.slice(text.indexOf('#') + 1);
    const hp = new URLSearchParams(hashStr);
    if (hp.get('import')) {
      b64 = hp.get('import').trim();
    } else if (hp.get('token')) {
      const originPart = text.slice(0, text.indexOf('#'));
      const base = normalizeServerBase(originPart);
      if (!base) return { ok: false, error: '分享链接中的服务器地址格式无效' };
      return { ok: true, sites: [{ base, name: '', note: '', token: hp.get('token').trim() }], active: base };
    }
  }
  // ... base64url UTF-8 解码、schema=1 校验、每项经 normalizeServerBase 过滤与去重 ...
}
```

---

## 6. Testing Strategy

- **纯函数与安全边界单测（`tools/deploy-dash/tests/web-unit.js`）**：
  1. 单站点与多站点（含中文别名、特殊字符令牌）`encodeSiteSharePayload` ↔ `parseSiteShareInput` 往返无损测试；
  2. 多输入格式兼容测试：`http://127.0.0.1:8600/#import=...`、`aios-site://...`、`http://192.168.1.20:8600/#token=abc`、纯 JSON、超大/损坏载荷报错提示；
  3. 安全防护测试：拒绝 `javascript:`、`data:`、`//evil`、非 `http(s)` 地址；验证 `consumeUrlHashImport` 立即通过 `history.replaceState` 抹除 `#import=` 且保留其余 hash 片段；验证掩码展示绝不渲染明文 token；
  4. 合并策略测试：新增站点、更新同 `base` 站点的令牌/别名（当导入项不含 token 时不冲掉本地已存的有效 token！）、过滤掉与当前面板 `location.origin` 相同的自身条目（或仅更新当前面板令牌）。
- **组装静态检查（`build.js --check`）**：校验 HTML ID 唯一性、内联事件绑定函数存在性与顶层符号无冲突。

---

## 7. Boundaries

- **Always（必须遵守）**：
  - 修改 `tools/deploy-dash` 前核对工作区未提交改动（保留 Spec 039 及 `c3-actions.js` / `upgrade_http.rs` 现有修改）；
  - 任何从分享链接解析出的 `base` 必须通过 `normalizeServerBase()` 校验（仅允许 `http:` / `https:` 规范化 `origin`），`name` / `note` 限制长度（如 ≤ 64 / 120 字符）并经 `esc()` 转义后渲染；
  - `#import=...` 参数一旦读取必须立即从 `location.hash` 移除；导入前必须经过用户弹窗确认（防 CSRF / 诱导链接静默篡改站点列表）；
  - 当导入项未携带 `token` 而客户机本地已存有该 `base` 的 `token` 时，默认保留本地已有 `token` 不清空。
- **Ask first（需先向您确认）**：
  - 是否需要同时打通本机 `%LOCALAPPDATA%\AiosDeployDash\servers.toml`（供 `deploy-dash.exe` 桌面 GUI / CLI `upgrade --all` 共享同一份站点列表）；
  - 分享时「包含访问令牌」复选框的默认勾选状态。
- **Never（严禁触碰）**：
  - 严禁把 64 位升级签名密钥（`upgradeKeys`）或数据库密码打入分享链接；
  - 严禁通过第三方外网短链服务中转分享数据（全程纯离线内网可用）；
  - 严禁在热更新运行中的 `deploy-dash-agent.exe` 时中断当前 4 个业务服务进程。

---

## 8. Success Criteria

- **SC-001（一键跨机同步）**：在已配好 3 台远端服务器的面板中生成 1 条分享链接，在全新的客户机面板（点击链接或粘贴链接）中 **≤ 2 次点击**即可完成全部 3 台站点的导入、连通性校验与侧栏上线。
- **SC-002（零明文残留）**：点击 `http://127.0.0.1:8600/#import=...` 打开面板后，浏览器地址栏在首屏渲染完成前已擦除 `#import=...`，界面预览对令牌统一脱敏显示（如 `已携带令牌（••••7f2a）`）。
- **SC-003（防呆与无损合并）**：在 `127.0.0.1` 面板分享「当前站点」时能拦截回环地址并引导填写局域网 IP；重复导入同一链接不会产生重复站点条目，不含令牌的分享链接不会覆盖客户机已保存的令牌。
- **SC-004（质量门禁）**：`build.js --write` & `--check` 零报错，`node tools/deploy-dash/tests/web-unit.js` 全量单测 100% 通过。

---

## 9. Out of Scope (Deferred — V2 Backlog)

- **中心化云端账号同步**：不引入外部配置中心服务器或账号登录体系（保持纯离线局域网架构，V1 通过分享链接/口令点对点同步）。
- **二维码扫码导入**：部署面板主要在桌面 PC/服务器浏览器间通过即时通讯工具传递链接，二维码生成暂缓至后续有移动端查看需求时再加。
- **远端服务器 `stack.toml` E3D 工程参数跨服克隆**：`创建站点` 向导已有 `连接并读取`（`connectSiteTarget`）能力，本规范聚焦「客户机面板快速同步与添加监控站点连接」，不改写目标服务器上的 E3D 工程配置。

---

## 10. Resolved Decisions（已拍板决议）

1. **客户机面板同步范围**：采用 **方案 A（Web 监控面板自包含闭环 + 后端 `/v1/info` 补充 `lan_ips` 局域网 IPv4 候选列表）**。日常管理与升级统一在 Web 面板完成，无需跨进程改动本地 TOML；后端补充 `lan_ips` 让管理员在 `127.0.0.1:8600` 点分享时可直接点选真实局域网 IP。
2. **「包含访问令牌」默认状态**：分享弹窗中**默认勾选「包含访问令牌」**并展示橙色安全提示条（内网协作开箱即用，可随时取消勾选切为纯地址分享；64 位升级签名私钥永不导出）。
3. **分享输出双格式**：同时提供一键复制 **「客户机导入链接（默认 `http://127.0.0.1:8600/#import=…`，可改客户机入口地址）」** 与 **「通用分享口令（`aios-site://…`）」**；导入端同时兼容 `#import=`、`aios-site://`、单机 `#token=` 链接、JSON 与多行 `IP:端口`。
