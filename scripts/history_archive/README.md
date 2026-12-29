# 本机历史归档

> **Windows 试点 v4**：参见 [独立工具说明](PILOT.zh.md)。v3 目录只能离线只读，不能在启动过程中升级。
> v4 保存真实输入证明和逐保存链摘要；新目录独立重建。下文「正常在线」仅说明已有能力，
> 不是独立试点的验收范围。离线校验只证明档案内部一致，源库对照必须显式传入 --against-source。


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

### 网格校验和自动恢复

按需缓存按查询类型规范化有效参数。同一个模型清单首页的默认分页、参考号分隔符以及通过校验的相同来源修订共享缓存。范围、基准保存、有效分页、交付单元配置、工程修订或生成器指纹变化后另行计算。旧版缓存记录保留，使用新版缓存键的查询首次读取时重新计算。历史树未指定分页的完整响应与明确分页的响应分别缓存。

读取历史几何、单个历史网格或批量网格时，都会按登记摘要核对网格字节。完整归档及其引用的网格始终只读。按需网格丢失或损坏时，优先核对同一来源的已有文件，必要时重新生成原保存的交付单元。仅在来源修订、生成器指纹和原登记摘要一致时原子替换。并发读取同一网格会合并恢复。状态中的 `on_demand.mesh_repairs` 是本进程成功修复的网格数。

无法验证的历史网格不会交付。缺少可信登记的独立网格请求返回 404。已登记但校验失败且无法恢复的请求返回 503，批量流保留原有顺序并对相应项报告读取失败，不附带损坏字节。完整归档损坏时，使用校验通过的备份或新世代恢复。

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

## 历史差异、跨库钉点和维护（Windows 验证）

**先看待核对单元，再看实际三维变化。** 差异摘要比较两个端点的模型输入、成员与归属。总数是 A、B 两端交付单元的并集，保留删除和移出项；祖先位姿变化可以让无直接编辑的下级单元待核对。摘要不生成几何，不是实际变化数。加载完成后，客户端才按几何、变换和已核实的成员关系给出已核对数量。只看部分单元时，剩余项没有结论。属性的系统名与同名 UDA 分开对齐；属性不完整时只比较可读项。

- 新采集世代记录 comparison_schema=2 和模型输入摘要；不向旧语义世代拼接新行。旧世代保留只读，旧摘要缺少输入证据时需重建新世代核对。固定 generation、archive_dbnum 和 archive_revision；不能把旧请求转发到实时模型。
- 跨库清单和树的 sources / previous_sources 携带 archive_sesno（主库保存），外库 sesno 仍为外库编号。单点、几何和属性请求带 archive_sesno；有基准帧时用 archive_base_sesno，A/B 请求分别用 archive_a 与 archive_b。分页 since_sesno 始终使用返回记录所属库的保存号；无锚点只能唯一匹配，歧义或资料缺失返回 HISTORY_INCOMPLETE，修订不匹配返回 SOURCE_CHANGED。
- 按需缓存提交后达到 512 次写入或 64 MiB 编码内容时刷新内联数据。重开有数据的缓存，首个新写入前先刷新。只读归档不维护；状态中的 on_demand.maintenance 可查刷新次数、失败次数和是否有待处理的重开刷新。资源压力 HISTORY_RESOURCE_EXHAUSTED 不属于历史缺失。空间不足或卷不可识别时停止新增写入，不绕过最小保留空间。
- 备份由同一存储锁保护，按世代和保存批次复制大表，全部完成并复制网格后才写 complete。恢复前必须确认标记、身份和保存链，禁止把失败备份当可用副本。Windows 进程只常驻已验证的 DuckDB 动态库，连接与写锁正常释放；切换运行库请重启。


## 试点回归步骤

- 用 package_windows.py --exe <release 后端> --runtime <签名运行库> --out <新 ZIP> --ui-revision <实际 UI 标识> 打包。
  后端在编译时嵌入同级 plant-ui 的两套 WASM；先构建前端，再构建后端。
- 全部 Windows 测试均在独立非 C 盘 TEMP 下运行，TMP/TMPDIR 和浏览器缓存同盘。准备隔离的 AMS、外库与模板，
  将 PILOT_TEST_PROJECT 指向含私有 DbOption.toml 的目录，PILOT_TEST_PACKAGE 指向已解压目录。
  运行 python -B scripts/history_archive/test_pilot.py -v，覆盖前缀、空间、抢锁、中断、恢复及网格损坏。
- 用原始可达保存链而不是可见时钟数核对导出。history-verify --root <目录> --against-source 8000
  遍历整个当前世代，重新计算每一次保存，不复用上帧属性和几何；请给它独立的空网格工作目录。
  verify_archive.py --all-frames 另行遍历指定节点全部可见保存及分页，并核对代表性单元。
- 运行 cargo test --locked -p aios-server --lib history_archive -- --include-ignored --skip verify_private_ams_backup_end_to_end --test-threads=1
  验证签名运行库。大样本备份用例要求独立的 1214 次保存副本，只允许在 TEMP 的子目录上显式运行。
- 批量接口 POST /api/v1/model/history/geometry/batch 与单件请求使用相同的归档参数；
  JSON 传 dbnum、sesno、manifest_revision 和 unit_refnos（1–16 个不同单元）。
  跨库项在查询参数中携带 archive_sesno；结果按请求顺序，单项失败时不交付部分结果。
- 对外部设计库和目录库，只允许按主库保存时间向前匹配可证明的输入；无时间或有歧义时不以最新替代。
  字典读取器只能读取整份字典时，若该文件头不是历史要求的时点，则拒绝归档。历史证据不含库文件路径或凭据。
