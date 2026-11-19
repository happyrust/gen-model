# Task Breakdown: deploy-dash 一台机器多个站点（Spec 042）

**Spec**: `specs/042-deploy-dash-multi-site/spec.md`  
**Plan**: `specs/042-deploy-dash-multi-site/tasks/plan.md`  
**Status**: 阶段 A 进行中（2026-11-19 开始）

## 怎么读

- 任务号按依赖顺序排。一个任务一组提交。
- 阶段 A、B、C 写到可以直接动手的粒度。阶段 D、E 是任务级，开工前按当时的代码再细化一次（另一条线还在改这块）。
- 下面用的简称，命令原文在规范第 8 节：
  - **拼装**：`node tools/deploy-dash/web/build/build.js --write`，再 `--check`
  - **网页单测**：`node tools/deploy-dash/tests/web-unit.js`
  - **接口检查**：`tools/deploy-dash/tests/webcheck.ps1`（对模拟代理）
  - **走查**：`node tools/deploy-dash/tests/web-walk.js` 加场景文件
  - **Rust 测试**：只经 `output\ops\with-build-lock.ps1` 跑
- 路径省略了前缀 `tools/deploy-dash/` 的，都在这个目录下。

---

## 阶段 A — C0 过渡护栏（只改网页片段，Rust 源码不动）

要求见规范附录 B。

- [ ] **T001 — 闸门纯函数和单测**
  - **Acceptance**: `siteCreateGate(st)`：未配置（`stack.first_run === true`）放行；已配置拦下，并带出现有站点的名字；没有 `stack`、`first_run` 缺失或不是布尔值，按「没能确认」拦下。
  - **Verify**: 网页单测新增用例全过。
  - **Files**: `web/build/f3-site.js`、`tests/web-unit.js`

- [ ] **T002 — 向导按闸门分流，提交这一刻再判一次**
  - **Acceptance**:
    - 目标已配置或没能确认时，停止、写服务端口、写工程参数、启动这四类写请求都是 0 次。
    - 判定用的是提交这一刻、从实际要写入的那台服务器刚取到的状态，不是面板缓存的状态。
    - 对已配置的服务器点「连接并读取」，不把它的配置填进表单，主按钮不可用，直到换了目标。
    - 当前服务器已配置时，顶栏入口不再打开一张预填好、可以直接提交的表单：按钮照常可点，打开后是说明（规范 B-1.4）。
    - 说明里写明是哪台服务器、现有站点叫什么，给出去处：「去设置」（目标就是当前服务器时）和「连接 / 导入站点…」。顶栏按钮的提示去掉「或连到另一台服务器」。不写「一台服务器只能有一个站点」，因为多站点要做；写「在这台机器上新建第二个站点的功能还没上线」。文案先按规范附录 B 的建议稿做，汇报时列出，可以改。
  - **Verify**: 网页单测（用假的 `api` 记下每个请求）；拼装。
  - **Files**: `web/build/f3-site.js`、`web/build/b-body.html`、`tests/web-unit.js`

- [ ] **T003 — 首次配置照常，去掉破坏性的默认值**
  - **Acceptance**:
    - 未配置的服务器走向导，写请求的顺序和现在一致。
    - 写服务端口的请求不再带 `reset_work: true`，「重建底层 DbOption.toml」勾选框拿掉。同一个请求里的 `room_enabled`（房间开关，另一条线 2026-11-19 加的）要保留。
    - 首次配置写到一半失败后，在同一次打开的向导里对同一台服务器再提交，可以继续；关掉再打开则按已配置处理。
  - **Verify**: 网页单测；在 `web/build/` 里搜不到会发出 `reset_work: true` 的代码。
  - **Files**: `web/build/f3-site.js`、`web/build/b-body.html`、`tests/web-unit.js`

- [ ] **T004 — 走查场景改写，重新生成页面**
  - **Acceptance**: `tests/walk.json` 里「点顶栏按钮打开五项表单」那一步（58–63 行）改成断言新行为；新增一步「已配置的服务器上，向导不发写请求」；生成的页面和片段一致。
  - **Verify**: 拼装；走查全过。
  - **Files**: `tests/walk.json`、`deploy-agent/src/dashboard.html`（由拼装脚本生成，不手改）

- [ ] **T005 — 确认：过渡期间不补「站点名称」的修改入口**（只要一个决定，默认没有代码）
  - **为什么**: 现在改站点名称只能走向导（规范附录 A 第 12 条），T002 之后这条路没了。按规范 Q5 的默认做法，这个栏目到 C3 本来就要去掉（站点的名字就是工程名），所以默认不补。
  - **要是不同意**: 在「设置」页补一个「站点名称」输入框。设置页能改站点名称，走现有的带确认框的保存；名称里有引号或控制字符时，沿用现有校验报错。
  - **Verify**: 网页单测；走查。
  - **Files**: `web/build/f2-config.js`、`web/build/b-body.html`、`tests/web-unit.js`

