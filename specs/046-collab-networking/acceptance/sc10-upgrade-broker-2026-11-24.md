# SC-10 整包升级停起 2026-11-24

范围：本 worktree 合并 `refactor`（`bf6116a71`）之后的调试版 `deploy-dash-agent`，真实 Mosquitto 2.1.2。安装根是临时目录，代理与 broker 只听回环上的专享端口（代理 18961，broker 18963）。没有碰 8600，也没有碰本机已有服务。口令、令牌、非回环地址不写在这里。测完已停进程，两个端口已释放，临时目录已删。

程序来自协同监控发布包 `tools\mosquitto` 的顶层文件，去掉 `Uninstall.exe`，不抄 `devel` 和 `dashboard`。这次是 35 个文件，放进临时安装根的 `bin\mosquitto\`。升级包是一个最小 zip：同一批 `bin\mosquitto\`、`release.json`，以及用来确认换过包的标记文件。代理不收 zip 本体，按现有升级会话把 zip 里的清单和内容交上去，再 `POST /v1/jobs`（`kind=upgrade`，`confirm=true`）。临时 `stack.toml` 关掉数据库和后端，避免去探别的端口。

旧的 `mosquitto.exe` 只改了 PE 时间戳，仍报版本 2.1.2，哈希和发布包原件不同。新包里的 `mosquitto.exe` 是发布包原件。

## 场景 1：`desired=running`

先建测试账号并 `POST /v1/broker/start`。升级前 broker 在跑，PID **46908**，版本 2.1.2，只听回环 18963。正确口令能连上并在本组主题发布；错误口令被拒绝。

升级任务退出码 0。日志顺序：先「换文件前停了协同 broker」，再换文件（新增 1、替换 1），然后「按上次的打算把协同 broker 拉起来了」。换文件日志把 `bin/mosquitto/mosquitto.exe` 从改过时间戳的那一份换成发布包原件（哈希前缀 `daa688dbc368`，与此前记录的 2.1.2 程序一致）。没有「挪不动」或共享冲突。

从停进程到新进程确认拉起约 **0.4 秒**（任务日志 09:43:59.299 → 09:43:59.715）。新 PID **44000**，版本仍是 2.1.2，18963 重新监听，`desired=running`。同一账号的正确口令仍能在本组主题发布，错误口令仍被拒绝。`run\broker\` 里的口令文件和 ACL 不在这次替换清单里；ACL 仍是本组两条 `topic readwrite`。

## 场景 2：`desired=stopped`

`POST /v1/broker/stop` 之后再升一包（再换 `mosquitto.exe` 和标记文件，替换 2 个）。任务退出码 0。日志里没有「把协同 broker 拉起来了」。结束后 `running=false`，`desired=stopped`，`pid` 为空，`last_error` 为空，安装根下没有残留的 `mosquitto.exe` 进程。标记文件已换成这一包的内容。没有文件占用错误。

## 结论

两条都通过。没有发现需要改代码的缺陷：停进程后文件锁已经放开，现有的换文件重试没有被用到。
