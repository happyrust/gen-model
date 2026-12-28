# 生成配置：后端配置「只改指定的键」、账号口令两行一字不动；rs-server 的配置清空该清空的；nginx 的配置路由对。
# 用一份假的模板（不是真的出厂模板，里面的「口令」是摆样子的字样）。

$script:GenSaid = New-Object System.Collections.ArrayList
function Say([string]$Text = '', [string]$Color = '') { [void]$script:GenSaid.Add($Text) }

$script:GenTemplate = @'
# 假的后端配置模板，只给测试用。
project_path = "D:/old/path"   # 工程根目录
project_name = "OldName"
project_code = "0000"
surreal_ns = "0000"
mdb_name = "OLD"
e3d_version = "e3d210"
v_ip = "localhost"
v_port = "8009"
v_user = "fixture-user"
v_password = "fixture-not-a-real-secret"
http_api_addr = "0.0.0.0:9099"
server_release_ip = "0.0.0.0:9099"
ip = "mysql.example.invalid"
port = "3306"
user = "fixture-mysql-user"
password = "fixture-not-a-real-secret-2"
puhua_database_ip = "puhua.example.invalid"
puhua_database_user = "fixture-puhua-user"
puhua_database_password = "fixture-not-a-real-secret-3"
plat_url = "http://platform.example.invalid"
gen_model = false
other_number = 42   # 行尾注释要留着

[some_table]
keep = "as is"
'@

