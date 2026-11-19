#requires -Version 7
<#
.SYNOPSIS
    这条轨道自己的页面服务：看现状、起、停。编排脚本（Invoke-SuiteWeb.ps1）跑用例时会自己把它起起来，这个脚本是给人单独用的
    （比如跑完把它停掉，或者编排说「端口上听着的不是登记的那个」时来看一眼）。

    页面服务在哪棵工作树、听哪个端口、缓存放哪，都取自本机配置的 web.page 段；接口只转到本机配置里的隔离后端。做法在 _lib\PageService.ps1：
      status  只看系统的监听表和进程表，不发请求，什么都不动。
      start   端口空着就起一个；已经是这套脚本起的、设置也一样，就接着用；端口上是别的进程，或者登记和现在的设置不一样，不动。
      stop    只停登记的、命令行确是页面服务的那个进程；端口上是别的进程就不动。

    退出码：0 成（status 只是打印）；3 没起来，或者端口上不是能接着用的那个、没动；4 没停掉；7 配置不对。

.EXAMPLE
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Invoke-PageService.ps1 -Action status -LocalConfig <本机配置>
#>
param(
    [Parameter(Mandatory)][ValidateSet('status', 'start', 'stop')][string]$Action,
    [string]$LocalConfig = '',
    [string]$Repo = ''
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
if (-not $Repo) { $Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path }
. (Join-Path $PSScriptRoot '_lib\StartPackage.ps1')
. (Join-Path $PSScriptRoot '_lib\WebStack.ps1')
. (Join-Path $PSScriptRoot '_lib\PageService.ps1')
if (-not $LocalConfig -and $env:INCR_SUITE_WEB_LOCAL_CONFIG) { $LocalConfig = $env:INCR_SUITE_WEB_LOCAL_CONFIG }
try {
    $cfg = (Read-WebLocalConfig -LocalConfig $LocalConfig -Repo $Repo).cfg
    $settings = Read-WebStackSettings -Cfg $cfg -Repo $Repo
    if (-not $settings) { throw '本机配置里没有 web 段' }
    $page = Read-WebPageSettings -Cfg $cfg -Settings $settings
    if (-not $page) { throw '本机配置的 web 段里没有 page（页面代码的工作树、端口、缓存目录）' }
}
catch { Write-Host "配置不对：$($_.Exception.Message)"; exit 7 }

switch ($Action) {
    'status' {
        Write-Host (Format-WebPageState (Get-WebPageState $page))
        foreach ($p in @(Test-WebPageSettings -Page $page -Settings $settings)) { Write-Host "  [$($p.code)] $($p.text)" }
        exit 0
    }
    'start' {
        $problems = @(Test-WebPageSettings -Page $page -Settings $settings)
        if ($problems.Count) { foreach ($p in $problems) { Write-Host "  [$($p.code)] $($p.text)" }; Write-Host '页面服务的设置没过核对，没起。'; exit 7 }
        $r = Start-WebPage -Page $page
        Write-Host $r.text
        if (-not $r.ok) { foreach ($line in $r.log_head) { Write-Host "  | $line" } }
        exit $(if ($r.ok) { 0 } else { 3 })
    }
    'stop' {
        $r = Stop-WebPage -Page $page
        Write-Host $r.text
        exit $(if ($r.ok) { 0 } else { 4 })
    }
}
