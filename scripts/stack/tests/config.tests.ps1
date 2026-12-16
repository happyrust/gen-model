# 配置解析：写对了解析得出来、缺省值对；写错了报错（退出码 2），能指出行号的指出行号，不悄悄忽略。

$script:CfgBase = @'
[project]
e3d_root = "D:/e3d"
name = "Sample"
code = 1516
e3d_version = "e3d31"

[database]
exe = "bin/surreal.exe"
port = 51009

[backend]
exe = "bin/aios-database.exe"
port = 51022
config_template = "config/DbOption.factory.toml"
resource_dir = "resource"
schema_root = "schema"
'@

# 把一段配置写成临时目录里的 stack.toml，返回路径。
function New-TestConfig([string]$Text) {
    $dir = New-TestDir 'cfg'
    $path = Join-Path $dir 'stack.toml'
    Write-TestFile $path $Text
    return $path
}
# 在基准配置上换掉一处（找不到要换的那一处就是测试写错了）。
function Edit-Base([string]$Find, [string]$Replace) {
    if ($script:CfgBase.IndexOf($Find) -lt 0) { throw "测试写错了：基准配置里没有「$Find」" }
    return $script:CfgBase.Replace($Find, $Replace)
}
function Assert-ConfigError([string]$Text, [string]$Pattern, [string]$What) {
    $path = New-TestConfig $Text
    [void](Assert-StackError { Get-StackConfig $path } 2 $Pattern $What)
}

Test '写对的：解析得出来，相对路径相对配置所在的目录，没写的用缺省值' {
    $path = New-TestConfig $script:CfgBase
    $root = Split-Path -Parent $path
    $cfg = Get-StackConfig $path
    Assert-Equal $root $cfg.Root '运行目录缺省是配置文件所在的目录'
    Assert-Equal (Join-Path $root 'bin\surreal.exe') $cfg.Database.Exe '相对路径相对运行目录'
    Assert-Equal (Join-Path $root 'data\surrealkv') $cfg.Database.DataDir '数据目录的缺省值'
    Assert-Equal (Join-Path $root 'work\backend\DbOption.toml') $cfg.Backend.ConfigFile '后端配置的位置'
    Assert-Equal (Join-Path $root 'data\rvm-check') $cfg.Backend.RvmCheckDir '「核对」产物目录的缺省值'
    Assert-Equal '127.0.0.1' $cfg.Database.Host '数据库缺省只听本机'
    Assert-Equal 'ALL' $cfg.Project.Mdb 'MDB 的缺省值'
    Assert-Equal 'False/False/False' "$($cfg.LoopbackOnly)/$($cfg.RsServer.Enabled)/$($cfg.Frontend.Enabled)" '没写 [listen]、[rs_server]、[frontend]'
    Assert-Equal '30/300/180/600/90/600' "$($cfg.Timeouts.DatabaseSec)/$($cfg.Timeouts.BackendSec)/$($cfg.Timeouts.RsServerSec)/$($cfg.Timeouts.StorageVersionSec)/$($cfg.Timeouts.FrontendSec)/$($cfg.Timeouts.InitSec)" '超时的缺省值'
    Assert-Equal 600 $cfg.Timeouts.EssentialSec '必备数据超时的缺省值'
    Assert-Equal 0 $cfg.Init.Dbnums.Count '缺省不点名初始化任何库'
    Assert-Equal $false $cfg.Init.AutoNew '缺省不自动初始化新库'
    Assert-Equal 'True/2' "$($cfg.Guard.RequireExeUnderRoot)/$($cfg.Guard.MinDiskFreeGb)" '护栏的缺省值'
    Assert-Equal @('database', 'backend') (Get-ServiceNames $cfg) '只有数据库和后端'
}

Test '数据库版本只接受正式 4.0.2，允许构建元数据' {
    foreach ($v in '4.0.2', 'surrealdb-4.0.2', 'surrealdb-4.0.2+official.2026') {
        Assert-Equal $true (Test-SurrealVersion $v) "支持 $v"
    }
    foreach ($v in '2.1.4', '4.0.20', '14.0.2', '4.0.2-alpha.1', '4.0.2+', 'unknown-4.0.2') {
        Assert-Equal $false (Test-SurrealVersion $v) "拒绝 $v"
    }
}

