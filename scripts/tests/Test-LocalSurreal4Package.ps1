# 只提取生成函数并在隔离目录运行模拟程序。不会执行打包入口、Cargo、数据库或 AMS。
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$scripts = Split-Path -Parent $PSScriptRoot
$root = Join-Path ([IO.Path]::GetTempPath()) ('local-surreal4 测试 ' + [Guid]::NewGuid().ToString('N'))
$oldUser = $env:SURREAL_USER
$oldPass = $env:SURREAL_PASS
$oldComSpec = $env:ComSpec
$oldSystemRoot = $env:SystemRoot
$script:checks = 0
function Check([bool]$Result, [string]$What) {
    if (-not $Result) { throw "检查失败，$What" }
    $script:checks++
}
function Reject([scriptblock]$Action, [string]$Pattern) {
    try { & $Action | Out-Null }
    catch {
        if ($_.Exception.Message -notmatch $Pattern) { throw }
        $script:checks++
        return
    }
    throw "未拒绝输入，期望错误匹配 $Pattern"
}
function Read-ScriptAst([string]$Path) {
    $errors = $null
    $ast = [Management.Automation.Language.Parser]::ParseFile($Path, [ref]$null, [ref]$errors)
    if ($errors) { throw ($errors | Out-String) }
    $script:checks++
    return $ast
}
try {
    $null = New-Item -ItemType Directory -Path $root
    $root = (Get-Item -LiteralPath $root).FullName
    $ast = Read-ScriptAst (Join-Path $scripts 'New-LocalRelease.ps1')
    $need = 'Write-LocalSurrealScripts', 'Write-LocalAmsScript', 'Get-LocalBackendFeatures', 'Get-Sha256Compat', 'Get-LocalSurrealVersion', 'New-SmokeDbConfig'
    $definitions = $ast.FindAll({ param($item) $item -is [Management.Automation.Language.FunctionDefinitionAst] -and $item.Name -in $need }, $false)
    Check ($definitions.Count -eq $need.Count) '生成函数完整'
    foreach ($def in $definitions) { . ([scriptblock]::Create($def.Extent.Text)) }
    Write-LocalSurrealScripts $root $scripts
    Write-LocalAmsScript $root
    foreach ($file in 'Start-AMS.ps1','Start-Surreal.ps1','scripts/Surreal4.ps1','scripts/LocalSurreal.ps1','scripts/Start-Surreal8009.ps1') {
        $path = Join-Path $root $file
        $null = Read-ScriptAst $path
        $body = [IO.File]::ReadAllText($path)
        Check ($body -notmatch '(?i)--user\b|--pass\b|SURREAL_ROCKSDB_|rocksdb://|\.surreal[/\\]ams(?:[/\\''"]|$)') "旧启动参数已退役 $file"
    }
    . (Join-Path $root 'scripts/LocalSurreal.ps1')
    Reject { Resolve-LocalSurrealStore 'surrealkv://.surreal/ams' $root } '保留目录'
    Reject { Resolve-LocalSurrealStore 'surrealkv://.surreal/ams/sub' $root } '保留目录'
    Reject { Resolve-LocalSurrealStore 'surrealkv://ams-8009' $root } '旧生产'
    $backend = Join-Path $root 'aios-database.exe'
    [IO.File]::WriteAllText($backend, [Guid]::NewGuid().ToString('N'))
    function Get-CimInstance($ClassName, $Filter) {
        switch ($Filter) {
            "ParentProcessId=101 AND Name='powershell.exe'" { return @{ProcessId=202} }
            "ParentProcessId=202 AND Name='surreal.exe'" { return @{ProcessId=303; ExecutablePath=$binaryPath; CommandLine=$command} }
            default { return $null }
        }
    }
    $binaryPath = Join-Path $root 'bin/surreal.exe'
    $command = '"{0}" version' -f $binaryPath
    Check (-not (Get-LocalSurrealChild 101 $binaryPath)) '版本查询进程不当作服务进程'
    $command = '"{0}" start --log warn --bind fixture' -f $binaryPath
    Check ((Get-LocalSurrealChild 101 $binaryPath).ProcessId -eq 303) '后台按父子关系识别子进程'
    Check (-not (Get-LocalSurrealChild 404 $binaryPath)) '拒绝认领其他父进程的实例'
    Check (-not (Get-LocalSurrealChild 101 $backend)) '拒绝认领其他路径的实例'
    $manifest = Join-Path $root 'release.json'
    Check ((Get-LocalBackendFeatures 'surrealkv') -eq 'http_api') '默认使用外部持久库'
    Check ((Get-LocalBackendFeatures 'mem') -eq 'http_api,kv_mem') '构建 mem 必须启用 kv_mem'
    Reject { Get-LocalBackendFeatures 'mem' -Reuse -Source $root } 'kv_mem'
    Check ((Resolve-LocalStoreMode '' $root) -eq 'surrealkv') '缺省为 SurrealKV'
    Check ((Resolve-LocalStoreMode 'surreal_kv' $root) -eq 'surrealkv') '介质别名'
    Check ((Resolve-LocalStoreMode 'external' $root) -eq 'rocksdb') '历史外部档仅连接现有库'
    Reject { Resolve-LocalStoreMode 'invalid' $root } 'store_mode'
    $doc = @{backend_features = @('http_api'); backend_sha256 = Get-Sha256Compat $backend}
    [IO.File]::WriteAllText($manifest, ($doc | ConvertTo-Json))
    Reject { Resolve-LocalStoreMode 'memory' $root } 'kv_mem'
    $doc.backend_features += 'kv_mem'
    [IO.File]::WriteAllText($manifest, ($doc | ConvertTo-Json))
    Check ((Resolve-LocalStoreMode 'mem' $root) -eq 'mem') '后端哈希和特性均匹配'
    Check ((Get-LocalBackendFeatures 'mem' -Reuse -Source $root) -eq 'http_api,kv_mem') '复用特性明确的后端'
    [IO.File]::AppendAllText($backend, 'changed')
    Reject { Get-LocalBackendFeatures 'mem' -Reuse -Source $root } 'kv_mem'
    Reject { Resolve-LocalStoreMode 'mem' $root } 'kv_mem'
    $factory = [IO.File]::ReadAllText((Join-Path $scripts 'templates/DbOption.factory.toml'))
    $sanitized = Set-LocalDbKeys $factory @{v_user=''; v_password=''}
    foreach ($key in 'v_user','v_password') {
        Check ((Get-LocalDbKey $sanitized $key) -ceq '' -and $sanitized.Contains($key + ' = ""')) "出厂模板清空 $key"
    }
    $config = Join-Path $root 'DbOption.toml'
    $text = "v_port = 42191`n[extra]`nv_port = 42`n"
    $new = New-SmokeDbConfig $text 42192
    Check ((Get-LocalDbKey $new 'v_port') -eq 42192 -and $new.EndsWith("[extra]`nv_port = 42`n")) '冒烟仅覆盖顶层配置'
    Reject { Set-LocalDbKeys 'v_password = """' @{v_password=''} } '多行'
    $empty = Set-LocalDbKeys $new @{v_user=''; v_password=''}
    Check (-not $empty.Contains((Get-LocalDbKey $new 'v_password'))) '出厂包移除凭据'
    [IO.File]::WriteAllText($config, $empty)
    $store = Resolve-Surreal4Datastore $LocalSurrealDefault $root
    Check ($store.EndsWith('/.surreal/aios-surreal4')) '独立存储目录'
    Remove-Item Env:SURREAL_USER,Env:SURREAL_PASS -ErrorAction SilentlyContinue
    $generated = Get-LocalDbCredentials $config $store
    Check ($generated.User.Length -gt 20 -and $generated.Password.Length -gt 32) '首次本地运行生成随机凭据'
    Check ((Get-LocalDbCredentials $config $store).Password -eq $generated.Password) '反复运行不改凭据'
    [IO.File]::WriteAllText($config, $empty)
    $env:SURREAL_USER = [Guid]::NewGuid().ToString('N')
    $env:SURREAL_PASS = [Guid]::NewGuid().ToString('N') + ' $"#\path'
    $fromEnv = Get-LocalDbCredentials $config $store
    Check ((Get-LocalDbCredentials $config $store).Password -ceq $env:SURREAL_PASS) '注入凭据包含特殊字符可往返'
    if (-not $env:ComSpec) { $env:ComSpec = 'cmd.exe' }
    if (-not $env:SystemRoot) { $env:SystemRoot = $root }
    $info = New-LocalSurrealStartInfo $root $config $store ([Net.IPAddress]::Loopback.ToString()) 42192 (Join-Path $root 'logs')
    Check (-not $info.Arguments.Contains($env:SURREAL_PASS) -and -not $info.Arguments.Contains($env:SURREAL_USER)) '后台命令行不含凭据'
    Check (-not $info.EnvironmentVariables['SURREAL_PASS'] -and -not $info.EnvironmentVariables['SURREAL_USER']) '后台进程隔离环境变量'
    Check ($info.EnvironmentVariables['LOCAL_STORE'] -eq $store -and $info.EnvironmentVariables['LOCAL_CONFIG'] -eq $config) '目录和运行配置传给前台入口'
    $binary = Join-Path $root 'bin/surreal.ps1'
    $null = New-Item -ItemType Directory -Path (Split-Path -Parent $binary)
    # 仅在临时副本中将 exe 换成脚本桩，输出只含验证结论。
    $front = Join-Path $root 'Start-Surreal.ps1'
    [IO.File]::WriteAllText($front, [IO.File]::ReadAllText($front).Replace('bin\surreal.exe', 'bin\surreal.ps1'), [Text.UTF8Encoding]::new($true))
    $mock = @'
$global:LASTEXITCODE = 0
if ($args[0] -eq 'version') { return $mockVersion }
if ($args.Count -ne 6 -or ($args[0..3] -join ' ') -ne 'start --log warn --bind' -or $args[5] -ne $expectedStore) { throw '模拟启动参数不正确' }
if ($restart) {
    if ($env:SURREAL_USER -or $env:SURREAL_PASS) { throw '重启不应传初始账号' }
} elseif ($env:SURREAL_USER -cne $fromEnv.User -or $env:SURREAL_PASS -cne $fromEnv.Password) { throw '首次启动没有正确注入凭据' }
'accepted'
'@
    [IO.File]::WriteAllText($binary, $mock, [Text.UTF8Encoding]::new($true))
    $mockVersion = '4.0.2 for windows on x86_64'
    $expectedStore = $store
    $restart = $false
    Check ((Get-LocalSurrealVersion $binary) -eq $mockVersion) 'CLI 版本验证'
    $out = (& $front -Workspace $root 6>&1 | Out-String)
    Check ($out.Contains('accepted') -and -not $out.Contains($fromEnv.Password) -and -not $out.Contains($fromEnv.User)) '首次启动参数和日志'
    $db = $store.Substring('surrealkv://'.Length)
    foreach ($dir in 'wal','manifest','sstables') { $null = New-Item -ItemType Directory -Force (Join-Path $db $dir) }
    $restart = $true
    $out = (& $front -Workspace $root 6>&1 | Out-String)
    Check ($out.Contains('accepted') -and $env:SURREAL_PASS -ceq $fromEnv.Password) '重启清除初始账号后恢复调用方环境'
    $mockVersion = '4.0.20'
    Reject { Get-LocalSurrealVersion $binary } '4\.0\.2'
    Reject { & $front -Workspace $root } '4\.0\.2'
    $null = New-Item -ItemType File -Path (Join-Path $db 'CURRENT')
    Reject { & $front -Workspace $root } 'RocksDB'
    Reject { & $front -Workspace $root -Datastore 'rocksdb://old' } 'surrealkv'
    function Invoke-WebRequest($Uri, [switch]$UseBasicParsing, $TimeoutSec, $MaximumRedirection) {
        if ($Uri.EndsWith('/version')) { return @{StatusCode=200; Content=$mockVersion} }
        if ($Uri.EndsWith('/health')) { return @{StatusCode=$healthCode} }
        throw '非预期探测'
    }
    $mockVersion = 'surrealdb-4.0.2'
    $healthCode = 200
    Assert-LocalSurrealReady 'fixture' 42192
    $healthCode = 503
    Reject { Assert-LocalSurrealReady 'fixture' 42192 } '就绪'
    $mockVersion = 'surrealdb-4.0.2-rc'
    Reject { Assert-LocalSurrealReady 'fixture' 42192 } '4\.0\.2'
    $health = @{sul_db=@{medium='surrealkv'; connected=$true; durable=$true}}
    Check (Test-LocalStoreHealth $health 'surrealkv') '持久状态'
    $health.sul_db.durable = 'true'
    Check (-not (Test-LocalStoreHealth $health 'surrealkv')) '拒绝字符串类型的持久标志'
    $health.sul_db.durable = $true
    $health.sul_db.connected = 'true'
    Check (-not (Test-LocalStoreHealth $health 'surrealkv')) '拒绝字符串类型的连接标志'
    $health.sul_db.connected = $false
    Check (-not (Test-LocalStoreHealth $health 'surrealkv')) '未连库拒绝'
    Check (Test-LocalStoreHealth @{sul_db=@{medium='mem'; connected=$true; durable=$false}} 'mem') '内存状态'
    Write-Output "本地包 SurrealDB 4.0.2 模拟测试通过，共 $script:checks 项。"
} finally {
    $env:SURREAL_USER = $oldUser
    $env:SURREAL_PASS = $oldPass
    $env:ComSpec = $oldComSpec
    $env:SystemRoot = $oldSystemRoot
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
