<#
.SYNOPSIS
    使用官方 SurrealDB 4.0.2 启动独立开发实例。请先设置 SURREAL_USER、SURREAL_PASS。
.DESCRIPTION
    默认在工作树下使用单独的 .surreal/aios-surreal4 目录，不迁移现有数据库。
    可通过 AIOS_SURREAL_EXE 和 AIOS_SURREAL_BIND 指定二进制和监听地址。
    -Datastore 只支持 surrealkv:// 路径。-Memory 启动一次性外部内存库。
#>
[CmdletBinding(DefaultParameterSetName='Persistent')]
param(
    [Parameter(ParameterSetName='Memory')][switch]$Memory,
    [Parameter(ParameterSetName='Persistent')][string]$Datastore = 'surrealkv://.surreal/aios-surreal4',
    [string]$SurrealExe = $env:AIOS_SURREAL_EXE,
    [string]$Bind = $env:AIOS_SURREAL_BIND,
    [string]$User = $env:SURREAL_USER,
    [Alias('Pass')][string]$Password = $env:SURREAL_PASS
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'Surreal4.ps1')
$repo = Split-Path -Parent $PSScriptRoot
if (-not $SurrealExe) { $SurrealExe = Join-Path $repo 'bin/surreal.exe' }
if (-not (Test-Path -LiteralPath $SurrealExe -PathType Leaf)) {
    throw '请通过 AIOS_SURREAL_EXE 指定官方 SurrealDB 4.0.2。'
}
$exe = (Resolve-Path -LiteralPath $SurrealExe).Path
$version = (& $exe version) -join ' '
if ($LASTEXITCODE -ne 0) { throw '数据库版本检查失败。' }
# 官方 CLI 的版本后还带平台与架构，HTTP /version 则只有版本号。
Assert-Surreal4Version (($version.Trim() -split '\s+')[0])
Assert-Surreal4Credentials $User $Password
if (-not $Bind) { $Bind = '{0}:{1}' -f [Net.IPAddress]::Loopback, 8009 }
$store = if ($Memory) { 'memory' } else { Resolve-Surreal4Datastore $Datastore $repo }
$priorUser = $env:SURREAL_USER
$priorPass = $env:SURREAL_PASS
$priorResponseBuffer = $env:SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE
try {
    # 初始账号仅用于建库。重启有账号的库时重复注入会使服务端日志回显用户名。
    if ($Memory -or -not (Test-Path -LiteralPath (Join-Path $store.Substring('surrealkv://'.Length) 'manifest'))) {
        $env:SURREAL_USER = $User
        $env:SURREAL_PASS = $Password
    } else {
        Remove-Item Env:SURREAL_USER, Env:SURREAL_PASS -ErrorAction SilentlyContinue
    }
    if (-not $priorResponseBuffer) { $env:SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE = '0' }
    Write-Host "SurrealDB $version  $Bind  $store"
    & $exe start --log warn --bind $Bind $store
    if ($LASTEXITCODE -ne 0) { throw "SurrealDB 启动失败，退出码 $LASTEXITCODE" }
} finally {
    $env:SURREAL_USER = $priorUser
    $env:SURREAL_PASS = $priorPass
    $env:SURREAL_WEBSOCKET_RESPONSE_BUFFER_SIZE = $priorResponseBuffer
}
