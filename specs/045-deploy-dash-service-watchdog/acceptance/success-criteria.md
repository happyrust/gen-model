# 规范 045 成功标准逐条对照（检查点 G）

日期：2026-11-22。对照时的代码和记录：`refactor` 分支 `7c6a974e7`（`tools/deploy-dash` 下最后一次改代码是 `daeb9b1de`）。

规范第 13 节的 SC-1 到 SC-12 逐条写：怎么验的、结果、证据在哪。单元测试在 `deploy-agent/src/watchdog.rs`，接口测试在 `deploy-agent/tests/watchdog_api.rs`，表里只写测试名。真机验收记录是同目录的 `watchdog-report.md`（T224，守护）、`boot-start-report.md`（T225，开机自启，本机、不重启的部分）和 `reboot-report.md`（T225 的重启验收，现在做完的是重启前那一段）。走查和手看见任务清单 T213–T215 的「实际」。

## 结论

- **通过**：SC-1 到 SC-8、SC-10、SC-11、SC-12。其中几处没有直接验、靠推定或只验了别的路子，写在各条里：单服务升级以后不误起（SC-2）、手动启动成功解除暂停（SC-4，只有单元测试）、登录后打开面板（SC-10 的前一半，这台机器上没有带界面的桌面面板，用离线包的「开始」验的）、不认识守护的老面板连新代理（SC-11，没拿老版本实测）。SC-11 还有一处出入：原有测试改了三处，都是本规范有意改掉的行为（第 2 节）。
- **没验**：SC-9。要重启机器、不登录，标「待重启验收」（T225 的后一半，第 5 节）。重启验收重启前那一段已经做了：计划里的 R12（会话 0 里跑生成任务）和 SC-10 的前一半都通过，见 `reboot-report.md`。等重启时另做了一次不重启的模拟（一下子结束代理和服务，相当于断电）：开机任务把代理起回来、守护把上次在跑的服务起回来、人停的不起，都对；只差真的开机触发。
- 修完会话 0 的单实例锁以后，三个包的 Rust 测试和网页单测又全部跑了一遍，都过（第 3 节）。
- 规范附录 A 的名字和实现对过一遍，一个没改，只多了附录 A 没写到的；用户确认照现在的名字定稿（第 4 节）。

## 1. 逐条

