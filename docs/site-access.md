# SITE 写入授权与房间总览

## 身份和部署

- 数据服务和模型服务通过部署环境注入同一份高熵的 `PLANT_SITE_TICKET_SECRET`，长度至少为 32 字节。仅供两台服务使用。每个项目采用独立密钥。
- 普华登录由受信任的反向代理确认。代理先移除外部提供的 `X-Plant-Forward-User` 和 `X-Plant-Forward-Proof`，验证本人会话，再向 rs-server 的 `/forward` 注入工号和独立随机凭证。凭证对应 rs-server 的 `PLANT_FORWARD_PROXY_SECRET`，至少 32 字节。限制服务直连，使用 TLS，禁止记录请求头和跳转参数。
- 普通登录、未附可信证明的旧跳转以及只提供操作人字段的请求保留只读能力。关闭生产环境中的调试人员选择。桌面端在账号菜单获取配对码，在本人已登录的普华网页中确认，三分钟内一次有效。桌面凭证不会超过原网页凭证的有效期。
- 数据中心回执与版本回调单独通过 Bearer 使用 `PLANT_DATACENTER_CALLBACK_TOKEN`，由数据中心和 rs-server 通过环境注入。此凭证不能用于人工写操作。已有元数据内部管理限制继续生效。
- 上线先联调模型服务、数据服务和双端客户端。同步升级调用受控接口的其他人工客户端。旧客户端未提供有效凭证将被拒绝。回退按整套版本协调，缺少密钥时保持只读。自动增量任务不经过人工写入 HTTP 接口。
- 提资和设备房间保存使用 rs-server 所支持的外部 RocksDB。服务供数读取房间总览可用内存模式，无法取得的成员数保留为空。库供数部署必须仅向客户端提供只读数据库账号，不能向终端分发系统写入凭据。

## 权限约定

`POST /auth/model-ticket` 由 rs-server 为受信任的访问令牌换发短期模型身份。有效期 60 秒，限定服务、项目、MDB 和命名空间。该凭证只证明身份，业务接口独立核对操作范围。

`POST /api/v1/site-access/check` 接收操作名 `action`、范围 `scope` 和相应目标。元素范围 `elements` 使用 `refnos`、`delete_refnos` 或手动设备 `names`，库范围 `database` 使用 `dbnums`，项目范围 `project` 以服务端登记的设计库为准。成功返回 `allowed=true`。未登录 401、缺少授权或归属不明 403、范围变化 409、权限源不可用 503。拒绝明细包括无权 SITE、库号和无法解析的目标，禁止返回成员清单。

按主 OWNER 追到 SITE，使用项目的 RefNo 路由获取设计库。DB 经 DBLI 获得 TEAM，USER 经 TMLI、LTEA 的 TEMF 引用加入 TEAM。库只读、没有有效成员关系、所属库未绑定或存在解析错误时不得写入。授权变更按 SYS 和 GLB 文件版本重新读取。没有账号特例。批量提交在首次写入前核对全量目标，后续操作仍须复核，执行阶段的数据库或网络故障不提供跨服务事务回滚。

## 批量操作

多目标生成与清理使用 `POST /api/v1/model/write-batch`，传入项目身份、`action`（`generate` 或 `cleanup`）、`refnos`、`force` 和 `purge_meshes`。两阶段更新使用 `POST /api/v1/update/execute-batch`，分别传入 `lagging` 与 `needs_init`。所有目标先共同校验。授权通过后按顺序执行，响应的 `items` 记录各项原始成功或失败回执，第一阶段更新失败时不会启动第二阶段。单目标继续使用既有接口。

## 验收

用仓库中 PortableBlank 的 apssys 与 AMS 的 amssys 快照及配套模板执行只读样本测试。解压两个样本到各自的临时目录，将 `PLANT_TEST_SYS_FILE`、`PLANT_TEST_AMS_SYS_FILE`、`PLANT_TEST_SYS_TEMPLATES` 分别指向两个文件和包含 attlib.dat 的模板目录。运行 `forge test -p aios-database --lib site_grants -- --include-ignored` 和 `forge test -p aios-server --lib site_access`。

现场使用具备不同团队权限的两名普华用户交叉核对库号和实际可写范围。确认授权撤销后不能沿用旧结果，包含无权对象的批次产生零写入、零任务和零推送。核实设备位置按设备所属 SITE，查看与导出不会请求权限。

`GET /api/v1/rooms/overview` 返回与在册房间清单兼容的字段和按房间参考号索引的 `details`，包含 SITE 参考号、名称、命名校验及待重算标记。前端用同代的成员计数补充，保留无法统计的成员数和命名异常候选。现有房间树接口保持独立。
