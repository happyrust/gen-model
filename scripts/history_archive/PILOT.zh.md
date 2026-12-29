# Windows x64 · DuckLake 历史归档试点

适用于获授权的本机工程。需要 VC++ x64 运行时。包内含 DuckDB 1.5.2、签名 DuckLake 扩展、
内嵌 WebGL2/WebGPU 网页；不含工程库、历史数据、项目配置或凭据。解压到独立目录，先核对 ZIP 外部 SHA-256。
不要打开来历不明的归档或运行库。归档内有模型、设计属性、人员与注释，目录权限按原工程设置。

## 看已有历史

在解压目录的 PowerShell 执行，变量均为本机绝对路径。选择已停止写入的归档。

    .\start-offline.ps1 -Root $Archive

在本机浏览器打开服务打印的回环端口，选择世代、SITE 和保存。Ctrl+C 结束。
不需要 E3D、实时服务或数据库登录。v3 仅允许只读，来源未验证；缺失的证据不能从最新模型补出。
不能把旧目录当作 v4 继续写，保留原目录并另选新目录重新采集。保存号不是 DuckLake 事务号。

## 采集与核验

在已配置本地工程的目录使用，准备正确的 DbOption.toml、MDB、库文件和配套模板。
AIOS_E3D_SCHEMA_ROOT 指向版本化 schema 根目录，PLANT_ASSET_ROOT 指向独立可写网格工作区。
不要把网格工作区和归档目录放在一起。服务默认从程序旁的 duckdb 目录取运行库。
如环境中另设过 AIOS_DUCKDB_DIR 或 PLANT_UI_WEB_ROOT，请先在启动终端清除覆盖。

    $exe = Join-Path $Package 'bin\aios-database.exe'
    & $exe history-serve --root $Cache --on-demand --dbnum 8000 --site 24384/46
    & $exe history-export --root $Archive --dbnum 8000 --through 16
    & $exe history-export --root $Archive --dbnum 8000
    & $exe history-verify --root $Archive
    & $exe history-verify --root $Archive --against-source 8000

每条命令单独运行。按需缓存不是离线归档，不推进整库水位，不进入备份。
--through 必须指定真实存在的保存号，省略时接续到源链尾。--rebuild 另建世代而不删除旧世代。
只有网格及保存事务完成后才推进归档。中断后先核对源库身份、磁盘和最后一个已发布保存，再重跑导出。
历史依赖不足时停止在前一完整保存，补齐原输入后再试。来源变化时刷新目录，不强行拼接。
默认每 50 次保存写完整检查点，AIOS_HISTORY_CHECKPOINT_INTERVAL 可设 1–1000。
AIOS_HISTORY_MIN_FREE_MIB 默认保留 4096 MiB，仍应预留单次峰值和备份空间。

## 备份与恢复

停止写进程，选择不存在的新目标，父目录须已存在，备份推荐放在其他卷。

    & $exe history-backup --root $Archive --out $Backup
    & $exe history-restore --backup $Backup --root $Restored
    & $exe history-verify --root $Restored
    & $exe history-serve --root $Restored --port 0

命令返回非零表示失败，检查中文错误和 JSON 输出。备份含所有世代的业务表和引用网格，不保留内部事务号。
只有存在 complete、backup.json 且不存在 .incomplete 的备份才可恢复。不要手工改标记或移动底层数据文件。
恢复到新目录后先断开原工程验证，再切换目录；保留原目录即可回退。禁止自动清除旧世代。