**检查点 A**: 拼装、网页单测、走查全过；对已配置的服务器，向导发出的写请求 0 次。可以单独发布（页面编在代理程序里，要重新编译代理才带得上）。

---

## 阶段 B — 准备性重构（不带任何新行为）

- [ ] **T006 — 把「按根目录推路径」抽出来**
  - **Acceptance**: 一个站点自己的路径（`stack.toml`、任务目录、入口日志目录等）由一组只吃根目录的函数给出；`AgentConfig` 上现有的方法改成调用它们，返回值不变；代理自己的路径（令牌、审计、`agent.toml`、升级目录）不动。
  - **Verify**: Rust 测试不改全过。
  - **Files**: `deploy-agent/src/config.rs`、`deploy-agent/src/server.rs`（`server.rs:675` 那一处是直接拼的路径）

- [ ] **T007 — `Shared` 拆出 `Site`，仍然只有默认站点**
  - **Acceptance**:
    - 13 个按站点的字段挪进 `Site`（计划 2.2 的表），`Shared` 持有默认站点。
    - 事件泵、任务执行、日志和通知的写入都经过 `Site`。
    - `start_agent(config, backend)` 签名不变。
    - 所有接口的返回逐项不变。
  - **Verify**: 现有 Rust 测试（`deploy-agent/tests/http_api.rs`、`upgrade_api.rs` 和各模块内的单元测试）、接口检查、走查**一行不改**全过。
  - **Files**: `deploy-agent/src/server.rs`、`jobs.rs`、`state.rs`、`upgrade_run.rs`、`upgrade_http.rs`

**检查点 B**: 现有全部测试不改全过。这一组提交里没有新接口，没有新文件格式。

---

## 阶段 C — C1 站点登记表和只读清单

- [ ] **T008 — `sites.rs`：名字、文件夹名、登记表、占用表**
  - **Acceptance**: 计划 2.1 的规则都实现成不碰网络的函数：
    - 名字比较不分大小写；
    - 文件夹名规则和路径长度；
    - 登记表读写：先写临时文件再替换；读不懂时报错，不当成空表（否则下一次写入会把已有登记冲掉）；
    - 占用表：端口、工程名、工程代号的冲突，建议一组空闲端口。
  - **Verify**: 单元测试，每条规则一组用例；登记表读写往返；读不懂的登记表不会被覆盖。
  - **Files**: `deploy-agent/src/sites.rs`（新）、`deploy-agent/src/lib.rs`

- [ ] **T009 — 协议：站点清单的类型、路径、能力名**（名字按计划 2.3 的提议，动手时在汇报里再列一次）
  - **Acceptance**: 新类型（站点摘要、站点清单）、路径常量、能力名；新字段都有缺省，老客户端读新代理、新客户端读老代理都不出错；协议文档加一节。
  - **Verify**: 协议单元测试（序列化往返，缺字段时取缺省）。
  - **Files**: `deploy-dash-proto/src/lib.rs`、`deploy-dash-proto/src/misc.rs`、`deploy-dash-proto/PROTOCOL.md`

- [ ] **T010 — 路由认站点前缀；`GET /v1/sites`**
  - **Acceptance**:
    - `/v1/sites/<默认站点的名字>/<原有路径>` 和不带前缀的写法结果相同。
    - 名字不存在回 404。
    - 名字里有中文、空格时认得出（先切分，再百分号解码）。
    - `GET /v1/sites` 列出默认站点一条；未配置时名字为空、状态是「未配置」。
    - 能力清单这时还不报多站点（还不能新建）。
  - **Verify**: 新增集成测试；现有接口检查不改全过。
  - **Files**: `deploy-agent/src/server.rs`、`deploy-agent/tests/`（新增一个测试文件）

**检查点 C**: 新增测试过，老路径回归过。到这里使用的人看不到任何变化。

---

## 阶段 D — C2 新建站点，每个站点独立运行（任务级）

- [ ] **T011 — 后端工厂**
  - **Acceptance**: 新增一个带工厂的启动入口；两个程序传「给一个根目录，造一个真实后端」的工厂，模拟入口传模拟工厂；没有工厂的代理不报多站点能力。
  - **Verify**: Rust 测试；模拟代理照常起得来。
  - **Files**: `deploy-agent/src/lib.rs`、`server.rs`、`mock.rs`、`bin/deploy-agent-dev.rs`；`deploy-dash/src/headless_agent.rs`、`main.rs`、`agent_adapter.rs`

- [ ] **T012 — 启动时按登记表建站点**
  - **Acceptance**: 登记了但文件夹不在的，列为「目录丢失」，不建后端，也不删登记；各站点的状态、日志、任务互不串。
  - **Verify**: 集成测试（临时目录里放两个模拟站点）。
  - **Files**: `deploy-agent/src/server.rs`、`sites.rs`