# 摆一个假的安装目录：配置、模板、两份函数脚本。返回 @{ Root; Config }
function New-GenRoot([string]$Extra = '') {
    $root = New-TestDir 'gen'
    Write-TestFile (Join-Path $root 'config\DbOption.factory.toml') $script:GenTemplate
    Write-TestFile (Join-Path $root 'resource\surreal\common.surql') '-- 假的函数脚本'
    Write-TestFile (Join-Path $root 'rs-server\resource\surreal\common.surql') '-- 假的函数脚本'
    Write-TestFile (Join-Path $root 'rs-server\assets\metadata\index.html') '<html></html>'
    Write-TestFile (Join-Path $root 'stack.toml') (@'
[project]
e3d_root = "e3d"
name = "Sample"
code = 1516
e3d_version = "e3d31"
mdb = "ALL"

[database]
exe = "bin/surreal.exe"
port = 51009

[backend]
exe = "bin/aios-database.exe"
port = 51022
config_template = "config/DbOption.factory.toml"
resource_dir = "resource"
schema_root = "schema"

[rs_server]
exe = "bin/rs-server.exe"
port = 51098
template_dir = "rs-server"

[frontend]
kind = "nginx"
exe = "bin/nginx/nginx.exe"
root = "www"
port = 51100
'@ + "`n" + $Extra)
    return @{ Root = $root; Config = (Join-Path $root 'stack.toml') }
}
function Read-Lines([string]$Path) { return @([System.IO.File]::ReadAllLines($Path, [System.Text.Encoding]::UTF8)) }
function Get-Line($Lines, [string]$Key) { return @($Lines | Where-Object { $_ -match ('^' + [regex]::Escape($Key) + '\s*=') })[0] }

Test '完整包空密码模板只为新本地库生成独立密码，两个服务复用且不输出' {
    $script:GenSaid.Clear()
    $previous = ''
    foreach ($n in 1, 2) {
        $fixture = New-GenRoot
        $cfg = Get-StackConfig $fixture.Config
        Write-TestFile $cfg.Backend.ConfigTemplate ($script:GenTemplate.Replace('fixture-not-a-real-secret"', '"'))
        Initialize-BackendFiles $cfg
        $secret = Get-TomlTopLevelText $cfg.Backend.ConfigFile 'v_password'
        Assert-True ($secret -match '^[a-f0-9]{64}$' -and $previous -ne $secret) '新站点密码随机'
        Initialize-BackendFiles $cfg
        Initialize-RsServerFiles $cfg
        Assert-True ($secret -eq (Get-TomlTopLevelText $cfg.Backend.ConfigFile 'v_password')) '配置重用'
        Assert-True ($secret -eq (Get-TomlTopLevelText (Join-Path $cfg.RsServer.WorkDir 'DbOption.toml') 'v_password')) '两服务一致'
        Assert-True (-not (($script:GenSaid -join ' ') -match $secret)) '密码不写日志'
        $previous = $secret
    }
}

Test '已有库缺少原配置时禁止重置密码，外部库不生成密码' {
    $fixture = New-GenRoot
    $cfg = Get-StackConfig $fixture.Config
    Write-TestFile $cfg.Backend.ConfigTemplate ($script:GenTemplate.Replace('fixture-not-a-real-secret"', '"'))
    Write-TestFile (Join-Path $cfg.Database.DataDir 'CURRENT') 'existing'
    [void](Assert-StackError { Initialize-BackendFiles $cfg } 2 '已有数据库')
    $cfg.Database.Enabled = $false
    Initialize-BackendFiles $cfg
    Assert-True (!(Get-TomlTopLevelText $cfg.Backend.ConfigFile 'v_password')) '不改外部库凭据'
}

Test '平台令牌只交给实际启动的 rs-server' {
    $fixture = New-GenRoot
    $cfg = Get-StackConfig $fixture.Config
    $cfg.RsServer.PlatUkey = New-StackSecret
    Assert-True (!(Get-ServiceSpec $cfg 'rs_server').Env['RS_SERVER_PLAT_UKEY']) '预览不带令牌'
    Assert-True ((Get-ServiceSpec $cfg 'rs_server' -WithSecrets).Env['RS_SERVER_PLAT_UKEY'] -eq $cfg.RsServer.PlatUkey) '启动参数传递'
    Assert-True (!(Get-ServiceSpec $cfg 'frontend').Env['RS_SERVER_PLAT_UKEY']) '前端不带令牌'
}


Test '受信登录密钥只在目标服务实际启动时传递' {
    $fixture = New-GenRoot
    $cfg = Get-StackConfig $fixture.Config
    Initialize-BackendFiles $cfg
    $beforeTicket = $env:PLANT_SITE_TICKET_SECRET
    $beforeProof = $env:PLANT_FORWARD_PROXY_SECRET
    try {
        $env:PLANT_SITE_TICKET_SECRET = New-StackSecret
        $env:PLANT_FORWARD_PROXY_SECRET = New-StackSecret
        foreach ($svc in 'backend','rs_server','frontend','database') {
            $preview = Get-ServiceSpec $cfg $svc
            $live = Get-ServiceSpec $cfg $svc -WithSecrets
            foreach ($key in 'PLANT_SITE_TICKET_SECRET','PLANT_FORWARD_PROXY_SECRET') {
                Assert-True (!$preview.Env[$key] -and !$preview.SetEnv[$key] -and !$live.SetEnv[$key]) "$svc 的展示数据不带 $key"
                if ($svc -eq 'rs_server' -or ($svc -eq 'backend' -and $key -eq 'PLANT_SITE_TICKET_SECRET')) {
                    Assert-True ($live.Env[$key] -eq [Environment]::GetEnvironmentVariable($key)) "$svc 启动时拿到 $key"
                } else {
                    Assert-True (!$live.Env[$key]) "$svc 不接收 $key"
                }
            }
        }
        $cfg.Frontend.Env['PLANT_FORWARD_PROXY_SECRET'] = New-StackSecret
        [void](Assert-StackError { Get-ServiceSpec $cfg 'frontend' } 2 '不要写入部署配置')
    } finally {
        $env:PLANT_SITE_TICKET_SECRET = $beforeTicket
        $env:PLANT_FORWARD_PROXY_SECRET = $beforeProof
    }
}

Test '后端配置：只改入口管的键，账号口令两行和别的行一字不动' {
    $script:GenSaid.Clear()
    $env0 = New-GenRoot
    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    $template = @($script:GenTemplate -split "`r?`n")
    $made = Read-Lines $cfg.Backend.ConfigFile
    # 账号口令：逐字相同
    Assert-Equal (Get-Line $template 'v_user') (Get-Line $made 'v_user') 'v_user 一字不动'
    Assert-Equal (Get-Line $template 'v_password') (Get-Line $made 'v_password') 'v_password 一字不动'
    foreach ($key in 'user', 'password', 'puhua_database_user', 'puhua_database_password', 'ip', 'plat_url', 'gen_model') {
        Assert-Equal (Get-Line $template $key) (Get-Line $made $key) "$key 一字不动（后端这份配置里入口不碰它）"
    }
    Assert-Equal 'other_number = 42   # 行尾注释要留着' (Get-Line $made 'other_number') '不归入口管的键原样'
    Assert-True (@($made) -contains 'keep = "as is"') '别的节原样'
    # 入口管的键：换成了配置里的值；原来带引号的数字继续带引号；行尾注释留着
    $e3d = (Join-Path $env0.Root 'e3d').Replace('\', '/')
    Assert-Equal "project_path = `"$e3d`"   # 工程根目录" (Get-Line $made 'project_path') '工程根目录换了，行尾注释留着'
    Assert-Equal 'project_name = "Sample"' (Get-Line $made 'project_name') '项目名'
    Assert-Equal 'project_code = "1516"' (Get-Line $made 'project_code') '项目编码：模板里带引号，就继续带引号'
    Assert-Equal 'surreal_ns = "1516"' (Get-Line $made 'surreal_ns') '命名空间'
    Assert-Equal 'mdb_name = "ALL"' (Get-Line $made 'mdb_name') 'MDB'
    Assert-Equal 'e3d_version = "e3d31"' (Get-Line $made 'e3d_version') 'E3D 版本'
    Assert-Equal 'v_ip = "127.0.0.1"' (Get-Line $made 'v_ip') '数据库地址'
    Assert-Equal 'v_port = "51009"' (Get-Line $made 'v_port') '数据库端口'
    Assert-Equal 'http_api_addr = "0.0.0.0:51022"' (Get-Line $made 'http_api_addr') '后端监听地址'
    Assert-Equal 'server_release_ip = "0.0.0.0:51022"' (Get-Line $made 'server_release_ip') '后端发布地址'
    Assert-Equal 'store_mode = "rocksdb"' (Get-Line $made 'store_mode') '模板里没有的键：插进去'
    Assert-Equal 'auto_initialize_new_dbnums = false' (Get-Line $made 'auto_initialize_new_dbnums') '启动时不自动初始化'
    Assert-Equal 'node_generate_data_ingest = false' (Get-Line $made 'node_generate_data_ingest') 'stack.toml 没写 on_node_generate：节点缺数据时不带出入库'
    $rvm = (Join-Path $env0.Root 'data\rvm-check')
    Assert-True (@($made) -contains '[rvm_check]') '加了 [rvm_check] 一节'
    Assert-Equal "work_dir = '$rvm'" (Get-Line $made 'work_dir') '「核对」的产物目录'
    # 模板里的每一行，要么原样在生成的文件里，要么是入口管的那几个键
    $managed = 'project_path', 'project_name', 'project_code', 'surreal_ns', 'mdb_name', 'e3d_version', 'v_ip', 'v_port', 'http_api_addr', 'server_release_ip'
    foreach ($line in $template) {
        $isManaged = $false
        foreach ($key in $managed) { if ($line -match ('^' + $key + '\s*=')) { $isManaged = $true } }
        if (-not $isManaged) { Assert-True (@($made) -ccontains $line) "模板里的这一行原样在：$line" }
    }
    Assert-Equal ($template.Count + 8) $made.Count '多出来的行：开头一行说明、四个新键、一个空行、[rvm_check] 一节两行'
    Assert-True (Test-Path -LiteralPath (Join-Path $cfg.Backend.WorkDir 'resource\surreal\common.surql')) '函数脚本拷进了后端的工作目录'
}

Test '后端的工作目录：resource 根下的配置表（PBS 重建要的 ssc_level.xlsx、专业分类.xlsx）跟函数脚本一起拷过去；表换了再起会重拷' {
    $script:GenSaid.Clear()
    $env0 = New-GenRoot
    Write-TestFile (Join-Path $env0.Root 'resource\ssc_level.xlsx') 'fake ssc_level table'
    Write-TestFile (Join-Path $env0.Root 'resource\专业分类.xlsx') 'fake major table'
    Write-TestFile (Join-Path $env0.Root 'resource\notes.txt') 'not a table'
    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    $tables = Join-Path $cfg.Backend.WorkDir 'resource'
    foreach ($name in 'ssc_level.xlsx', '专业分类.xlsx') {
        $copied = Join-Path $tables $name
        Assert-True (Test-Path -LiteralPath $copied -PathType Leaf) "$name 拷进了后端的工作目录"
        Assert-Equal ([System.IO.File]::ReadAllText((Join-Path $env0.Root "resource\$name"))) ([System.IO.File]::ReadAllText($copied)) "$name 和包里的一样"
    }
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $tables 'notes.txt'))) '不是表格的不拷'

    Write-TestFile (Join-Path $env0.Root 'resource\ssc_level.xlsx') 'fake ssc_level table, newer release'
    Initialize-BackendFiles $cfg
    Assert-Equal 'fake ssc_level table, newer release' ([System.IO.File]::ReadAllText((Join-Path $tables 'ssc_level.xlsx'))) '包里的表换了：再起一次就是新的'
}

Test '后端配置：[init] on_node_generate 写成 node_generate_data_ingest；早先生成、没有这个键的配置只在要开时提醒' {
    # 安装包的写法：写开
    $script:GenSaid.Clear()
    $env1 = New-GenRoot "[init]`non_node_generate = true"
    $cfg1 = Get-StackConfig $env1.Config
    Assert-True $cfg1.Init.OnNodeGenerate '读到了 [init] on_node_generate = true'
    Initialize-BackendFiles $cfg1
    Assert-Equal 'node_generate_data_ingest = true' (Get-Line (Read-Lines $cfg1.Backend.ConfigFile) 'node_generate_data_ingest') '写开'

    # 早先的入口生成的后端配置里没有这个键：stack.toml 也没写（= 关）时对得上，不提醒
    $env2 = New-GenRoot
    $cfg2 = Get-StackConfig $env2.Config
    Initialize-BackendFiles $cfg2
    $kept = @(Read-Lines $cfg2.Backend.ConfigFile | Where-Object { $_ -notmatch '^node_generate_data_ingest\s*=' })
    [System.IO.File]::WriteAllText($cfg2.Backend.ConfigFile, ($kept -join "`n"))
    $script:GenSaid.Clear()
    Initialize-BackendFiles $cfg2
    Assert-NotMatch ($script:GenSaid -join "`n") 'node_generate_data_ingest' '没有这个键、stack.toml 也是关：不提醒'

    # 同一份后端配置，stack.toml 改成开：提醒，并给出只改这一行的办法；后端配置不替人改
    $before = [System.IO.File]::ReadAllText($cfg2.Backend.ConfigFile)
    Write-TestFile $env2.Config ([System.IO.File]::ReadAllText($env2.Config) + "`n[init]`non_node_generate = true`n")
    $script:GenSaid.Clear()
    Initialize-BackendFiles (Get-StackConfig $env2.Config)
    $said = $script:GenSaid -join "`n"
    Assert-Match $said 'node_generate_data_ingest：stack\.toml 要的是「True」，后端配置里是「（没有这个键）」' '提醒了这一键'
    Assert-Match $said '只想改「节点缺数据时先解析保存」这一项.*node_generate_data_ingest 改成 true' '给了只改这一行的办法'
    Assert-Equal $before ([System.IO.File]::ReadAllText($cfg2.Backend.ConfigFile)) '后端配置还是原来那份'
}

Test '后端配置：只生成一次；stack.toml 后来改了只提醒不覆盖；库地址对不上不起；模板多出来的键会说' {
    $script:GenSaid.Clear()
    $env0 = New-GenRoot
    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    $first = [System.IO.File]::ReadAllText($cfg.Backend.ConfigFile)
    $script:GenSaid.Clear()
    Initialize-BackendFiles $cfg
    Assert-Equal $first ([System.IO.File]::ReadAllText($cfg.Backend.ConfigFile)) '再来一次：文件没变'
    Assert-NotMatch ($script:GenSaid -join "`n") '注意' '配置没变的时候不提醒'

    # stack.toml 里把项目名改了：提醒，但不替人改
    $text = [System.IO.File]::ReadAllText($env0.Config).Replace('name = "Sample"', 'name = "Other"')
    Write-TestFile $env0.Config $text
    $script:GenSaid.Clear()
    Initialize-BackendFiles (Get-StackConfig $env0.Config)
    Assert-Equal $first ([System.IO.File]::ReadAllText($cfg.Backend.ConfigFile)) '改了项目名：后端配置还是原来那份'
    Assert-Match ($script:GenSaid -join "`n") 'project_name：stack\.toml 要的是「Other」，后端配置里是「Sample」' '提醒了哪个键不一样'

    # 数据库端口改了：两边连的不是同一个库，不起
    Write-TestFile $env0.Config ($text.Replace('port = 51009', 'port = 51010'))
    [void](Assert-StackError { Initialize-BackendFiles (Get-StackConfig $env0.Config) } 2 '两边不一致，不起后端' '数据库端口对不上')

    # 新一版模板里多了一个键：说出键名
    Write-TestFile $env0.Config ([System.IO.File]::ReadAllText($env0.Config).Replace('port = 51010', 'port = 51009').Replace('name = "Other"', 'name = "Sample"'))
    Write-TestFile (Join-Path $env0.Root 'config\DbOption.factory.toml') ($script:GenTemplate.Replace('gen_model = false', "gen_model = false`nbrand_new_key = 1"))
    $script:GenSaid.Clear()
    Initialize-BackendFiles (Get-StackConfig $env0.Config)
    Assert-Match ($script:GenSaid -join "`n") '现有的后端配置里没有：brand_new_key' '说出了模板里多出来的键'
    Assert-Equal $first ([System.IO.File]::ReadAllText($cfg.Backend.ConfigFile)) '但没有替人改'
}

Test 'rs-server 的配置：库地址、账号照后端那份；MySQL 和平台几项清空；[rvm_check] 不带过去' {
    $script:GenSaid.Clear()
    $env0 = New-GenRoot
    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg
    $backend = Read-Lines $cfg.Backend.ConfigFile
    $rs = Read-Lines (Join-Path $cfg.RsServer.WorkDir 'DbOption.toml')
    foreach ($key in 'v_ip', 'v_port', 'v_user', 'v_password', 'surreal_ns', 'project_name', 'project_code') {
        Assert-Equal (Get-Line $backend $key) (Get-Line $rs $key) "$key 和后端那份逐字相同"
    }
    foreach ($key in 'ip', 'user', 'password', 'puhua_database_ip', 'puhua_database_user', 'puhua_database_password', 'plat_url') {
        Assert-Equal "$key = `"`"" (Get-Line $rs $key) "$key 清空了"
    }
    Assert-Equal 'server_release_ip = "0.0.0.0:51098"' (Get-Line $rs 'server_release_ip') '它自己的监听地址'
    Assert-Equal 'aios_database_url = "http://127.0.0.1:51022"' (Get-Line $rs 'aios_database_url') '后端的地址'
    Assert-True (-not (@($rs) -contains '[rvm_check]')) '[rvm_check] 一节没有带过去'
    Assert-True (@($rs) -contains 'keep = "as is"') '别的节还在'
    Assert-True (Test-Path -LiteralPath (Join-Path $cfg.RsServer.WorkDir 'resource\surreal\common.surql')) '运行文件拷进了它的运行目录'
    Assert-True (Test-Path -LiteralPath (Join-Path $cfg.RsServer.WorkDir 'assets\metadata\index.html')) '元数据网页拷进去了'
    # 它的环境变量：自动升级关着
    $spec = Get-ServiceSpec $cfg 'rs_server'
    Assert-Equal 'off' $spec.Env['AIOS_STORAGE_VERSION_UPGRADE'] '自动升级关着'
    Assert-Equal 'http://127.0.0.1:51022' $spec.Env['AIOS_DATABASE_URL'] '后端地址经环境变量给它'
}

Test 'rs-server 的房间码脚本：后端是 project_hd 构建时生成尾随 zz_room_code_active.surql 保持 hd 口径，换成 hh 后端时自动清掉' {
    $script:GenSaid.Clear()
    $env0 = New-GenRoot
    $hdText = 'DEFINE FUNCTION fn::room_code($pe:record) { RETURN fn::single_room_code($pe); };'
    $hhText = 'REMOVE FUNCTION fn::room_code; DEFINE FUNCTION fn::room_code($pe:record) { let $uda_room = []; RETURN $uda_room; };'
    foreach ($dir in 'resource\surreal', 'rs-server\resource\surreal') {
        Write-TestFile (Join-Path $env0.Root "$dir\fn_query_room_code.surql") $hdText
        Write-TestFile (Join-Path $env0.Root "$dir\fn_query_room_code_hh.surql") $hhText
    }
    Write-TestFile (Join-Path $env0.Root 'bin\aios-database.exe') 'binary-header 重放内置 hd 版 fn::room_code失败 binary-footer'

    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg

    $rsSurql = Join-Path $cfg.RsServer.WorkDir 'resource\surreal'
    $active = Join-Path $rsSurql 'zz_room_code_active.surql'
    Assert-True (Test-Path -LiteralPath $active -PathType Leaf) 'project_hd 后端下补上了尾随脚本'
    Assert-Equal $hdText ([System.IO.File]::ReadAllText($active, [System.Text.Encoding]::UTF8).Trim()) '尾随脚本内容等于 hd 版'
    $ordered = @(Get-ChildItem -LiteralPath $rsSurql -Filter '*.surql' -File | Sort-Object Name | ForEach-Object { $_.Name })
    Assert-Equal 'zz_room_code_active.surql' $ordered[$ordered.Count - 1] '按文件名升序排在 fn_query_room_code_hh.surql 之后'

    Write-TestFile $cfg.Backend.Exe "aios-project-variant=hh`0重放内置 hd 版 fn::room_code"
    Initialize-RsServerFiles $cfg
    Assert-True (!(Test-Path -LiteralPath $active)) '显式 HH 标记优先于旧版提示文字'
    Write-TestFile $cfg.Backend.Exe "aios-project-variant=hd`0"
    Initialize-RsServerFiles $cfg
    Assert-True (Test-Path -LiteralPath $active) '显式 HD 标记启用房间码脚本'

    # 换成不带 hd 标记的后端再初始化：尾随脚本被清理，恢复 hh 最后生效
    Write-TestFile (Join-Path $env0.Root 'bin\aios-database.exe') 'binary-header project_hh build binary-footer'
    Initialize-RsServerFiles $cfg
    Assert-True (-not (Test-Path -LiteralPath $active)) 'project_hh 后端下移除了尾随脚本'
}

Test '数据库配置写入：stack.toml 的 host / user / password 会写进后端和 rs-server DbOption.toml 且不打印密码' {
    $script:GenSaid.Clear()
    $env0 = New-GenRoot ''
    $raw = [System.IO.File]::ReadAllText($env0.Config).Replace('port = 51009', "host = `"192.168.10.9`"`nport = 51009`nuser = `"dbops`"`npassword = `"topsecret-pw`"")
    Write-TestFile $env0.Config $raw
    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg
    $be = Read-Lines $cfg.Backend.ConfigFile
    $rs = Read-Lines (Join-Path $cfg.RsServer.WorkDir 'DbOption.toml')
    Assert-Equal 'v_ip = "192.168.10.9"' (Get-Line $be 'v_ip') '后端 v_ip 写入'
    Assert-Equal 'v_user = "dbops"' (Get-Line $be 'v_user') '后端 v_user 写入'
    Assert-Equal 'v_password = "topsecret-pw"' (Get-Line $be 'v_password') '后端 v_password 写入'
    Assert-Equal 'v_ip = "192.168.10.9"' (Get-Line $rs 'v_ip') 'rs-server v_ip 写入'
    Assert-Equal 'v_user = "dbops"' (Get-Line $rs 'v_user') 'rs-server v_user 写入'
    Assert-Equal 'v_password = "topsecret-pw"' (Get-Line $rs 'v_password') 'rs-server v_password 写入'
    $script:GenSaid.Clear()
    [void](Invoke-ShowConfig $cfg)
    $out = $script:GenSaid -join "`n"
    Assert-Match $out 'dbops' 'stack config 显示用户名'
    Assert-NotMatch $out 'topsecret-pw' 'stack config 绝不打印数据库密码'
}

Test 'rs-server 接口配置写入：stack.toml 的布置平台与 MySQL 字段写入 rs-server/DbOption.toml 且不打印密钥' {
    $script:GenSaid.Clear()
    $env0 = New-GenRoot ''
    $extra = @"
[rs_server]
plat_url = "http://plat.example.invalid:8080/"
plat_ukey = "test-ukey-secret"
puhua_database_ip = "10.0.0.10"
puhua_database_port = "3306"
puhua_database_user = "phuser"
puhua_database_password = "test-ph-pass-secret"
mysql_ip = "10.0.0.11"
mysql_port = "3307"
mysql_user = "myuser"
mysql_password = "test-my-pass-secret"
"@
    $raw = [System.IO.File]::ReadAllText($env0.Config).Replace('[rs_server]', $extra.TrimEnd())
    Write-TestFile $env0.Config $raw
    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg
    $rs = Read-Lines (Join-Path $cfg.RsServer.WorkDir 'DbOption.toml')
    Assert-Equal 'plat_url = "http://plat.example.invalid:8080"' (Get-Line $rs 'plat_url') 'rs-server plat_url 写入'
    Assert-Equal 'plat_ukey = "test-ukey-secret"' (Get-Line $rs 'plat_ukey') 'rs-server plat_ukey 写入'
    Assert-Equal 'puhua_database_ip = "10.0.0.10:3306"' (Get-Line $rs 'puhua_database_ip') 'rs-server puhua_database_ip 写入'
    Assert-Equal 'puhua_database_user = "phuser"' (Get-Line $rs 'puhua_database_user') 'rs-server puhua_database_user 写入'
    Assert-Equal 'puhua_database_password = "test-ph-pass-secret"' (Get-Line $rs 'puhua_database_password') 'rs-server puhua_database_password 写入'
    Assert-Equal 'ip = "10.0.0.11"' (Get-Line $rs 'ip') 'rs-server ip 写入'
    Assert-Equal 'port = "3307"' (Get-Line $rs 'port') 'rs-server port 写入'
    Assert-Equal 'user = "myuser"' (Get-Line $rs 'user') 'rs-server user 写入'
    Assert-Equal 'password = "test-my-pass-secret"' (Get-Line $rs 'password') 'rs-server password 写入'
    $script:GenSaid.Clear()
    [void](Invoke-ShowConfig $cfg)
    $out = $script:GenSaid -join "`n"
    Assert-Match $out 'plat\.example\.invalid:8080' 'stack config 显示 plat_url'
    Assert-Match $out 'puhua_database_ip = "10\.0\.0\.10"' 'stack config 显示 puhua 地址'
    Assert-Match $out 'puhua_database_port = "3306"' 'stack config 显示 puhua_database_port'
    Assert-Match $out 'phuser' 'stack config 显示 puhua_database_user'
    Assert-Match $out 'myuser' 'stack config 显示 mysql user'
    Assert-NotMatch $out 'test-ukey-secret' 'stack config 绝不打印 plat_ukey'
    Assert-NotMatch $out 'test-ph-pass-secret' 'stack config 绝不打印 puhua_database_password'
    Assert-NotMatch $out 'test-my-pass-secret' 'stack config 绝不打印 mysql_password'
}

Test 'rs-server 接口配置写入：旧 stack.toml 把端口写在地址里也不重复拼' {
    $env0 = New-GenRoot ''
    $extra = @"
[rs_server]
puhua_database_ip = "10.0.0.10:3306"
puhua_database_user = "phuser"
"@
    $raw = [System.IO.File]::ReadAllText($env0.Config).Replace('[rs_server]', $extra.TrimEnd())
    Write-TestFile $env0.Config $raw
    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg
    $rs = Read-Lines (Join-Path $cfg.RsServer.WorkDir 'DbOption.toml')
    Assert-Equal '10.0.0.10:3306' $cfg.RsServer.PuhuaDatabaseIp '旧地址原样读出'
    Assert-Equal '' $cfg.RsServer.PuhuaDatabasePort '旧地址不产生端口栏'
    Assert-Equal 'puhua_database_ip = "10.0.0.10:3306"' (Get-Line $rs 'puhua_database_ip') '旧值不会拼成 host:port:port'
}

Test '真实出厂模板生成的两份配置：后端不把新键追加到兼容区末尾，rs-server 剥离仅后端分区并就近插入专属键' {
    $env0 = New-GenRoot ''
    $realTemplate = Join-Path (Split-Path (Split-Path $script:StackScript)) 'templates\DbOption.factory.toml'
    Copy-Item -LiteralPath $realTemplate -Destination (Join-Path $env0.Root 'config\DbOption.factory.toml') -Force
    $extra = @"
[rs_server]
plat_url = "http://10.27.11.179:80"
plat_ukey = "test-ukey"
puhua_database_ip = "10.27.14.57"
puhua_database_port = "3306"
puhua_database_user = "ModelUser"
"@
    $raw = [System.IO.File]::ReadAllText($env0.Config).Replace('[rs_server]', $extra.TrimEnd())
    Write-TestFile $env0.Config $raw

    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg

    $be = Read-Lines $cfg.Backend.ConfigFile
    $rs = Read-Lines (Join-Path $cfg.RsServer.WorkDir 'DbOption.toml')

    $compatIdx = [Array]::FindIndex($be, [Predicate[string]]{ param($l) $l -match '兼容保留项' })
    $storeIdx = [Array]::FindIndex($be, [Predicate[string]]{ param($l) $l -match '^store_mode\s*=' })
    $ingestIdx = [Array]::FindIndex($be, [Predicate[string]]{ param($l) $l -match '^node_generate_data_ingest\s*=' })
    Assert-True ($compatIdx -gt 0 -and $storeIdx -lt $compatIdx -and $ingestIdx -lt $compatIdx) '后端配置：常用键都在兼容保留区之前'

    Assert-True (-not (@($rs) | Where-Object { $_ -match '^model_design_reference_cascade\s*=' })) 'rs-server 剥离了仅后端的模型级联开关'
    Assert-True (-not (@($rs) | Where-Object { $_ -match '^model_overlay_max_roots\s*=' })) 'rs-server 剥离了仅后端的缓存上限'
    Assert-True (-not (@($rs) | Where-Object { $_ -match '^room_enabled\s*=' })) 'rs-server 剥离了仅后端的房间开关'

    $srvIdx = [Array]::FindIndex($rs, [Predicate[string]]{ param($l) $l -match '^server_release_ip\s*=' })
    $urlIdx = [Array]::FindIndex($rs, [Predicate[string]]{ param($l) $l -match '^aios_database_url\s*=' })
    $platIdx = [Array]::FindIndex($rs, [Predicate[string]]{ param($l) $l -match '^plat_url\s*=' })
    $ukeyIdx = [Array]::FindIndex($rs, [Predicate[string]]{ param($l) $l -match '^plat_ukey\s*=' })
    Assert-Equal ($srvIdx + 1) $urlIdx 'aios_database_url 紧插在 server_release_ip 下一行'
    Assert-Equal ($platIdx + 1) $ukeyIdx 'plat_ukey 紧插在 plat_url 下一行'
}

Test '后端仅绑定当前托管的数据库，保留显式进程及上限' {
    $env0 = New-GenRoot
    $cfg = Get-StackConfig $env0.Config
    function Read-StackState($Cfg) { return @{ database = @{ pid = 777 } } }
    function Test-RecordedProcess($Cfg, $Name, $Record) { return @{ Ours = $true } }

    $managed = Get-ServiceSpec $cfg 'backend' -WithSecrets
    Assert-Equal '777' $managed.Env['AIOS_SURREAL_PID'] '绑定本套数据库'
    Assert-Equal '2048' $managed.Env['AIOS_SURREAL_HARD_LIMIT_MB'] '采用本套数据库硬上限'

    $cfg.Database.Enabled = $false
    $external = Get-ServiceSpec $cfg 'backend' -WithSecrets
    Assert-True (-not $external.Env.Contains('AIOS_SURREAL_PID')) '停用托管后忽略旧进程记录'
    Assert-True (-not $external.Env.Contains('AIOS_SURREAL_HARD_LIMIT_MB')) '停用托管后不注入硬上限'

    $cfg.Database.Enabled = $true
    $cfg.Backend.Env['AIOS_SURREAL_PID'] = '888'
    $cfg.Backend.Env['AIOS_SURREAL_HARD_LIMIT_MB'] = '1536'
    $custom = Get-ServiceSpec $cfg 'backend' -WithSecrets
    Assert-Equal '888' $custom.Env['AIOS_SURREAL_PID'] '保留显式进程'
    Assert-Equal '1536' $custom.Env['AIOS_SURREAL_HARD_LIMIT_MB'] '保留显式硬上限'
}

Test '每个服务的环境变量由入口给定：不带调用方的，口令不在里面' {
    $env0 = New-GenRoot
    $cfg = Get-StackConfig $env0.Config
    $old = [Environment]::GetEnvironmentVariable('STACK_TEST_LEAK')
    [Environment]::SetEnvironmentVariable('STACK_TEST_LEAK', 'should-not-pass')
    try {
        foreach ($name in 'database', 'backend', 'rs_server', 'frontend') {
            $spec = Get-ServiceSpec $cfg $name
            Assert-True (-not $spec.Env.Contains('STACK_TEST_LEAK')) "$name 没有带上调用方环境里的变量"
            Assert-True (-not $spec.Env.Contains('SURREAL_PASS')) "$name 的说明里没有数据库口令（起的时候才读）"
            Assert-Equal (Join-Path $env0.Root 'tmp') $spec.Env['TEMP'] "$name 的临时目录在运行目录下面"
            Assert-NotMatch $spec.Env['PATH'] '(?i)cargo|nodejs|\\git\\' "$name 的 PATH 里只有系统目录"
        }
        $backend = Get-ServiceSpec $cfg 'backend'
        Assert-Equal $cfg.Backend.ConfigFile $backend.Env['DB_OPTION_FILE'] '后端的配置文件位置'
        Assert-Equal '0' $backend.Env['AIOS_OPEN_BROWSER'] '后端不自动开浏览器'
        Assert-Equal '16777216' $backend.Env['RUST_MIN_STACK'] '后端全局栈兜底降至 16 MiB（几何/Tokio/Rayon 已在源码设 64 MiB）'
        $database = Get-ServiceSpec $cfg 'database'
        Assert-Equal 'start --no-banner --bind 127.0.0.1:51009 rocksdb:surreal' ($database.Args -join ' ') '数据库的启动参数'
        Assert-Equal @('SURREAL_USER', 'SURREAL_PASS') @($database.SecretNames) '数据库的账号口令是起的时候才读的两项'
        Assert-Equal '1073741824' $database.Env['SURREAL_ROCKSDB_BLOCK_CACHE_SIZE'] '数据库缺省设 1 GiB RocksDB Block Cache'
        Assert-Equal 2048 $database.MemoryLimitMb '数据库缺省内存硬上限 2048 MB'
        Assert-Equal '67108864' $database.Env['SURREAL_ROCKSDB_WRITE_BUFFER_SIZE'] '数据库缺省设 64 MiB Write Buffer'
        Assert-Equal '4' $database.Env['SURREAL_ROCKSDB_MAX_WRITE_BUFFER_NUMBER'] '数据库缺省限制 Write Buffer 个数为 4'
        Assert-Equal '256' $database.Env['SURREAL_ROCKSDB_MAX_OPEN_FILES'] '数据库缺省限制最大打开文件数为 256'
        Assert-Equal 'true' $database.Env['SURREAL_ROCKSDB_BACKGROUND_FLUSH'] '数据库缺省开启后台 flush'

        $cfgOverrideText = (Get-Content -LiteralPath $env0.Config -Raw) + "`r`n[database.env]`r`nSURREAL_ROCKSDB_BLOCK_CACHE_SIZE = `"536870912`"`r`n"
        Set-Content -LiteralPath $env0.Config -Value $cfgOverrideText -Encoding UTF8
        $cfgOverride = Get-StackConfig $env0.Config
        $dbOverride = Get-ServiceSpec $cfgOverride 'database'
        Assert-Equal '536870912' $dbOverride.Env['SURREAL_ROCKSDB_BLOCK_CACHE_SIZE'] '[database.env] 可覆写 RocksDB Block Cache 上限'
    } finally {
        [Environment]::SetEnvironmentVariable('STACK_TEST_LEAK', $old)
    }
}

Test 'rs-server 的 plant-ui 网页包：模板目录下有 web\ 就只拷 pkg\、virtual-hole\，环境变量指到运行目录的 web\' {
    $script:GenSaid.Clear()
    $env0 = New-GenRoot
    $own = Join-Path $env0.Root 'rs-server\web'
    foreach ($rel in 'pkg\rs-plant.js', 'pkg\rs-plant_bg.wasm', 'virtual-hole\worker.js', 'index.html', 'config.json', 'assets\big.bin') { Write-TestFile (Join-Path $own $rel) "假的 $rel" }
    $cfg = Get-StackConfig $env0.Config
    Assert-Equal 'template' (Get-RsServerPlantUiSource $cfg).From '网页包来自模板目录下的 web\'
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg
    $web = Join-Path $cfg.RsServer.WorkDir 'web'
    foreach ($rel in 'pkg\rs-plant.js', 'pkg\rs-plant_bg.wasm', 'virtual-hole\worker.js') { Assert-True (Test-Path -LiteralPath (Join-Path $web $rel)) "拷了 $rel" }
    foreach ($rel in 'index.html', 'config.json', 'assets') { Assert-True (-not (Test-Path -LiteralPath (Join-Path $web $rel))) "没拷 $rel（首页和启动配置 rs-server 自己给，它的 /assets 归元数据网页）" }
    Assert-Match ($script:GenSaid -join "`n") 'plant-ui 网页包已更新：3 个文件' '说了拷了几个'
    Assert-Equal $web (Get-ServiceSpec $cfg 'rs_server').Env['PLANT_UI_WEB_ROOT'] '网页根经环境变量给它'
    $script:GenSaid.Clear()
    Initialize-RsServerFiles $cfg
    Assert-NotMatch ($script:GenSaid -join "`n") 'plant-ui' '再来一次：没变就不拷、不说'
}

Test 'rs-server 的 plant-ui 网页包：没有自己的那份就借用后端那份；都没有就不设环境变量、提醒一句' {
    $script:GenSaid.Clear()
    $env0 = New-GenRoot
    Write-TestFile $env0.Config ([System.IO.File]::ReadAllText($env0.Config).Replace('schema_root = "schema"', "schema_root = `"schema`"`nplant_ui_web_root = `"web`""))
    Write-TestFile (Join-Path $env0.Root 'web\index.html') '<html></html>'
    Write-TestFile (Join-Path $env0.Root 'web\pkg\rs-plant.js') '// 假的'
    $cfg = Get-StackConfig $env0.Config
    $source = Get-RsServerPlantUiSource $cfg
    Assert-Equal 'backend' $source.From '借用后端那份'
    Assert-Equal (Join-Path $env0.Root 'web') $source.Path '后端那份的位置'
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg
    Assert-True (Test-Path -LiteralPath (Join-Path $cfg.RsServer.WorkDir 'web\pkg\rs-plant.js')) '拷进了 rs-server 的运行目录'
    Assert-Match ($script:GenSaid -join "`n") '借用后端那份' '说了是借的后端那份'
    Assert-Equal (Join-Path $cfg.RsServer.WorkDir 'web') (Get-ServiceSpec $cfg 'rs_server').Env['PLANT_UI_WEB_ROOT'] '环境变量指到运行目录的 web\'

    $script:GenSaid.Clear()
    $bare = New-GenRoot
    $cfg2 = Get-StackConfig $bare.Config
    Assert-Equal 'none' (Get-RsServerPlantUiSource $cfg2).From '两处都没有'
    Initialize-BackendFiles $cfg2
    Initialize-RsServerFiles $cfg2
    Assert-Match ($script:GenSaid -join "`n") '没找到给 rs-server 的 plant-ui 网页包' '提醒了一句'
    Assert-True (-not (Get-ServiceSpec $cfg2 'rs_server').Env.Contains('PLANT_UI_WEB_ROOT')) '没有网页包就不设环境变量'
    Assert-Equal 'skipped' (Show-RsServerPlantUi $cfg2) '起好之后不再查、不再重复提醒'
}

Test '[rs_server] plant_ui_web_root：写了路径就用它；写成 "" 入口不管——不拷、不设环境变量、不查；不是字符串就报错' {
    $env0 = New-GenRoot
    Write-TestFile (Join-Path $env0.Root 'rs-server\web\pkg\rs-plant.js') '// 模板目录下那份'
    Write-TestFile (Join-Path $env0.Root 'ui\pkg\rs-plant.js') '// 配置里写的那份'
    $text = [System.IO.File]::ReadAllText($env0.Config)
    Write-TestFile $env0.Config ($text.Replace('template_dir = "rs-server"', "template_dir = `"rs-server`"`nplant_ui_web_root = `"ui`""))
    $source = Get-RsServerPlantUiSource (Get-StackConfig $env0.Config)
    Assert-Equal 'config' $source.From '配置里写了就用它，不看模板目录下那份'
    Assert-Equal (Join-Path $env0.Root 'ui') $source.Path '相对 root 解析'

    Write-TestFile $env0.Config ($text.Replace('template_dir = "rs-server"', "template_dir = `"rs-server`"`nplant_ui_web_root = `"`""))
    $script:GenSaid.Clear()
    $cfg = Get-StackConfig $env0.Config
    Assert-Equal 'off' (Get-RsServerPlantUiSource $cfg).From '写成空串 = 入口不管'
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg
    Assert-True (-not (Test-Path -LiteralPath (Join-Path $cfg.RsServer.WorkDir 'web'))) '不拷'
    Assert-True (-not (Get-ServiceSpec $cfg 'rs_server').Env.Contains('PLANT_UI_WEB_ROOT')) '不设环境变量'
    Assert-Equal 'skipped' (Show-RsServerPlantUi $cfg) '起好之后也不查'
    Assert-NotMatch ($script:GenSaid -join "`n") 'plant-ui' '一句都不说'

    Write-TestFile $env0.Config ($text.Replace('template_dir = "rs-server"', "template_dir = `"rs-server`"`nplant_ui_web_root = 5"))
    [void](Assert-StackError { Get-StackConfig $env0.Config } 2 'plant_ui_web_root 要写成带引号的字符串' '写成数字')
}

Test 'rs-server 起好之后看 plant-ui：旧版没有入口、网页包不在、都好，三种说法；只提示不判失败' {
    $env0 = New-GenRoot
    Write-TestFile (Join-Path $env0.Root 'rs-server\web\pkg\rs-plant.js') '// 假的'
    $cfg = Get-StackConfig $env0.Config
    $script:GenHttp = @{}
    function Invoke-StackHttp([string]$Method, [string]$Url, [string]$BodyJson = '', [int]$TimeoutSec = 5) {
        if ($script:GenHttp.ContainsKey($Url)) { return $script:GenHttp[$Url] }
        return @{ Ok = $false; Status = 404; Body = ''; Bytes = 0; Error = 'HTTP 404' }
    }
    $base = 'http://127.0.0.1:51098'
    $script:GenSaid.Clear()
    Assert-Equal 'no-entry' (Show-RsServerPlantUi $cfg) '旧版 rs-server：/config.json 没有'
    Assert-Match ($script:GenSaid -join "`n") '不提供 plant-ui 网页版.*http://127\.0\.0\.1:51022/' '说了先用后端界面'

    $script:GenHttp["$base/config.json"] = @{ Ok = $true; Status = 200; Body = '{"model_api_url":"http://127.0.0.1:51022","data_api_url":"http://127.0.0.1:51098"}'; Bytes = 80; Error = '' }
    $script:GenSaid.Clear()
    Assert-Equal 'no-bundle' (Show-RsServerPlantUi $cfg) '网页包不在它的网页根'
    Assert-Match ($script:GenSaid -join "`n") 'pkg/rs-plant\.js：HTTP 404' '说了取不到网页包'

    $script:GenHttp["$base/pkg/rs-plant.js"] = @{ Ok = $true; Status = 200; Body = '// js'; Bytes = 5; Error = '' }
    $script:GenSaid.Clear()
    Assert-Equal 'ok' (Show-RsServerPlantUi $cfg) '都好'
    Assert-Match ($script:GenSaid -join "`n") 'plant-ui 网页版由 rs-server 提供：http://127\.0\.0\.1:51098/' '说了地址'
}

Test 'rs-server 起好之后看 plant-ui：启动配置带 assets_url、网页包却不认（wasm 里没有这个字段名）就提醒是旧包；认的、配置里没有这一格的、wasm 不在的都不提醒' {
    $env0 = New-GenRoot
    $own = Join-Path $env0.Root 'rs-server\web'
    Write-TestFile (Join-Path $own 'pkg\rs-plant.js') '// 假的'
    Write-TestFile (Join-Path $own 'pkg\rs-plant_bg.wasm') '假的旧包 model_api_url data_api_url'
    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg
    $script:GenHttp = @{}
    function Invoke-StackHttp([string]$Method, [string]$Url, [string]$BodyJson = '', [int]$TimeoutSec = 5) {
        if ($script:GenHttp.ContainsKey($Url)) { return $script:GenHttp[$Url] }
        return @{ Ok = $false; Status = 404; Body = ''; Bytes = 0; Error = 'HTTP 404' }
    }
    $base = 'http://127.0.0.1:51098'
    $script:GenHttp["$base/pkg/rs-plant.js"] = @{ Ok = $true; Status = 200; Body = '// js'; Bytes = 5; Error = '' }
    $plain = '{"model_api_url":"http://127.0.0.1:51022","data_api_url":"http://127.0.0.1:51098"}'
    $pointed = '{"model_api_url":"http://127.0.0.1:51022","data_api_url":"http://127.0.0.1:51098","assets_url":"http://127.0.0.1:51022/assets"}'

    # 早一点的 rs-server：启动配置里没有 assets_url，网页包认不认都一样，不提醒
    $script:GenHttp["$base/config.json"] = @{ Ok = $true; Status = 200; Body = $plain; Bytes = $plain.Length; Error = '' }
    $script:GenSaid.Clear()
    Assert-Equal 'ok' (Show-RsServerPlantUi $cfg) '启动配置里没有 assets_url'
    Assert-NotMatch ($script:GenSaid -join "`n") '注意' '不提醒'

    # 启动配置带 assets_url，运行目录里那份 wasm 不认
    $script:GenHttp["$base/config.json"] = @{ Ok = $true; Status = 200; Body = $pointed; Bytes = $pointed.Length; Error = '' }
    $script:GenSaid.Clear()
    Assert-Equal 'old-bundle' (Show-RsServerPlantUi $cfg) '启动配置带 assets_url，网页包不认'
    $said = $script:GenSaid -join "`n"
    Assert-Match $said '不认启动配置里的 assets_url（http://127\.0\.0\.1:51022/assets）' '说了是哪一格、指向哪里'
    Assert-Match $said 'mesh 文件加载失败' '说了界面上会看到什么'
    Assert-Match $said ([regex]::Escape((Join-Path $own 'pkg'))) '说了该换哪个目录：入口拷的来源（发布包里给它的那份），不是运行目录里的副本'
    Assert-NotMatch $said '✓' '不再说都好'

    # 来源换成认的包，入口下次起它之前拷过去
    Write-TestFile (Join-Path $own 'pkg\rs-plant_bg.wasm') '假的新包 model_api_url data_api_url assets_url'
    Initialize-RsServerFiles $cfg
    $script:GenSaid.Clear()
    Assert-Equal 'ok' (Show-RsServerPlantUi $cfg) '换成认 assets_url 的包'
    Assert-NotMatch ($script:GenSaid -join "`n") '注意' '不提醒'

    # wasm 不在入口管的那个目录里：不下结论
    Remove-Item -LiteralPath (Join-Path $cfg.RsServer.WorkDir 'web\pkg\rs-plant_bg.wasm') -Force
    $script:GenSaid.Clear()
    Assert-Equal 'ok' (Show-RsServerPlantUi $cfg) 'wasm 不在运行目录里'
    Assert-NotMatch ($script:GenSaid -join "`n") '注意' '不下结论，不提醒'
}

Test '冒烟第 0 层有一项「rs-server 的网页包认 assets_url」：认的过；旧包、取不到包的不过（退出码 5）；旧版 rs-server、没法看的跳过；入口没给它网页包、rs-server 没起的不列' {
    $env0 = New-GenRoot
    $own = Join-Path $env0.Root 'rs-server\web'
    Write-TestFile (Join-Path $own 'pkg\rs-plant.js') '// 假的'
    Write-TestFile (Join-Path $own 'pkg\rs-plant_bg.wasm') '假的新包 model_api_url data_api_url assets_url'
    $cfg = Get-StackConfig $env0.Config
    Initialize-BackendFiles $cfg
    Initialize-RsServerFiles $cfg
    # 让冒烟只剩 rs-server 那一段：服务名单里只有它，起没起由 $script:GenRsState 说了算；进程、端口、状态文件一概不碰，请求全是假的。
    $script:GenRsState = 'ok'
    function Read-StackState($Cfg) { return @{} }
    function Invoke-Adopt($Cfg, $State, [bool]$Persist, [string[]]$Names = @(), [bool]$Quiet = $false) { }
    function Get-ServiceNames($Cfg) { return @('rs_server') }
    function Get-ServiceState($Cfg, $State, [string]$Name) { return @{ Name = $Name; Title = 'rs-server'; State = $script:GenRsState; Reason = '没在跑'; Version = '假的'; Detail = '' } }
    function Test-CorsAllowed([string]$Url, [string]$Origin) { return @{ Ok = $true; Allow = $Origin } }
    $script:GenHttp = @{}
    function Invoke-StackHttp([string]$Method, [string]$Url, [string]$BodyJson = '', [int]$TimeoutSec = 5) {
        if ($script:GenHttp.ContainsKey($Url)) { return $script:GenHttp[$Url] }
        return @{ Ok = $false; Status = 404; Body = ''; Bytes = 0; Error = 'HTTP 404' }
    }
    $base = 'http://127.0.0.1:51098'
    $plain = '{"model_api_url":"http://127.0.0.1:51022","data_api_url":"http://127.0.0.1:51098"}'
    $pointed = '{"model_api_url":"http://127.0.0.1:51022","data_api_url":"http://127.0.0.1:51098","assets_url":"http://127.0.0.1:51022/assets"}'
    $database = '{"stored":1,"expected":1,"compatible":true,"databases":[]}'
    $script:GenHttp["$base/api/metadata/database"] = @{ Ok = $true; Status = 200; Body = $database; Bytes = $database.Length; Error = '' }
    $script:GenHttp["$base/metadata"] = @{ Ok = $true; Status = 200; Body = '<html></html>'; Bytes = 13; Error = '' }
    $script:GenHttp["$base/pkg/rs-plant.js"] = @{ Ok = $true; Status = 200; Body = '// js'; Bytes = 5; Error = '' }
    $script:GenHttp["$base/config.json"] = @{ Ok = $true; Status = 200; Body = $pointed; Bytes = $pointed.Length; Error = '' }
    $item = 'rs-server 的网页包认 assets_url'
    $itemPattern = [regex]::Escape($item)
    Assert-True ((Get-DisplayWidth $item) -le 40) '这一项的名字不超出结果表里名字那一列（40 格），后面的说明才和别的行对得齐'
    # 做一次第 0 层的冒烟。返回 @{ Code 退出码; Line 这一项的那一行（没列就是空串）; All 全部输出 }
    function Invoke-GenSmoke($Cfg) {
        $script:GenSaid.Clear()
        $code = @(Invoke-Smoke $Cfg 0 '' $false)[-1]
        $line = @($script:GenSaid | Where-Object { $_.Contains($item) }) -join "`n"
        return @{ Code = $code; Line = $line; All = ($script:GenSaid -join "`n") }
    }

    # 认 assets_url 的包
    $r = Invoke-GenSmoke $cfg
    Assert-Equal 0 $r.Code '认的包：冒烟通过'
    Assert-Match $r.Line "第 0 层  ✓ $itemPattern" '这一项过了'
    Assert-Match $r.Line 'assets_url 是「http://127\.0\.0\.1:51022/assets」' '说了启动配置给的是哪里'
    Assert-Match $r.Line ([regex]::Escape((Join-Path $cfg.RsServer.WorkDir 'web\pkg\rs-plant_bg.wasm'))) '说了看的是哪个文件'
    Assert-Match $r.All '冒烟通过' '总的结论'
    Assert-NotMatch $r.All '跳过' '没有跳过的'

    # 旧包：来源换成不认的，入口起 rs-server 之前拷进运行目录
    Write-TestFile (Join-Path $own 'pkg\rs-plant_bg.wasm') '假的旧包 model_api_url data_api_url'
    Initialize-RsServerFiles $cfg
    $r = Invoke-GenSmoke $cfg
    Assert-Equal 5 $r.Code '旧包：冒烟没过'
    Assert-Match $r.Line "第 0 层  ✗ $itemPattern" '这一项没过'
    Assert-Match $r.Line '网页包是旧的' '说了原因'
    Assert-Match $r.Line 'mesh 文件加载失败' '说了界面上会看到什么'
    Assert-Match $r.Line ([regex]::Escape((Join-Path $own 'pkg'))) '说了该换哪个目录：入口拷的来源，不是运行目录里的副本'
    Assert-Match $r.All '冒烟没过：\d+ 项里 1 项不通过' '没过的只有这一项'
    $script:GenSaid.Clear()
    Assert-Equal 'old-bundle' (Show-RsServerPlantUi $cfg) '起好之后的提醒下的是同一个结论'

    # 取不到网页包：它的 plant-ui 打不开
    $script:GenHttp.Remove("$base/pkg/rs-plant.js")
    $r = Invoke-GenSmoke $cfg
    Assert-Equal 5 $r.Code '取不到网页包：冒烟没过'
    Assert-Match $r.Line "第 0 层  ✗ $itemPattern" '这一项没过'
    Assert-Match $r.Line '取不到网页包（GET http://127\.0\.0\.1:51098/pkg/rs-plant\.js：HTTP 404）' '说了请求的是什么、得到什么'
    $script:GenHttp["$base/pkg/rs-plant.js"] = @{ Ok = $true; Status = 200; Body = '// js'; Bytes = 5; Error = '' }

    # 旧版 rs-server：根路径上没有 plant-ui，没有网页包可查——跳过，不算没过
    $script:GenHttp.Remove("$base/config.json")
    $r = Invoke-GenSmoke $cfg
    Assert-Equal 0 $r.Code '旧版 rs-server：不算没过'
    Assert-Match $r.Line "第 0 层  – $itemPattern" '这一项跳过'
    Assert-Match $r.Line '不提供 plant-ui 网页版.*http://127\.0\.0\.1:51022/' '说了用后端界面里那份'
    Assert-Match $r.All '有 1 项因为条件不具备跳过了' '总的结论里说了有跳过的'

    # 启动配置里没有 assets_url：网页包认不认都一样（此刻运行目录里是旧包），跳过
    $script:GenHttp["$base/config.json"] = @{ Ok = $true; Status = 200; Body = $plain; Bytes = $plain.Length; Error = '' }
    $r = Invoke-GenSmoke $cfg
    Assert-Equal 0 $r.Code '启动配置里没有 assets_url：不算没过'
    Assert-Match $r.Line "第 0 层  – $itemPattern" '这一项跳过'
    Assert-Match $r.Line '启动配置（http://127\.0\.0\.1:51098/config\.json）里没有 assets_url' '说了原因'

    # wasm 不在入口管的那个目录里：没法看，跳过
    $script:GenHttp["$base/config.json"] = @{ Ok = $true; Status = 200; Body = $pointed; Bytes = $pointed.Length; Error = '' }
    Remove-Item -LiteralPath (Join-Path $cfg.RsServer.WorkDir 'web\pkg\rs-plant_bg.wasm') -Force
    $r = Invoke-GenSmoke $cfg
    Assert-Equal 0 $r.Code 'wasm 不在运行目录里：不算没过'
    Assert-Match $r.Line "第 0 层  – $itemPattern" '这一项跳过'
    Assert-Match $r.Line '没法看' '说了没法看'

    # rs-server 没起：它的几项都不查，这一项也不列
    $script:GenRsState = 'stopped'
    $r = Invoke-GenSmoke $cfg
    Assert-Equal 5 $r.Code 'rs-server 没起：冒烟没过（没过的是「在跑并通过检查」）'
    Assert-Equal '' $r.Line '这一项不列'
    Assert-NotMatch $r.All '元数据网页' 'rs-server 的别的几项也不查'
    $script:GenRsState = 'ok'

    # 入口没给它网页包（[rs_server] plant_ui_web_root = ""）：不列这一项，别的几项照查
    $off = New-GenRoot
    Write-TestFile $off.Config ([System.IO.File]::ReadAllText($off.Config).Replace('template_dir = "rs-server"', "template_dir = `"rs-server`"`nplant_ui_web_root = `"`""))
    $r = Invoke-GenSmoke (Get-StackConfig $off.Config)
    Assert-Equal 0 $r.Code '入口不管网页包：冒烟通过'
    Assert-Equal '' $r.Line '这一项不列'
    Assert-Match $r.All 'rs-server 的元数据网页打得开' '别的几项照查'
    Assert-NotMatch $r.All '跳过' '也不算跳过'
}

Test '按字节在文件里找字样：开头、结尾、跨在两块之间的都找得到；没有的说没有；空文件、不是 ASCII 的字节都不碍事' {
    $dir = New-TestDir 'scan'
    $needle = [System.Text.Encoding]::ASCII.GetBytes('assets_url')
    # 一块是 4 MB。字样跨在第一块和第二块之间：前 4 个字节在第一块的末尾。前后紧挨着不是 ASCII 的字节。
    $bytes = New-Object byte[] (4MB + 4096)
    [System.Array]::Copy($needle, 0, $bytes, 4MB - 4, $needle.Length)
    $bytes[4MB - 5] = 0xFF
    $bytes[4MB - 4 + $needle.Length] = 0x80
    $straddle = Join-Path $dir 'straddle.bin'
    [System.IO.File]::WriteAllBytes($straddle, $bytes)
    Assert-True (Test-FileHasAscii $straddle 'assets_url') '跨在两块之间'
    Assert-True (-not (Test-FileHasAscii $straddle 'assets_urls')) '多一个字母就不算'
    Assert-True (-not (Test-FileHasAscii $straddle 'data_api_url')) '没有的字样'

    $head = Join-Path $dir 'head.bin'
    Write-TestFile $head 'assets_url 在开头，后面是别的'
    Assert-True (Test-FileHasAscii $head 'assets_url') '在开头'
    $tail = Join-Path $dir 'tail.bin'
    Write-TestFile $tail '前面是别的，最后是 assets_url'
    Assert-True (Test-FileHasAscii $tail 'assets_url') '在结尾'
    Assert-True (-not (Test-FileHasAscii $tail 'Assets_Url')) '分大小写'

    $empty = Join-Path $dir 'empty.bin'
    [System.IO.File]::WriteAllBytes($empty, [byte[]]@())
    Assert-True (-not (Test-FileHasAscii $empty 'assets_url')) '空文件'
}

Test '地址清单：rs-server 有网页包且起了，plant-ui 网页版指它的根路径、后端根路径叫「后端界面」；否则还是后端自带的那份' {
    $env0 = New-GenRoot
    $cfg = Get-StackConfig $env0.Config
    $script:GenSaid.Clear()
    Show-Urls $cfg
    Assert-Match ($script:GenSaid -join "`n") 'plant-ui 网页版  http://127\.0\.0\.1:51022/ ' '哪里都没有网页包：plant-ui 还指后端'

    Write-TestFile (Join-Path $env0.Root 'rs-server\web\pkg\rs-plant.js') '// 假的'
    $script:GenSaid.Clear()
    Show-Urls $cfg
    $said = $script:GenSaid -join "`n"
    Assert-Match $said 'plant-ui 网页版  http://127\.0\.0\.1:51098/ ' 'plant-ui 指 rs-server 的根路径'
    Assert-Match $said '后端界面        http://127\.0\.0\.1:51022/ ' '后端根路径叫后端界面'
    Assert-NotMatch $said 'rs-server        http' '不再单列 rs-server 一行（元数据网页并进 plant-ui 那行）'
    Assert-Match $said '元数据对比 http://127\.0\.0\.1:51098/meta-data，' '元数据对比走 /meta-data'

    $script:GenSaid.Clear()
    Show-Urls $cfg $false
    $said = $script:GenSaid -join "`n"
    Assert-Match $said 'plant-ui 网页版  http://127\.0\.0\.1:51022/ ' 'rs-server 这次没起：plant-ui 还指后端'
    Assert-Match $said 'rs-server        http://127\.0\.0\.1:51098/metadata' 'rs-server 一行照旧'
}

Test '数据库上限同步缩小 RocksDB 缓存，保留显式覆盖和无限额档' {
    $env0 = New-GenRoot
    $cfg = Get-StackConfig $env0.Config
    foreach ($limit in 1024, 1536, 2048, 4096, 0) {
        $cfg.Database.MemoryLimitMb = $limit
        $spec = Get-ServiceSpec $cfg 'database'
        $mb = if ($limit -eq 0) { 2048 } else { [Math]::Min(2048, $limit) }
        Assert-Equal $limit $spec.MemoryLimitMb '进程上限与配置相同'
        Assert-Equal ([string]($mb * 512KB)) $spec.Env['SURREAL_ROCKSDB_BLOCK_CACHE_SIZE'] '块缓存随上限缩小'
        Assert-Equal ([string]($mb * 32KB)) $spec.Env['SURREAL_ROCKSDB_WRITE_BUFFER_SIZE'] '每个写缓冲为预算的 1/32'
    }
    $cfg.Database.MemoryLimitMb = 1024
    $cfg.Database.Env['SURREAL_ROCKSDB_BLOCK_CACHE_SIZE'] = '134217728'
    $cfg.Backend.Env['AIOS_MEMORY_BUDGET_MB'] = '3072'
    $cfg.Backend.Env['AIOS_MEMORY_ENFORCE'] = '1'
    $cfg.Backend.Env['AIOS_MODEL_READ_CONNECTIONS'] = '0'
    Assert-Equal '134217728' (Get-ServiceSpec $cfg 'database').Env['SURREAL_ROCKSDB_BLOCK_CACHE_SIZE'] '显式缓存优先'
    $be = Get-ServiceSpec $cfg 'backend'
    Assert-Equal '3072' $be.Env['AIOS_MEMORY_BUDGET_MB'] '后端预算'
    Assert-Equal '1' $be.Env['AIOS_MEMORY_ENFORCE'] '自动降载'
    Assert-Equal '0' $be.Env['AIOS_MODEL_READ_CONNECTIONS'] '保留 0'
}

Test '手动放行只影响这一次最低内存预检，不会放行磁盘不足' {
    function Get-CommitFreeGb { return 1 }
    $env0 = New-GenRoot
    $cfg = Get-StackConfig $env0.Config
    $cfg.Guard.MinCommitFreeGb = 6
    $cfg.Guard.MinDiskFreeGb = 1000000
    $before = Invoke-Preflight $cfg @{}
    $confirmed = Invoke-Preflight $cfg @{} -AllowLowMemory
    $again = Invoke-Preflight $cfg @{}
    Assert-True ($before.Problems.What -contains '内存余量不够开工') '普通预检拦截'
    Assert-True ($confirmed.Problems.What -notcontains '内存余量不够开工') '仅本次放行'
    Assert-True ($confirmed.Problems.What -contains '磁盘余量不够') '磁盘不足继续拦截'
    Assert-True ($again.Problems.What -contains '内存余量不够开工') '下次检查恢复原行为'
    Assert-Equal 6 $cfg.Guard.MinCommitFreeGb '原配置没有修改'
}

# 直连后端的初始化与代理的任务回执分开验。这里的响应仅在当前测试作用域内生效。
function Invoke-HHInitCase([string]$Mode, [int[]]$Scope) {
    $script:GenSaid.Clear()
    $script:HHWrites = @()
    $script:HHSleeps = 0
    $script:HHReads = 0
    $cfg = @{ Name = 'Sample'; Guard = @{ ProtectPorts = @() }; Backend = @{ Port = 51022 }
        Project = @{ Name = 'Sample' }; Timeouts = @{ InitSec = 20 }; RsServer = @{ Enabled = $false } }
    function Read-StackState($Cfg) { return @{ backend = @{ pid = 1; log = 'fake.log' } } }
    function Invoke-Adopt { }
    function Test-IsManagedDatabase { return $true }
    function Get-ServiceState { return @{ State = 'ok' } }
    function Get-ServiceNames { return ,@('database', 'backend') }
    function Test-ServiceHealth { return @{ Ok = $true; Json = @{ status = 'ok' } } }
    function Wait-RoomInitReady { return @{ Status = 'ready'; ExplicitBlocked = $false; QueuePaused = $false } }
    function Test-BackendIdle { return $Mode -ne 'mixed' }
    function Confirm-RoomAlignment { if ($Mode -eq 'mixed') { throw '授权失败后无需再等房间归属' } }
    function Test-RecordedProcess { return @{ Ours = $true } }
    function Test-Guards { return '' }
    function Start-Sleep { if (++$script:HHSleeps -gt 6) { throw '不应继续等待' } }
    function Get-DbnumRows {
        $script:HHReads++
        $synced = $Mode -eq 'late' -and $script:HHReads -ge 3
        $ready = $Mode -ne 'mixed' -or $script:HHReads -gt 1
        return @(
            @{ dbnum = 7997; db_type = 'DESI'; initialized = $ready; model_verdict = 'in_sync'; pieces = 45118 }
            @{ dbnum = 8000; db_type = 'DESI'; initialized = $Mode -ne 'unauthorized'
                model_verdict = $(if ($synced) { 'in_sync' } elseif ($Mode -eq 'missing') { $null } else { 'not_judged' })
                pieces = 17 }
        )
    }
    function Invoke-StackHttp([string]$Method, [string]$Url, [string]$BodyJson = '', [int]$TimeoutSec = 5) {
        if ($Method -eq 'POST') {
            $script:HHWrites += @((ConvertFrom-JsonSafe $BodyJson).dbnums)
            if ($Mode -eq 'mixed') {
                return @{ Ok = $true; Status = 200; Body = '{"enqueued":[{"dbnum":7997,"task_id":"ok"},{"dbnum":8000,"task_id":"test-init"}]}' }
            }
            if ($Mode -eq 'noid401') { return @{ Ok = $true; Status = 200; Body = '{"enqueued":[{"dbnum":8000}]}' } }
            if ($Mode -eq 'unauthorized') {
                return @{ Ok = $false; Status = 401; Body = '{"code":"site_access.login","message":"private-sentinel"}'; Error = 'HTTP 401' }
            }
            return @{ Ok = $true; Status = 200; Body = '{"enqueued":[{"dbnum":8000,"task_id":"test-init"}]}' }
        }
        if ($Mode -eq 'noid401' -and $Url -match '/tasks\?') { return @{ Ok = $false; Status = 401; Body = 'private-sentinel' } }
        if ($Url -match '/tasks/ok$') { return @{ Ok = $true; Status = 200; Body = '{"state":"succeeded"}' } }
        if ($Url -match '/tasks/test-init$') {
            if ($Mode -in @('denied','mixed')) { return @{ Ok = $true; Status = 200; Body = '{"state":"failed","result":{"batch":{"message":"site_access.login private-sentinel"}}}' } }
            if ($Mode -eq 'read401') { return @{ Ok = $false; Status = 401; Body = 'private-sentinel' } }
            return @{ Ok = $true; Status = 200; Body = '{"state":"succeeded"}' }
        }
        if ($Url -match '/queue$') { return @{ Ok = $true; Status = 200; Body = '{"rows":[]}' } }
        throw "意外请求 $Method"
    }
    return Invoke-InitCommand $cfg $Scope
}

Test 'HH 写入授权被拒后保留 7997，仅提示 8000，一次提交后立即退出且无敏感报文' {
    foreach ($mode in 'unauthorized', 'denied', 'read401', 'noid401') {
        $rc = Invoke-HHInitCase $mode @(7997, 8000)
        Assert-Equal 7 $rc '混合结果返回 7'
        Assert-Equal @(7997) @($script:InitSucceeded) '确认 7997'
        Assert-Equal @(8000) @($script:HHWrites) '只发一次 8000'
        Assert-Equal 0 $script:HHSleeps '没有轮询等待'
        $report = $script:GenSaid -join [Environment]::NewLine
        Assert-Match $report '普华重新登录.*配对后手动重试未完成库 8000' '授权恢复路径'
        Assert-NotMatch $report 'private-sentinel|stack init 7997|配对后手动重试未完成库 7997' '不输出原始报文或要求重做 7997'
        Assert-NotMatch ($script:InitIssues | ConvertTo-Json) 'private-sentinel' '错误清单不保留敏感报文'
    }
    $rc = Invoke-HHInitCase 'mixed' @(7997, 8000)
    Assert-Equal 7 $rc '同批新完成的库保留成功，不等后台空闲'
    Assert-Equal @(7997) @($script:InitSucceeded) '新完成 7997'
    Assert-Equal 0 $script:HHSleeps '本次目标均有结论，立即结束'
    $rc = Invoke-HHInitCase 'unauthorized' @(8000)
    Assert-Equal 4 $rc '单库授权失败返回 4'
}

Test 'HH 写入授权后核对设计库同步水位，存在构件或任务完成均不能单独判成功' {
    foreach ($mode in 'unknown', 'missing') {
        $rc = Invoke-HHInitCase $mode @(8000)
        Assert-Equal 4 $rc '没有同步结论'
        Assert-Equal 0 @($script:InitSucceeded).Count '没有已同步库'
        Assert-Equal @(8000) @($script:HHWrites) '只写一次'
        Assert-Match ($script:GenSaid -join [Environment]::NewLine) '模型同步未确认' '未判定原因'
    }
    $rc = Invoke-HHInitCase 'late' @(7997, 8000)
    Assert-Equal 0 $rc '任务完成后清单追平'
    Assert-Equal @(7997, 8000) @($script:InitSucceeded) '两库分别确认'
    Assert-Equal @(8000) @($script:HHWrites) '只读复查不重新写入'
}
