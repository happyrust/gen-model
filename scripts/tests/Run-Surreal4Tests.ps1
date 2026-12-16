# 仅使用自建目录和合成配置，不启动数据库或后端。
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
$scripts = Split-Path -Parent $PSScriptRoot
. (Join-Path $scripts 'Surreal4.ps1')
$root = Join-Path ([IO.Path]::GetTempPath()) ('surreal4-test-' + [Guid]::NewGuid().ToString('N'))
$oldUser = $env:SURREAL_USER
$oldPass = $env:SURREAL_PASS
function Assert-Rejected([scriptblock]$Action, [string]$Pattern) {
    try { & $Action | Out-Null }
    catch {
        if ($_.Exception.Message -notmatch $Pattern) { throw }
        return
    }
    throw "未按预期拒绝输入，期望错误匹配 $Pattern"
}
try {
    $null = New-Item -ItemType Directory -Path $root
    $root = (Get-Item -LiteralPath $root).FullName
    foreach ($v in '4.0.2', 'surrealdb-4.0.2', '4.0.2+official.2026') { Assert-Surreal4Version $v }
    foreach ($v in '2.1.4', '4.0.2-alpha', '4.0.2+', '4.0.20', '14.0.2', 'unknown-4.0.2') {
        Assert-Rejected { Assert-Surreal4Version $v } '4\.0\.2'
    }
    Assert-Rejected { Assert-Surreal4Credentials '' '' } 'SURREAL_USER'
    Assert-Rejected { Resolve-Surreal4Datastore 'rocksdb://legacy' $root } 'surrealkv'
    Assert-Rejected { Resolve-Surreal4Datastore 'surrealkv://rocksdb://legacy' $root } '协议'
    Assert-Rejected { Resolve-Surreal4Datastore 'surrealkv://ams-8009/sub' $root } '旧生产'
    $dir = Join-Path $root 'fresh'
    $uri = 'surrealkv://' + $dir.Replace('\','/')
    if ((Resolve-Surreal4Datastore 'surrealkv://fresh' $root) -ne $uri) { throw '新目录路径解析失败' }
    $null = New-Item -ItemType Directory -Path $dir
    $null = Resolve-Surreal4Datastore $uri $root
    $null = New-Item -ItemType File -Path (Join-Path $dir 'unknown')
    Assert-Rejected { Resolve-Surreal4Datastore $uri $root } '非空'
    Remove-Item -LiteralPath (Join-Path $dir 'unknown')
    foreach ($part in 'wal','manifest','sstables') {
        $null = New-Item -ItemType Directory -Path (Join-Path $dir $part)
    }
    $null = Resolve-Surreal4Datastore $uri $root
    $null = New-Item -ItemType File -Path (Join-Path $dir 'CURRENT')
    Assert-Rejected { Resolve-Surreal4Datastore "$uri/new" $root } 'RocksDB'
    Assert-Rejected { Resolve-Surreal4Datastore $uri $root } 'RocksDB'
    if ($env:OS -ne 'Windows_NT') {
        $null = New-Item -ItemType SymbolicLink -Path (Join-Path $root 'alias') -Target $dir
        Assert-Rejected { Resolve-Surreal4Datastore 'surrealkv://alias/new' $root } '链接'
        $null = New-Item -ItemType SymbolicLink -Path (Join-Path $root 'broken') -Target (Join-Path $root 'missing')
        Assert-Rejected { Resolve-Surreal4Datastore 'surrealkv://broken/new' $root } '链接'
    }
    $copy = Join-Path $root 'scripts'
    $null = New-Item -ItemType Directory -Path $copy
    foreach ($f in 'Surreal4.ps1','Run-ExternalIncrementLive.ps1') {
        Copy-Item -LiteralPath (Join-Path $scripts $f) -Destination $copy
    }
    $env:SURREAL_USER = [Guid]::NewGuid().ToString('N')
    $env:SURREAL_PASS = [Guid]::NewGuid().ToString('N')
    $base = Join-Path $root 'base.toml'
    [IO.File]::WriteAllText($base, "data_face = 'read_through'`nv_port = 1`n[extra]`nv_port = 2`n")
    $output = & (Join-Path $copy 'Run-ExternalIncrementLive.ps1') -Phase prepare -BaseConfig 'base.toml' 6>&1
    $current = Get-Content -LiteralPath (Join-Path $root 'output/external-live/current.json') -Raw | ConvertFrom-Json
    $text = [IO.File]::ReadAllText($current.config)
    if ($text -notmatch '(?m)^store_mode = "surrealkv"$' -or $text -match '(?m)^data_face =' -or
        $text -notmatch '(?m)^v_port = 2$' -or $text -match '(?m)^v_port = 1$' -or
        -not $text.Contains($env:SURREAL_PASS) -or ($output | Out-String).Contains($env:SURREAL_PASS)) {
        throw '派生配置中连接或隔离设置不正确'
    }
    if ($env:OS -ne 'Windows_NT' -and ([int][IO.File]::GetUnixFileMode($current.config) -ne 384)) {
        throw '运行配置权限应为 0600'
    }
    Write-Output 'SurrealDB 4.0.2 版本、目录保护与临时配置测试通过'
} finally {
    $env:SURREAL_USER = $oldUser
    $env:SURREAL_PASS = $oldPass
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