| 标准 | 怎么验的 | 结果 | 证据 |
|---|---|---|---|
| SC-1 起得回来 | 单元测试：连续 3 份样本都是进程不在才动手，中间好一次从头数。接口测试：模拟后端注入 rs-server 退出。真机（T224）：结束后端进程。 | 通过。真机上结束后 11.1 秒交了单服务启动任务、16.1 秒起好，另外三个服务的进程没动。后端、数据库不在时快照约 4 秒一份，从结束到交任务要 10–11 秒，仍在 15 秒内。 | `acts_after_three_samples_in_a_row_and_a_good_sample_starts_the_count_over`；`an_exited_rs_server_is_started_again_with_one_notice_and_two_audit_lines`；`watchdog-report.md` 第 2 节 SC-1、第 3 节 |
| SC-2 我们停的不起 | 单元测试：停着、停用和别的毛病（`health_failed`、`port_taken`……）一概不动。接口测试：交停止任务，之后 8 秒没有守护的任务。真机（T224）：面板单独停后端、全部停止、命令行 `stack.ps1 down`，各看 2 分钟。 | 通过。单服务升级（不自动启动）那一种没有专门的测试、也没上真机，按代码推定不会误起：升级时任务表里有一个升级任务在跑（`server.rs:3734`），守护等着（同 SC-3）；升级用 `stack.ps1` 停服务（`svc_upgrade.rs:1248`），不自动启动时升级完服务是「停着」，守护不动。 | `stopped_disabled_and_other_bad_states_are_left_alone`；`a_stopped_service_is_left_alone`；`watchdog-report.md` SC-2（命令行那段记过一条 FAIL，是判据写得过严，重做通过，见那份记录的第 4 节） |
| SC-3 不抢 | 单元测试：有任务在跑时等；交不成的下一份样本再交。接口测试：有任务在跑时注入；占着 `stack.lock` 时注入；守护和人同时交（R19）。真机（T224）：命令行真跑 `stack up` 时结束 rs-server；照 `stack.ps1` 的写法独占 `stack.lock` 45 秒时结束 rs-server。 | 通过。真机上锁占着时守护一直等，放开后 1.2 秒才交；命令行 `stack up` 自己把服务起回来，守护没交任务。同时到的只收一个。 | `waits_while_any_job_runs_and_shows_restarting_while_its_own_job_runs`、`a_restart_that_could_not_be_submitted_is_tried_again_on_the_next_sample`；`a_running_job_holds_the_restart_until_it_ends`、`a_held_stack_lock_holds_the_restart_until_it_is_released`、`a_watchdog_and_a_human_submitting_together_make_one_job`；`watchdog-report.md` SC-3 |
| SC-4 有头 | 单元测试：按时间喂样本，退避马上、30 秒、2 分钟，第 4 次要起时暂停；三种恢复（服务又好了、点恢复、开关关了再开）。接口测试：rs-server 起不来；暂停后点恢复。走查（模拟环境）：注入「起不来」到暂停，菜单里点恢复。真机（T224）：连续结束 rs-server 4 次，再点恢复。 | 通过。接口测试和走查里起不来的服务最多交 3 个任务、之后暂停（走查里是第 159 秒），警告一条。真机上用「起好了又被结束」代替「一起就退」：3 次重启隔马上、30 秒、2 分钟，第 4 次 5.7 秒后暂停；点恢复后 3.8 秒又交任务。「手动启动成功解除暂停」只有单元测试，真机没验。 | `backs_off_zero_thirty_and_one_twenty_seconds_then_pauses_on_the_fourth_need`、`a_pause_ends_when_the_service_is_ok_again_on_resume_or_when_the_switch_goes_off_and_on`；`a_service_that_will_not_start_is_tried_three_times_then_paused`、`a_paused_service_is_resumed_from_the_panel`；T214；`watchdog-report.md` SC-4 |
| SC-5 依赖 | 单元测试：先数据库后后端；依赖是人停的就挡住、只提醒一次；停用的、远端的数据库算已就绪。接口测试：数据库和后端都退出；数据库人停后后端退出。真机（T224）：同时结束数据库和后端；面板停数据库后结束后端。 | 通过。真机上数据库 10.6 秒交任务，后端等数据库好了才交（18.6 秒）；数据库人停时后端不起，警告「后端没有自动重启」只出一次。用远端数据库时的依赖判断只有单元测试。 | `the_database_goes_first_and_the_backend_follows_once_it_is_back`、`a_stopped_dependency_blocks_with_one_reminder_until_it_changes`、`a_disabled_or_external_dependency_counts_as_ready`；`the_database_is_started_before_the_backend`、`a_stopped_database_keeps_the_backend_down_with_one_reminder`；`watchdog-report.md` SC-5 |
| SC-6 开关 | 单元测试：关着什么都不做；存盘读回，新代理留着开关和暂停、不留次数。接口测试：关掉后注入；开关、暂停在代理重启后照旧。走查：关掉再注入。真机（T224）：关着结束 rs-server 看 2 分钟；暂停时、关着时各重启一次代理。 | 通过。接口测试看 8 秒，真机看满 2 分钟，都没有守护的任务、服务一直是「进程不在」。卡片上的「自动重启关着」在走查和桌面面板手看里看过，真机只核了接口。 | `nothing_happens_while_switched_off`、`what_is_saved_reads_back_the_same_and_a_new_agent_keeps_the_switch_and_pauses_but_not_the_counts`；`switched_off_an_exited_service_stays_down`、`the_switch_is_kept_when_the_agent_restarts`、`a_pause_is_still_there_after_the_agent_restarts`；T214、T215；`watchdog-report.md` SC-6 |
| SC-7 看得见 | 网页单测：开关出不出、置灰的原因、每个服务那一句的各种文案、恢复菜单、开关和恢复发的请求，加了 50 条。走查（模拟环境，15 项）：截图交用户看过，按意见改成短句、细节放悬停提示。桌面面板：Rust 测试加 6 条，对着模拟代理手看。 | 通过。网页和桌面面板都有开关、每个服务一句（最近一次自动重启的时刻和结果；原因、进程号、任务号和代理的原话在悬停提示里）、暂停标黄和「恢复自动重启」；连老代理、直连都不出。真机上没有专门看显示。 | T213；T214（`tests/walk-watchdog.json`，截图 wd1–wd5）；T215（截图 d1–d10） |
| SC-8 代理回来 | 真机（T225）：两种任务各装一次，结束代理进程，等它回来；另在任务计划里对任务点「结束」（R14）。 | 通过。登录型 278.2 秒、开机型 254.9 秒回来（要求 5 分钟内）。最坏情况是「每 5 分钟一拍」刚过就被结束，要 5 分钟再多一两秒，见第 6 节第 2 条。 | `boot-start-report.md` 第 2、3 节 |
| SC-9 开机就起 | **待重启验收**：装开机型，留几个服务在跑、几个停着，重启、不登录，看代理和服务是不是登录前就起来了（没有第二台机器，「从另一台机器打开网页面板」改成对时间，见 `reboot-report.md` 第 5 节）。 | 没验。不重启能验的前提都验过：开机型的任务定义（开机触发加每 5 分钟、S4U、不提权）；任务起的代理在会话 0，经它起的服务也在会话 0、优先级正常。不重启的模拟通过：一下子结束会话 0 里的代理和三个服务，203 秒后任务每 5 分钟那一拍把代理起回来，守护在代理起来后 29 秒内把数据库、后端、rs-server 依次起回来，人停的前端没起；和真重启差在开机触发、开机时的环境、进程号被重用。重启前的局面已经摆好：开机自启装着，数据库、后端、rs-server 在跑，前端经面板停了。 | `boot-start-report.md` 第 2、6 节；`reboot-report.md` 第 2 节（含「不重启的模拟」）、第 5 节 |
| SC-10 只有一个代理 | 单元测试（锁）：同一个根拿两次拿不到；只占着 Local（老代理）、别的会话占着 Global 都拿不到；错误 5 算已占。新老代理在同一会话里互认（T216）。真机（T225）：开机型的代理在会话 0 跑着时，在登录会话里手工再起；提权和不提权各起一次（R16）；在登录会话里跑离线包的「开始」（重启验收重启前那一段）。 | 通过，有出入。后一半：手工再起退出码 2，提权和不提权两个方向也都是 2。前一半：「开始」认出这个根已有的代理，只给出它的网址、不另起，本根还是一个代理。规范写的是桌面面板，这台机器上的 `deploy-dash.exe` 都是不带界面编的，用「开始」（网页面板）代替；桌面面板那条路靠代码和 T218 的单测。重启后对开机起的代理再跑一遍。真机上查出并修了一个问题：会话 0 里单实例锁撞上自己，开机型的代理一起就安静退出（`daeb9b1de`）；会话 0 的这条路没有单测。 | `sys.rs` 的锁测试；T216、T218；`boot-start-report.md` 第 2 节、第 5 节第 1 条；`reboot-report.md` 第 2 节 |
| SC-11 老的不变 | 现有测试：各任务做完时都跑了相关包的全部测试（见任务清单各条「实际」），这次又把三个包全跑一遍（第 3 节）；本规范的提交里原有测试改了哪些，逐个翻过（第 2 节）。老快照：没有 `watchdog` 一节的快照照样解（proto 夹具测试，T210）。新面板连老代理：网页单测（没有 `watchdog.v1` 不出开关）、桌面面板 `remote.rs` 的测试（没报能力名的代理不给守护）。 | 通过，有出入：原有测试改了三处，都是本规范有意改掉的行为；别的原有测试只往里加了新端点的断言，原来的断言没动。「不认识守护的老面板连新代理照常用」没拿老版本面板实测，依据是协议只加不改：快照多的一节老面板不认就忽略（proto 的类型都不拒绝多出来的字段），新端点老面板不调，守护的任务还是 `start`、不加任务种类。 | 第 2、3 节；T210、T213、T215 的「实际」；`PROTOCOL.md` 修改记录 2026-11-22 那一条 |
| SC-12 留痕 | 单元测试：守护的审计来源是 `local`、客户端是「守护」，默认站点不写 `site`。接口测试：一次自动重启通知一条、审计两条。真机（T224）：守护交的 9 个任务和 1 次暂停逐个对审计、任务表、`recent`、代理日志；在审计、日志、存盘文件和接口答复里找令牌和口令。 | 通过。审计 19 条，正好是 9 个任务各两条加 1 次暂停，都有时间、服务、原来的进程号（代理重启后头一回看到的是 `null`，和协议一致）和结果；没有令牌和口令。这次只有默认站点，它的审计本来就不写站点；别的站点按代码写它登记的名字（`server.rs:451`），没有专门验。 | `audit_local_writes_local_and_the_watchdog_as_the_client`；`an_exited_rs_server_is_started_again_with_one_notice_and_two_audit_lines`；`watchdog-report.md` SC-12 |