Test '数据库目录只接收新目录、空目录和现有 SurrealKV 目录' {
    $dir = Join-Path (New-TestDir 'db') 'surrealkv'
    Assert-Equal $true (Test-SurrealKvDirectory $dir) '新目录'
    New-Dir $dir
    Assert-Equal $true (Test-SurrealKvDirectory $dir) '空目录'
    Write-TestFile (Join-Path $dir '.unknown') 'unknown'
    Assert-Equal $false (Test-SurrealKvDirectory $dir) '拒绝未知非空目录'
    Remove-Item -LiteralPath (Join-Path $dir '.unknown') -Force
    foreach ($name in 'wal', 'manifest', 'sstables', 'vlog') { New-Dir (Join-Path $dir $name) }
    Write-TestFile (Join-Path $dir 'LOCK') ''
    Assert-Equal $true (Test-SurrealKvDirectory $dir) '现有 SurrealKV 目录可重启'
    Assert-Equal $false (Test-SurrealKvDirectory (Join-Path $dir 'ams-8009/new')) '保留原生产目录'
    if ($env:OS -ne 'Windows_NT') {
        $alias = Join-Path (Split-Path -Parent $dir) 'alias'
        $null = New-Item -ItemType SymbolicLink -Path $alias -Target $dir
        Assert-Equal $false (Test-SurrealKvDirectory (Join-Path $alias 'new')) '拒绝上层目录软链'
        $link = Join-Path $dir 'broken'
        $null = New-Item -ItemType SymbolicLink -Path $link -Target (Join-Path $dir 'missing')
        Assert-Equal $false (Test-SurrealKvDirectory $dir) '不接受库内断链'
        Remove-Item -LiteralPath $link -Force
    }
    Write-TestFile (Join-Path $dir 'CURRENT') 'MANIFEST'
    Assert-Equal $false (Test-SurrealKvDirectory (Join-Path $dir 'new')) '旧库下不创建新目录'
    Assert-Equal $false (Test-SurrealKvDirectory $dir) '拒绝旧 RocksDB 目录'
}

