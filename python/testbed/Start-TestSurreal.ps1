<#
.SYNOPSIS
    使用官方 SurrealDB 4.0.2 启动 Python 测试沙箱。
.DESCRIPTION
    使用独立的 SurrealKV 数据目录，默认监听本机 8019 端口。
    通过 AIOS_SURREAL_EXE 指定二进制，用 SURREAL_USER 和 SURREAL_PASS 提供登录信息。
    -Memory 启动一次性内存实例。
#>
[CmdletBinding(DefaultParameterSetName='Persistent')]
param(
    [Parameter(ParameterSetName='Memory')][switch]$Memory,
    [Parameter(ParameterSetName='Persistent')][string]$Datastore = 'surrealkv://python/testbed/.surreal/pytest-ams-v4',
    [string]$Bind = ('{0}:{1}' -f [Net.IPAddress]::Loopback, 8019),
    [string]$SurrealExe = $env:AIOS_SURREAL_EXE
)

$ErrorActionPreference = 'Stop'
$repoRoot = Resolve-Path (Join-Path $PSScriptRoot '../..')
$startScript = Join-Path $repoRoot 'scripts/Start-Surreal8009.ps1'
if ($Memory) {
    & $startScript -Bind $Bind -SurrealExe $SurrealExe -Memory
} else {
    & $startScript -Bind $Bind -SurrealExe $SurrealExe -Datastore $Datastore
}
