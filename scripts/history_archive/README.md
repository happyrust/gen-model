# 本机历史归档

可在具备 E3D 读取条件的机器上按需查看历史，或先做完整归档供离线使用。默认关闭。在线存储仍只有 mem 与外部 RocksDB，DuckLake 只服务历史归档。目录内含设计属性、人员、注释及模型，请按原工程授权设置操作系统文件权限。

## 运行库

使用 DuckDB 1.5.2 官方 Windows x64、Linux x64 或 macOS universal 动态库，以及相同版本和目标平台的已解压、签名 DuckLake 扩展。运行时禁止自动下载扩展。把制品放到独立目录，用下列构建步骤核对内容摘要并复制到程序旁的 duckdb 目录。

    python3 scripts/history_archive/stage_runtime.py --platform linux-x64 --source "$RUNTIME_INPUT" --package-bin "$PACKAGE_BIN"

Windows 使用 windows-x64，开发机可用 macos-arm64。只校验时省略 --package-bin。也可在服务运行环境中设置 AIOS_DUCKDB_DIR 指向已核验的目录。不得使用来自不可信用户的动态库或归档目录。

Windows 的 New-StackRelease.ps1 与 Linux 的 pack-release.sh 在构建环境提供 AIOS_HISTORY_RUNTIME_INPUT 时，会把上述校验过的目标平台依赖放进安装包的 bin/duckdb 中。未设置时沿用普通安装包路径。使用独立的构建输入目录，不能把一个平台的扩展复制给另一个平台。归档服务启动前需确认这两个文件随版本一起升级。

## 交互式按需生成

在配置好工程和签名运行库的工作目录执行。以下命令以 AMS 管道 SITE 为例，缓存目录可以为空。

    aios-database history-serve --root "$CACHE_DIR" --on-demand --dbnum 8000 --site 24384/46 --port 0

打开本机服务打印的端口，在历史目录选择 SITE。服务会校验源库保存链和所选 SITE。目录只列出指定入口，参考号搜索仍可查询工程内其他节点。该选项不提供按 SITE 隔离的访问控制。请只在已获授权的本机使用。独立服务不启动生产库、增量任务或归档订阅。

- 打开时间轴时计算可见保存及操作记录。查看某帧时读取该时点的树和单元清单，按可复用标记跳过已在视口中的未变化单元。超过阈值时沿用大模型加载确认。播放期间可预读相邻一帧。
- 从对比入口进入时先计算摘要，再请求变化单元的两侧几何。纯属性变化可以只看摘要。单次保存的变更明细始终使用源链真实前驱，A/B 使用选定的两个时点。
- 按需数据写入 DuckLake 的 on_demand_history 表。通过 dbnum、source_revision、route、refno、sesno、a、b 可以筛选请求。缓存按工程身份、文件修订、交付单元配置和查询参数区分。同键请求合并，网格校验通过后才提交。状态接口的 on_demand.generated 和 hits 统计本进程写入与命中次数，routes 统计目录内已缓存的结果。响应头 X-History-Cache 的 miss 表示首次写入，hit 表示复用。
- 按需结果不会推进整库归档水位，不参加整库备份。服务需要能读取源文件以核对修订。源文件缺失会报错，修订变更需刷新目录重新打开。要脱离工程源查看，请使用下面的完整归档流程。保管好缓存卷，当前不会自动清除历史修订。

## 采集

在正常配置 E3D 的工作目录，用现有工程身份及授权执行。一次只允许一个进程写入同一目录。初次从首个可达会话建立基线，后续重复执行默认接续已发布的完整前缀。

    aios-database history-export --root "$ARCHIVE_DIR" --dbnum 8000
    aios-database history-serve --root "$ARCHIVE_DIR" --port 0

--through 指定实际存在的终点保存号，--rebuild 创建新世代并保留原记录。history-serve 只监听本机，打印系统分配的端口。停止写进程后启动独立只读进程，禁止多个进程直接共享正在写入的目录。正常在线模式中读写由同一服务提供。CLI 导出不自动启用线上订阅。

- AIOS_HISTORY_ARCHIVE_DIR 为线上进程的可选归档绝对路径。需配置 RocksDB。查看历史会自动缓存，无需创建任务。只有需要完整离线数据时，才在部署面板为设计库选择「首次归档」，后续增量收尾通知及周期对账驱动补录。
- AIOS_HISTORY_CHECKPOINT_INTERVAL 默认按链序每 50 次保存写一次完整检查点。按需设置为 1 至 1000。
- AIOS_HISTORY_MIN_FREE_MIB 默认保留 4096 MiB。每次采集前检查，余额不足在保存边界停止。释放空间后通过补录或原命令继续。该检查无法预估单次超大保存所需的峰值。
- 在服务首次开启前先估算磁盘、CPU、IO 和历史依赖可用性，备份已有目录。独立只读服务无需设置 E3D 路径和实时数据库凭据。PLANT_UI_WEB_ROOT 可用于测试版前端覆盖。生产默认使用随构建嵌入的 WebGL2 和 WebGPU 网页包。

## 读取与校验

归档清单见 GET /api/v1/history-archive/catalog。启用历史目录的在线服务收到普通历史读取请求时自动按需缓存。显式指定 history_source=live 可绕过持久缓存。history_source=auto 在完整归档与源同步时使用整库归档，其余情况按需读取。未启用历史目录时保留原在线计算逻辑。指定来源 archive 后，将 generation、archive_dbnum 和 archive_revision 作为同一组参数传给历史接口。归档中缺少的时点和网格禁止用当前模型代替。E3D 的保存号和 DuckLake 的提交快照号不可混用。自动选择时，只有归档覆盖的同一来源才适合直接读。

    python3 scripts/history_archive/verify_archive.py --exe "$SERVER_EXE" --runtime "$RUNTIME_INPUT" --root "$ARCHIVE_DIR" --dbnum 8000 --refno 24384/22399

使用 --reference 加入同范围、未截断且包含属性名称的原始 node/versions JSON，用来核对可见版本、节点变化和首尾帧。管理页的校验动作会另外读回全部归档帧并逐个检查网格字节摘要。浏览器脚本在 plant.UI 的 scripts/web-history-archive-check.mjs，测试时禁用外部访问。

## 维护与恢复

保存的检查点及增量表按世代和链位置还原，-1 表示实体删除。session_time 保留源时间，previous 取真实前驱。管理面板中的容量以归档前逻辑行字节累计，实际占用另以归档卷统计。源属性不完整时保留 complete 标记和原始诊断。

合并小文件不会删除业务历史。备份将整个项目已发布表和网格复制至 backups 内的新目录，以 complete 文件标记成功。恢复时停止写入进程，使用成功的备份目录作为独立只读服务的根目录，通过验收后再切换运行配置。不要移动、覆盖或手动删除现有 DuckLake 文件。回滚功能可取消线上归档目录配置，重启后继续使用原有读取方式。仅在源文件可达时可补录，不能从最新模型倒推缺失会话。
