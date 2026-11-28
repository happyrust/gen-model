# 异地协同页走查 2026-11-24

范围：本 worktree 的 `deploy-agent-dev.exe --mock`，两套临时安装根，浏览器走「异地协同」页。没有改源码，没有跑 `cargo`。口令、令牌、共享密钥不写在这里。

## 怎么起的两台

开发入口没有主机名或工程代号参数。`--fixture running_healthy` 时，默认站点的工程名是 `AvevaMarineSample`，工程代号是夹具里的 `1516`（`deploy-agent/src/mock.rs` 的 `set_running_for`）。两台各自 `--listen`，就是两台主机；代号相同，列表会归成一行。

`broker.installed` 只看安装根里有没有 `bin\mosquitto\mosquitto.exe`。第一台从本机 Mosquitto 2.1.2 抄了程序和它要的 dll，第二台不放，所以向导里第二台显示「没装中继程序」且不能选。

面板页是代理进程里嵌的 `dashboard.html`。这份可执行文件晚于当前 `dashboard.html`，打开后的页面里有「异地协同」和 `collabEntryVisible`。没有另跑拼装脚本（`--check` 仍会把组装结果写到 `target\web`，超出这次允许写入的目录）。

本机 1883 上已有一个不属于这次的 mosquitto，没有动它。

## 走通的步骤

| 步骤 | 结果 |
|---|---|
| 打开 `127.0.0.1:18871`，用令牌连接 | 顶栏出现「异地协同」 |
| 把 `127.0.0.1:18872` 加进服务器列表，备注 `host-b` | 左侧同时有 `plant-stack` 与 `host-b` |
| 工程列表 | 代号 `1516` 归成一行，2 个站点，状态「还没有组」 |
| 组网 → 勾两个成员 | 两台都是「后端在跑」，可以勾 |
| 中继 | 选中第一台；第二台因没装程序不可选。组标识缺省 `1516`，端口改为 `18873` |
| 库号：两台都勾 7997 再下一步 | 校验拦住：「自有库重叠：7997」 |
| 改成第一台 7997、第二台 8000 | 校验通过。location 分别是 `plant-stack-AvevaMarineSample`、`host-b-AvevaMarineSample` |
| 生成密钥并预检（第一次） | 两个成员通过。中继没过：把已保存端口 1883 上的进程当成占用。见下面第 1 条 |
| 只在临时安装根把已保存的中继端口改成 `18873` 后再预检 | 中继与两个成员都通过。这是为了继续走后面的步骤，没有改源码 |
| 先停掉第二台再点「下发并激活」 | 中继账号与启动成功。第一台走到激活。第二台停在「下发成员配置 / Failed to fetch」，行上有「重试这一台」 |
| 拉起第二台后点「重试这一台」 | 第二台补做成功。横幅：「各成员的两条连接都已连上，对端也齐了。」第一台的 `activated_at` 仍是下发当时的时刻，没有被重试改掉 |
| 回到列表再「查看」 | 组 `1516`，2 个成员。状态表两行都是「在跑」，发布和订阅都是「已连接」，自有库 7997 / 8000 |
| 点第一行「预检」 | 接口回了 19 项且全部正常，展开的那一行是空的。见第 3 条 |
| 「停止」确认框 | 文案是停全组、组定义还在。确认后两行变成「已停止」 |
| 「启动」 | 两行回到「在跑 / 已连接」 |
| 「推送」「拉齐」 | 提示已发给每个成员 |
| 「解散组…」输入错误组标识 | 解散按钮保持不可点，点击没有发出解散，组还在 |
| 输入 `1516` | 按钮可点。解散后列表回到「还没有组」 |

重试完成后，进度表把已经成功、这次没有重做的第一台写成「未开始」。见第 2 条。收敛横幅和状态表是对的。

两台的对外地址都显示成 `http://127.0.0.1:5392`。模拟快照的后端端口就是这个数，面板又都用回环地址连接。校验只要求同一台服务器上的对外地址不重复，所以放行了。

下发时页面让代理把中继绑在 `0.0.0.0:18873`（`j-collab.js` 里写死的绑定）。这次的进程已经停，18873 已释放。

## 截图

- `D:\work\plant-code\old\wt91-collab-gm\gen-model\specs\046-collab-networking\acceptance\collab-list-2026-11-24.png`：工程列表，代号 1516，2 个候选站点，还没有组。
- `D:\work\plant-code\old\wt91-collab-gm\gen-model\specs\046-collab-networking\acceptance\collab-wizard-config-2026-11-24.png`：向导第 2 步，选中第一台中继，第二台不可选，组标识 1516，端口 18873。
- `D:\work\plant-code\old\wt91-collab-gm\gen-model\specs\046-collab-networking\acceptance\collab-wizard-deploy-2026-11-24.png`：下发进度。第一台完成并激活，第二台失败并出现「重试这一台」。当时第二台代理已停，顶上另有「拿不到状态」。
- `D:\work\plant-code\old\wt91-collab-gm\gen-model\specs\046-collab-networking\acceptance\collab-status-2026-11-24.png`：组状态表，成员、对端连接、自有库，以及预检、移出、停止、解散等操作。

## 控制台与浏览器存储

页面加载前挂了 `error`、`unhandledrejection` 和 `console.error`。走完时这三处记录是空的。第二台停机时的 `Failed to fetch` 被页面接住，写在进度行上，没有变成未捕获异常。

当时 `localStorage` 只有面板自己的三项：`aios_agent_token`、`aios_dash_servers`、`aios_dash_active_server`。`sessionStorage` 是两侧日志历史。用本次生成的共享密钥（64 个十六进制字符）和中继口令（48 个）去对过：存储、整页 HTML、可见文本都没有这两段。页面文本里也没有 48 或 64 位的十六进制串。解散后页面内存里的密钥已清空。

代理审计里对应字段是 `password_set` / `shared_secret_set`，没有明文。临时目录的 `collab.json` 在解散后不存在。`broker.json` 没有口令；口令文件在删账号之后是空的。

走查结束时清掉了这个页面的 `localStorage` 和 `sessionStorage`。

## 问题

1. 预检不看向导里填的端口。`tools/deploy-dash/web/build/j-collab.js:822` 的 `collabPrecheck` 只读 `GET /v1/broker/status`。`j-collab.js:269` 的 `collabBrokerReady` 只要这份状态里的 `port_owner` 不是「正在跑的 mosquitto」就判失败。状态里的端口是已保存值，缺省 1883（`tools/deploy-dash/deploy-agent/src/broker.rs:22`，`status_of` 在 `broker.rs:338`）。向导把端口改成 18873 后，预检仍报 1883 被 pid 5560 占用，下发按钮保持不可用。复现：本机 1883 已有 mosquitto，向导端口改成空闲的 18873，点「生成密钥并预检」。

2. 只重试失败成员并成功后，先前已经激活的成员被标成「未开始」。`j-collab.js:1110` 只在这一次结果的步骤里找该成员，找不到又没有失败，就写成「未开始」。横幅和组状态表仍显示已连通。复现：停掉一台再下发，拉起后点「重试这一台」，看进度表。

3. 预检全部正常时，展开行是空的。`j-collab.js:1163` 只渲染 `fail` 和 `warn`。19 项都是 `ok` 时，表格多出一行空白，没有「通过」。复现：组状态表点「预检」。

## 进程与端口

这次拉起的两个 `deploy-agent-dev.exe` 已停。中继在解散时已因没有账号停下。18871、18872、18873 不再有人监听。本机 1883 上原有的 mosquitto 还在，不是这次起的。

两套安装根里的 `agent.token`，以及走查时暂存的令牌文件，已删除。