- [ ] **T013 — 新建站点这个任务**（计划 2.4）
  - **Acceptance**: 校验、建文件夹和标记、按清单拷贝、生成配置、登记、起后端，按这个顺序；失败或取消只删带标记的那个文件夹；新建任务记在默认站点的任务表里，用现有的任务接口看进度和取消；`POST /v1/sites` 和 `GET /v1/sites/new-defaults` 可用；能力清单开始报多站点。
  - **Verify**:
    - 单元测试「新建只写新文件夹和登记表」：临时目录里先有 A，再建 B，A 下面所有文件的哈希不变。
    - 重名、撞端口、路径过长、磁盘不够、没有 `release.json`、正在升级，这六种都被拒绝，拒绝后磁盘上没有新增或改动。
    - 拷到一半失败，清理后只少了本次新建的文件夹。
  - **Files**: `deploy-agent/src/sites.rs`、`server.rs`、`jobs.rs`、`stackcfg.rs`；`deploy-dash-proto/src/`

- [ ] **T014 — 跨站点校验**
  - **Acceptance**: 写服务端口、写工程配置时对照占用表，撞了别的站点的端口、工程名、工程代号就拒绝；已配置站点的工程名不能经接口改掉。
  - **Verify**: 集成测试。
  - **Files**: `deploy-agent/src/server.rs`、`stackcfg.rs`、`sites.rs`

- [ ] **T015 — 模拟环境支持多站点**
  - **Acceptance**: 模拟根带一份 `release.json` 和缺省配置；接口检查加多站点的几条。
  - **Verify**: 接口检查全过。
  - **Files**: `tests/mock-root.ps1`、`tests/webcheck.ps1`

**检查点 D**: 模拟环境里能建出第二个站点并独立启停，第一个站点的文件一个没变。

---

## 阶段 E — C3 网页（任务级）

- [ ] **T016 — `sitePath()` 和 `api()` 的站点维度**
  - **Acceptance**: 发往当前服务器的请求按当前站点改写路径；发往别的服务器的调用不自动改写；站点为空时路径原样。
  - **Verify**: 网页单测。
  - **Files**: `web/build/c1-core.js`、`tests/web-unit.js`

- [ ] **T017 — 当前站点和侧栏清单**
  - **Acceptance**: 每台服务器记住自己的当前站点；切换站点后各页重新取数；服务器没有多站点能力时不显示这一层，和今天一样。
  - **Verify**: 网页单测；走查。
  - **Files**: `web/build/c0-servers.js`、`c2-status.js`、`b-body.html`、`a2-extra.css`

- [ ] **T018 — 向导改成新建**
  - **Acceptance**: 默认值不来自任何已有站点；带上房间开关这一项；提交前指出冲突；能看任务进度、能取消；成功后切到新站点，并列出要放行的端口；目标没有多站点能力时走 T001 的闸门。
  - **Verify**: 网页单测；走查。
  - **Files**: `web/build/f3-site.js`、`b-body.html`

- [ ] **T019 — 设置页**
  - **Acceptance**: 已配置站点的工程名只读；保存时显示后端返回的冲突。
  - **Verify**: 网页单测。
  - **Files**: `web/build/f2-config.js`

- [ ] **T020 — 逐个片段过一遍带 `/v1/` 的行（落位时是 80 行，开工时重数）**
  - **Acceptance**: 都经过 `api()`，站点语义对；升级相关的页面固定指向默认站点，并在页面上标明。
  - **Verify**: 拼装；走查。
  - **Files**: `web/build/` 下各片段

- [ ] **T021 — 走查场景**
  - **Acceptance**: 建第二个站点、切换、切回后设置没变；只有一个站点时，操作步骤和显示与改动前一样。
  - **Verify**: 走查全过。
  - **Files**: `tests/walk.json`、`tests/walk2.json`、`deploy-agent/src/dashboard.html`（生成）

**检查点 E**: 拼装、网页单测、走查全过；单站点前后对比无差别。

---

## 阶段 F — 真机验收和文档

- [ ] **T022 — 沙盒安装上的真机验收**
  - **Acceptance**: 规范的 SC-1（不覆盖）、SC-3（同时运行）、SC-8（重启后认得回来）在真机上通过；其余五条逐条打勾并附证据。
  - **Files**: 无代码改动；记录放在规范目录下

- [ ] **T023 — 文档**
  - **Acceptance**: 安装文档写上多站点、要放行的端口、磁盘和内存估算；协议文档定稿。
  - **Files**: `scripts/stack/package/INSTALL.zh.md`、`tools/deploy-dash/docs/INSTALL-remote.zh.md`、`deploy-dash-proto/PROTOCOL.md`

---

## 依赖关系

```text
A:  T001 → T002 → T003 → T004        （T005 只是一个决定）
B:  T006 → T007
C:  T008 ┐
    T009 ┴→ T010
D:  T011 → T012 → T013 → T014, T015
E:  T016 → T017 → T018 → T019, T020 → T021
F:  T022 → T023

B → C → D → E → F
```

阶段 A 和阶段 B 互不依赖：A 只动网页，B 只动 Rust，可以同时做。

## 没排进来的

删除站点（C4）、资源护栏（C5）、多站点下的升级（C6）、分享导入和桌面端等周边（C7）。方向见计划第 6 节，各自开工前单独写任务。