Test '数据库启动说明不允许额外环境变量替换凭据或目录' {
    foreach ($key in 'SURREAL_USER', 'SURREAL_PASS', 'SURREAL_PATH') {
        Assert-ConfigError ($script:CfgBase + "`n[database.env]`n$key = `"x`"`n") $key "拒绝 $key"
    }
}

Test '数据库健康检查要求版本及就绪检查都通过' {
    $cfg = Get-StackConfig (New-TestConfig $script:CfgBase)
    function Invoke-StackHttp($Method, $Url, $BodyJson, $TimeoutSec) {
        if ($Url.EndsWith('/version')) { return @{ Ok = $true; Status = 200; Body = $version } }
        if ($Url.EndsWith('/health')) { return @{ Ok = ($health -eq 200); Status = $health; Error = '' } }
        throw "非预期的数据库检查：$Url"
    }
    $version = 'surrealdb-4.0.2'
    $health = 200
    Assert-Equal $true (Test-ServiceHealth $cfg 'database').Ok '版本和健康检查通过'
    $health = 503
    Assert-Equal $false (Test-ServiceHealth $cfg 'database').Ok '版本匹配但服务未就绪'
    $health = 200
    $version = 'surrealdb-4.0.20'
    Assert-Equal $false (Test-ServiceHealth $cfg 'database').Ok '版本不符'
}

Test '[init] on_node_generate：不写 = 关，写 true = 开，带引号报错' {
    Assert-Equal $false (Get-StackConfig (New-TestConfig $script:CfgBase)).Init.OnNodeGenerate '不写 = 关，和后端自己的缺省一样'
    Assert-Equal $true (Get-StackConfig (New-TestConfig ($script:CfgBase + "`n[init]`non_node_generate = true`n"))).Init.OnNodeGenerate '写 true = 开'
    Assert-ConfigError ($script:CfgBase + "`n[init]`non_node_generate = `"true`"`n") '要写 true 或 false' '带了引号'
}

Test '写对的：BOM、CRLF、行尾注释、单引号里的反斜杠路径、一行写完的数组都认' {
    $text = [string][char]0xFEFF + ($script:CfgBase -replace "`r?`n", "`r`n")
    $text = $text.Replace('e3d_root = "D:/e3d"', "e3d_root = 'D:\AVEVA\Projects'   # 工程根目录")
    $text += "`r`n[init]`r`ndbnums = [7997, 8000]   # 点名`r`n`r`n[rs_server]`r`nexe = `"bin/rs-server.exe`"`r`nport = 51098`r`ntemplate_dir = `"rs-server`"`r`n"
    $cfg = Get-StackConfig (New-TestConfig $text)
    Assert-Equal 'D:\AVEVA\Projects' $cfg.Project.E3dRoot '单引号里的反斜杠原样'
    Assert-Equal @(7997, 8000) @($cfg.Init.Dbnums) '数组'
    Assert-Equal @('database', 'backend', 'rs_server') (Get-ServiceNames $cfg) '有 [rs_server] 这一节就算启用'
    Assert-Equal $true $cfg.RsServer.WaitStorageVersion '缺省等库版本'
}

Test '写错的：键名、节名拼错——报错并指出行号' {
    Assert-ConfigError (Edit-Base 'port = 51009' 'prot = 51009') '第 9 行.*不认识的键「prot」' '键名拼错'
    Assert-ConfigError (Edit-Base '[database]' '[databse]') '第 7 行.*不认识「databse」' '节名拼错'
    Assert-ConfigError ($script:CfgBase + "`n[backend.extra]`nx = 1`n") '不认识的键「extra」' '不认识的子节'
}

Test '写错的：类型不对、忘了引号、取值不在范围里——报错并指出行号' {
    Assert-ConfigError (Edit-Base 'port = 51022' 'port = "51022"') '第 13 行.*要写整数' '端口带了引号'
    Assert-ConfigError (Edit-Base 'name = "Sample"' 'name = Sample') '第 3 行.*不认识的值' '字符串忘了引号'
    Assert-ConfigError (Edit-Base 'e3d_version = "e3d31"' 'e3d_version = "e3d99"') '第 5 行.*只能是 e3d31 或 e3d210' 'E3D 版本写成别的'
    Assert-ConfigError (Edit-Base 'code = 1516' 'code = "1516"') '第 4 行.*要写整数' '项目编码带了引号'
    Assert-ConfigError ($script:CfgBase + "`n[init]`ndbnums = [7997, `"8000`"]`n") '要写整数' '数组里混了字符串'
    Assert-ConfigError ($script:CfgBase + "`n[timeouts]`nbackend_sec = 0`n") '第 18 行.*不小于 1' '超时写成 0'
    Assert-ConfigError ($script:CfgBase + "`n[listen]`nloopback_only = `"true`"`n") '要写 true 或 false' '布尔值带了引号'
}

Test '写错的：同一个键写两次、双引号里写反斜杠、多行数组、行内表——都不认' {
    Assert-ConfigError (Edit-Base 'port = 51009' "port = 51009`nport = 51010") '第 10 行.*「port」写了两次' '同一个键写两次'
    Assert-ConfigError (Edit-Base 'e3d_root = "D:/e3d"' 'e3d_root = "D:\AVEVA\Projects"') '第 2 行.*不认识的转义.*正斜杠' '双引号里的反斜杠路径'
    Assert-ConfigError ($script:CfgBase + "`n[init]`ndbnums = [7997,`n  8000]`n") '数组要写在一行里' '多行数组'
    Assert-ConfigError ($script:CfgBase + "`n[guard]`nx = { a = 1 }`n") '不支持行内表' '行内表'
    Assert-ConfigError ($script:CfgBase + "`nbackend.port = 1`n") '不支持带点的键' '带点的键'
    Assert-ConfigError (Edit-Base 'name = "Sample"' 'name = "Sample" extra') '第 3 行.*值后面多出了' '值后面多了东西'
}

Test '写错的：少了必填项、空文件、找不到文件' {
    Assert-ConfigError (Edit-Base "code = 1516`n" '') '\[project\] 缺必填项「code」' '少了项目编码'
    Assert-ConfigError (Edit-Base "config_template = `"config/DbOption.factory.toml`"`n" '') '\[backend\] 缺必填项「config_template」' '少了后端配置模板'
    Assert-ConfigError '' '缺必填项' '空文件'
    [void](Assert-StackError { Get-StackConfig (Join-Path (New-TestDir 'nofile') 'stack.toml') } 2 '找不到配置文件' '找不到文件')
    Assert-ConfigError ($script:CfgBase + "`n[rs_server]`nport = 51098`n") '\[rs_server\] 缺必填项「exe」' 'rs-server 启用了却没写程序'
    Assert-ConfigError ($script:CfgBase + "`n[frontend]`nkind = `"apache`"`nroot = `"www`"`nport = 51100`n") '只能是 nginx.*或 vite-dev' '前端形态写成别的'
    Assert-ConfigError ($script:CfgBase + "`n[frontend]`nkind = `"nginx`"`nroot = `"www`"`nport = 51100`n") '缺必填项「exe」' 'nginx 形态没写 nginx.exe'
}

Test '写错的：口令类的东西不许放进环境变量和 config_set；env 写成一个值不悄悄忽略' {
    Assert-ConfigError ($script:CfgBase + "`n[backend.env]`nDB_PASSWORD = `"x`"`n") '不要放口令类的环境变量' '环境变量里放口令'
    Assert-ConfigError ($script:CfgBase + "`n[backend.env]`nAPI_TOKEN = `"x`"`n") '不要放口令类的环境变量' '环境变量里放令牌'
    Assert-ConfigError ($script:CfgBase + "`n[backend.config_set]`nv_password = `"x`"`n") '不要放账号口令类的键' 'config_set 里放口令'
    Assert-ConfigError (Edit-Base 'schema_root = "schema"' "schema_root = `"schema`"`nenv = `"AIOS_X=1`"") '应当是单独的一节' 'env 写成了一个字符串'
    Assert-ConfigError ($script:CfgBase + "`n[backend.env]`n1BAD = `"x`"`n") '环境变量名「1BAD」不合法' '环境变量名不合法'
}

Test '前端两种形态、rs-server 的可选项都解析得出来' {
    $text = $script:CfgBase + @'

[rs_server]
exe = "bin/rs-server.exe"
port = 51098
template_dir = "rs-server"
wait_storage_version = false
public_url = "http://host.example.invalid:51098/"
cors_origins = ["http://a.example.invalid:8080"]

[frontend]
kind = "nginx"
exe = "bin/nginx/nginx.exe"
root = "www"
port = 51100

[listen]
loopback_only = true

[guard]
protect_ports = [8009, 8022]
'@
    $cfg = Get-StackConfig (New-TestConfig $text)
    Assert-Equal @('database', 'backend', 'rs_server', 'frontend') (Get-ServiceNames $cfg) '四个服务'
    Assert-Equal 'nginx' $cfg.Frontend.Kind '前端形态'
    Assert-Equal $false $cfg.RsServer.WaitStorageVersion '不等库版本'
    Assert-Equal 'http://host.example.invalid:51098' $cfg.RsServer.PublicUrl '末尾的斜杠去掉了'
    Assert-Equal 'http://host.example.invalid:51098' (Get-RsServerPublicUrl $cfg) '浏览器访问 rs-server 用配置里给的地址'
    Assert-Equal '127.0.0.1' (Get-BackendBindHost $cfg) '只许本机时后端听回环'
    Assert-Equal @(8009, 8022) @($cfg.Guard.ProtectPorts) '受保护端口'
    $origins = Get-RsServerCorsOrigins $cfg
    Assert-True ($origins -contains 'http://a.example.invalid:8080') '额外的跨域来源带上了'
    Assert-True ($origins -contains 'http://127.0.0.1:51100') '前端的地址在跨域白名单里'
    Assert-ConfigError ($text.Replace('cors_origins = ["http://a.example.invalid:8080"]', 'cors_origins = ["a.example.invalid/path"]')) 'cors_origins 里每一项要写成' '跨域来源写得不对'
}

Test '数据库内存硬上限：[database] memory_limit_mb 缺省 2048，可改、0 = 不设，负数或非整数报错' {
    Assert-Equal 2048 (Get-StackConfig (New-TestConfig $script:CfgBase)).Database.MemoryLimitMb '缺省 2048 MB'
    Assert-Equal 3072 (Get-StackConfig (New-TestConfig (Edit-Base 'port = 51009' "port = 51009`nmemory_limit_mb = 3072"))).Database.MemoryLimitMb '可以改'
    Assert-Equal 0 (Get-StackConfig (New-TestConfig (Edit-Base 'port = 51009' "port = 51009`nmemory_limit_mb = 0"))).Database.MemoryLimitMb '0 = 不设上限'
    Assert-ConfigError (Edit-Base 'port = 51009' "port = 51009`nmemory_limit_mb = -1") '不能是负数' '负数'
    Assert-ConfigError (Edit-Base 'port = 51009' "port = 51009`nmemory_limit_mb = `"2G`"") '要写整数' '写成字符串'
}

Test '数据库连接信息：[database] 可配 host / user / password' {
    $text = Edit-Base 'port = 51009' "host = `"10.0.0.12`"`nport = 51009`nuser = `"ops`"`npassword = `"p@ss123`""
    $cfg = Get-StackConfig (New-TestConfig $text)
    Assert-Equal '10.0.0.12' $cfg.Database.Host '数据库 IP'
    Assert-Equal 'ops' $cfg.Database.User '数据库用户名'
    Assert-Equal 'p@ss123' $cfg.Database.Password '数据库密码'
    Assert-ConfigError (Edit-Base 'port = 51009' "port = 51009`nuser = 123") '带引号的字符串' '[database] user 类型不对'
    Assert-True (-not (Test-IsManagedDatabase $cfg)) '远端 IP 不在本机启动本地数据库'
    Assert-Equal @('backend') (Get-ServiceNames $cfg) '远端数据库时不把 database 算作本机启停服务'
}

Test '[project] dir 可选文件夹名：解析、同步到后端 project_name 并拒绝斜杠与 ..' {
    $text = Edit-Base 'name = "Sample"' "name = `"Sample`"`ndir = `"AMS_SUB`""
    $cfg = Get-StackConfig (New-TestConfig $text)
    Assert-Equal 'AMS_SUB' $cfg.Project.Dir '[project] dir'
    Assert-Equal 'AMS_SUB' $cfg.Project.FolderName '实际目录名取 dir'
    $keys = Get-BackendConfigKeys $cfg
    Assert-Equal 'Sample' $keys['project_name'] '后端 project_name 优先取工程名'
    Assert-Equal 'AMS_SUB' $keys['project_folder'] '后端单独接收目录名'
    foreach ($replacement in @('dir = "  "', '')) {
        $default = Get-StackConfig (New-TestConfig ($text.Replace('dir = "AMS_SUB"', $replacement)))
        Assert-Equal 'Sample' $default.Project.FolderName '目录为空或缺失时使用工程名'
    }
    foreach ($replacement in @('name = "  "', '')) {
        $fallback = Get-StackConfig (New-TestConfig ($text.Replace('name = "Sample"', $replacement)))
        Assert-Equal 'AMS_SUB' (Get-BackendConfigKeys $fallback)['project_name'] '名称为空或缺失时回退到目录名'
    }
    Assert-ConfigError (Edit-Base 'name = "Sample"' "name = `"Sample`"`ndir = `"sub/bad`"") '只能是一段文件夹名字' '[project] dir 含斜杠'
    Assert-ConfigError (Edit-Base 'name = "Sample"' "name = `"Sample`"`ndir = `"..`"") '只能是一段文件夹名字' '[project] dir 为 ..'
}

Test 'rs-server 接口与数据库扩展字段：[rs_server] 可配 plat_* / puhua_database_* / mysql_* 且校验类型' {
    $text = $script:CfgBase + @'

[rs_server]
exe = "bin/rs-server.exe"
port = 51098
template_dir = "rs-server"
plat_url = "  http://plat.example.invalid:8080/  "
plat_ukey = "ukey-sample-token"
puhua_database_ip = "10.0.0.10"
puhua_database_port = "3306"
puhua_database_user = "phuser"
puhua_database_password = "phpass-sample"
mysql_ip = "10.0.0.11"
mysql_port = "3307"
mysql_user = "myuser"
mysql_password = "mypass-sample"
'@
    $cfg = Get-StackConfig (New-TestConfig $text)
    Assert-Equal 'http://plat.example.invalid:8080' $cfg.RsServer.PlatUrl 'plat_url 去首尾空白与末尾斜杠'
    Assert-Equal 'ukey-sample-token' $cfg.RsServer.PlatUkey 'plat_ukey 原样保留'
    Assert-Equal '10.0.0.10' $cfg.RsServer.PuhuaDatabaseIp 'puhua_database_ip'
    Assert-Equal '3306' $cfg.RsServer.PuhuaDatabasePort 'puhua_database_port'
    Assert-Equal 'phuser' $cfg.RsServer.PuhuaDatabaseUser 'puhua_database_user'
    Assert-Equal 'phpass-sample' $cfg.RsServer.PuhuaDatabasePassword 'puhua_database_password'
    Assert-Equal '10.0.0.11' $cfg.RsServer.MysqlIp 'mysql_ip'
    Assert-Equal '3307' $cfg.RsServer.MysqlPort 'mysql_port'
    Assert-Equal 'myuser' $cfg.RsServer.MysqlUser 'mysql_user'
    Assert-Equal 'mypass-sample' $cfg.RsServer.MysqlPassword 'mysql_password'
    Assert-ConfigError ($text.Replace('mysql_port = "3307"', 'mysql_port = 3307')) '带引号的字符串' '[rs_server] mysql_port 类型不对'
    Assert-ConfigError ($text.Replace('plat_url = "  http://plat.example.invalid:8080/  "', 'plat_url = 123')) '带引号的字符串' '[rs_server] plat_url 类型不对'
}