## 2. 原有测试改了的地方（SC-11）

把本规范的 29 个提交在 `tools/deploy-dash` 下的改动逐个翻了一遍，看删掉或改掉的测试函数、断言和走查步骤。原有测试改了三处：

1. **`tests/walk-plantui.json`（T214，`a6f342244`）**：这个走查注入 rs-server 退出、要看它停着的样子，守护开着会几秒内把它起回来。注入前加一步关掉自动重启、收尾加一步打开，原来的步骤没动。这是守护本身要的行为。
2. **`deploy-agent/src/sys.rs` 的两个锁测试（T216，`4186c1694`）**：单实例锁从一个 `Local\` 名字改成 Global、Local 两个（SC-10），原来断言名字以 `Local\` 开头的测试改成断言两个名字。T216 的验收里就写了「`sys.rs` 的测试改成新名字」。`takeover.rs` 的测试跟着改用 `InstanceNames::for_test`。
3. **`deploy-agent/src/install.rs` 里登录自启的测试（T222，`208a17fa4`）**：登录自启从 `Register-ScheduledTask -AtLogOn` 改成用任务 XML 注册、加每 5 分钟（Q4），断言脚本内容的那几条跟着改。

别的改动只是往原有测试里加东西：`http_api.rs`、`sites_api.rs` 里免令牌模式、多站点那两个测试加了守护端点的断言，`tests/webcheck.ps1` 加了守护的几项（T211）。`install.rs` 里另外几处、网页单测里删改的几条，改的是本规范自己前面加的测试（T219、T221；T213 看截图后改了文案）。`tests/web-walk.js` 改的是截图的写法（能按元素裁剪），不是断言。

## 3. 重跑的测试

2026-11-22 06:37–06:40，在 `7c6a974e7` 上经构建锁跑 `cargo test --locked --offline -p <包>`：

| 包 | 结果 |
|---|---|
| `deploy-dash-proto` | 43 个通过（单元 18、夹具 25） |
| `deploy-agent` | 400 个通过、1 个忽略（库 304、`deploy-agent-dev` 4、接口测试 `http_api` 34、`sites_api` 9、`sites_create` 7、`sites_guard` 4、`upgrade_api` 26、`watchdog_api` 12） |
| `deploy-dash` | 385 个通过、2 个忽略（带界面的 exe 204、无界面代理 181） |

网页单测 1017 条全过；`web/build/build.js --check`：磁盘上的 `dashboard.html` 和组装结果逐字节一致。走查（`walk-watchdog.json`、`walk-plantui.json`）没有重跑：T214 以后网页和代理里守护的代码没改，`daeb9b1de` 只改了会话 0 里的锁。

## 4. 规范附录 A 的名字

规范把「协议的字段、路径、能力名、错误码」列在「先问再做」里，附录 A 是提议。实现照提议做，动手前（阶段 B 的汇报）列给用户看过，用户选了「就用这些」。`PROTOCOL.md` 6.13 写的就是现在的名字，修改记录里说「规范 045 验收以后定稿」。把 6.13 和修改记录那一条反引号里的名字拆成 100 个词（类型名、字段名、取值、路径、常量、审计动作、故障名，不算文件名），逐个到 proto、代理、面板和网页的源码里找过，都找得到。

和附录 A 比，名字一个没改，只多了附录 A 没写到的：

| 哪里 | 附录 A | 现在 |
|---|---|---|
| 快照 `watchdog.services[].last` | `{ at, job_id, result, result_text }` | 多 `service`、`pid`，和 `recent[]` 是同一个类型 `WatchdogRestart`；没有过是 `null` |
| `state` | 六个取值 | 一样；客户端把不认识的读成 `unknown` |
| `result` | 没列（样例是 `ok`） | `running`、`ok`、`failed`、`unknown` |
| `GET /v1/watchdog` | 同快照那一节，外加最近 20 次 | `schema`、`agent_version`，`enabled`、`services` 平铺在顶层，`recent[]` 新的在前 |
| `POST /v1/watchdog/resume` | 恢复一个暂停的服务 | 一样；没暂停回 200、什么都不改，审计结果 `not_paused` |
| 错误 | 没写 | 只用已有的：400 `bad_request`、401、405、404 `site_not_found`；没加错误码 |
| 守护的任务 | `start`、`by` 「守护」、`note` 写原因 | 一样；`from` 是 `local` |
| 守护的审计 | `watchdog.restart`、`watchdog.pause` | 一样；`watchdog.restart` 交任务一条（`accepted`）、结果一条（`ok` / `failed`），`watchdog.pause` 的结果是 `paused` |
| 模拟故障（只 mock） | 没写 | `database_exit`、`backend_exit`、`frontend_exit`、`rs_server_start_fail` |
| 夹具 | 没写 | `watchdog.json` |
| 配置和存盘 | 没写 | `agent.toml` 的 `[watchdog]`：`enabled`、`confirm_samples`、`window_minutes`、`max_restarts`、`backoff_secs`；存盘在 `<站点根>\run\gui\watchdog.json` |
| 命令行 | `install-boot-start [--store-password] [--apply]`，两个 exe 都有；`uninstall-autostart` 一并去掉 | 一样，`deploy-agent-dev` 也有；起代理多一个参数 `--quiet-if-running`（计划里的暂名，照用）；计划任务名沿用登录自启原来的「AIOS 部署代理」 |

**已定稿**（2026-11-22）：定稿前把名字又列给用户看了一次（建议一个不改：重启验收只验开机自启，不碰这些名字），用户确认照现在的名字定稿，一个没改，开机自启的子命令和参数名一起定了；往后照 `PROTOCOL.md` 的规矩只加不改。照规范 042 的做法，规范（第 12 节、附录 A）、计划（P13、第 5 节）、任务清单（T209、T212、T217、检查点 G）和 `PROTOCOL.md`（头部的修改记录、第 9 节第 29 条）都标了「已定稿」。

## 5. 待重启验收

要重启机器的：SC-9；真的开机触发（T225 前一半只核了定义，靠注册触发验的）。重启前能验的 2026-11-22 已经验了（`reboot-report.md`）：重装了开机型，试跑结果 267009；R12 和 SC-10 的前一半通过；不重启的模拟（断电）通过，模拟以后重新记了重启前的样子；数据库、后端、rs-server 在跑，前端经面板停了。剩下的等用户重启：重启、不登录，在锁屏界面停约 10 分钟再登录，对时间看代理和服务是不是登录前就起来了、前端没起（做法见 `reboot-report.md` 第 5 节）；没有第二台机器，「从另一台机器打开网页」改成对时间。登录触发这次验不到。做完勾 T225，把 `docs/UPGRADE-PLAN.md:158` 记的缺口标掉。

## 6. 验收里看到、留给以后定的

1. **安装时试跑结果 0 不等于代理起来了**。会话 0 的锁问题就是这样漏过去的。建议试跑结果是 0 时再问一下监听地址上有没有代理应答，没有就不说「装好了」（`boot-start-report.md` 第 5 节第 2 条）。
2. **「5 分钟内回来」的最坏情况多一两秒**。重复间隔是整 5 分钟，代理刚过一拍就没了的，要 300 秒加启动的 1–2 秒才应答；量到的都在 5 分钟内。要严格保证 SC-8，可以把间隔改成 4 分钟（同上，第 6 条）。
3. **`stack.ps1` 停不了会话 0 的服务时的提示不对路**：它说「请用同样的方式打开窗口再试」，开机自启起的服务不是哪个窗口起的。可以补一句「开机自启起的服务用面板停」；`stack.ps1` 不归本规范改（同上，第 3 条）。
4. **状态快照的 `lock` 看不出命令行占着锁**，和 `PROTOCOL.md:198` 写的不一致。早就有的，不是本规范引入的；守护自己探锁，不受影响（`watchdog-report.md` 第 5 节第 1 条）。
