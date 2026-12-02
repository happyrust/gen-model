# Setup-AmsDeploy.ps1 — 解包后跑一次：把 DbOption.toml 的 project_path 指向实际的 E3D2.1 目录。
# 放在发布包根（aios-database.exe、DbOption.toml 旁边）运行。手册见 docs/guides/ams-lowmem-server-deploy.md。
# 用法：
#   .\Setup-AmsDeploy.ps1                      # 自动找 <包根>\..\E3D2.1、<包根>\workspace\E3D2.1、D:\ams-deploy\E3D2.1、C:\ams-deploy\E3D2.1
#   .\Setup-AmsDeploy.ps1 -ProjectRoot D:\data\E3D2.1
# 只改 project_path 这一行，别的键和注释原样保留；写回不带 BOM（Windows PowerShell 5.1 的 -Encoding UTF8 会带）。
[CmdletBinding()]
param(
    [string]$ProjectRoot
)
$ErrorActionPreference = 'Stop'
$backend = Split-Path -Parent $MyInvocation.MyCommand.Path
$config = Join-Path $backend 'DbOption.toml'
if (-not (Test-Path -LiteralPath $config)) { throw "找不到 $config；把本脚本放在发布包根再跑" }

if (-not $ProjectRoot) {
    $candidates = @(
        (Join-Path (Split-Path -Parent $backend) 'E3D2.1'),
        (Join-Path $backend 'workspace\E3D2.1'),
        'D:\ams-deploy\E3D2.1',
        'C:\ams-deploy\E3D2.1'
    )
    $ProjectRoot = $candidates | Where-Object { Test-Path -LiteralPath (Join-Path $_ 'AvevaMarineSample') } | Select-Object -First 1
    if (-not $ProjectRoot) {
        # 退一步：只要目录名是 E3D2.1 就先用，里面项目不全时启动日志会点名
        $ProjectRoot = $candidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    }
    if (-not $ProjectRoot) { throw "找不到 E3D2.1 项目目录；用 -ProjectRoot 显式指定" }
}
if (-not (Test-Path -LiteralPath $ProjectRoot -PathType Container)) { throw "项目目录不存在：$ProjectRoot" }
$ProjectRoot = (Resolve-Path -LiteralPath $ProjectRoot).Path

$text = [IO.File]::ReadAllText($config)
$posix = $ProjectRoot -replace '\\', '/'
$text = [regex]::Replace($text, '(?m)^\s*project_path\s*=\s*"[^"]*"', ('project_path = "{0}"' -f $posix))
[IO.File]::WriteAllText($config, $text, (New-Object System.Text.UTF8Encoding($false)))

Write-Output "project_path = `"$posix`""
Write-Output "已写进 $config"
