# scripts/nightly-local.ps1 — 增量更新本机 nightly（spec T2-8，只覆盖本机）
#
# 跑法：
#   powershell -ExecutionPolicy Bypass -File scripts\nightly-local.ps1
#   常用：-SkipLib（跳过 3500 条单测）、-ReplayOnly、-NoShadowRoot（影子根不存在也不造，回放只跑自测+skip）
#
# 顺序：登记表钉 → pml 契约 → lib → 回放。回放层：
#   - $env:AIOS_REPLAY_PROJECT_ROOT 已指影子根 → 14 条独立 #[ignore] 回放链实跑（--include-ignored，约 30 分钟，含预算门）；
#   - 未设且本机有 D:\AVEVA\Projects\E3D3.1 → 自动在 _runs\l2-<用户名>\shadowroot 造一份（幂等、硬链接，不动真工程）；
#   - 造不了或 -NoShadowRoot → 不带 --include-ignored，只跑 harness 自测，14 条回放用例显式记 ignored 不算红。
# 出口码：0 全过；非 0 有红。

[CmdletBinding()]
param(
    [switch]$SkipLib,
    [switch]$ReplayOnly,
    [switch]$NoShadowRoot,
    [string]$ShadowRoot = ''
)

$ErrorActionPreference = 'Stop'
# cargo 把警告写 stderr 是常态；别让宿主把它升级成异常，退出码由 Invoke-Step 自己判。
if ($PSVersionTable.PSVersion.Major -ge 7) { $PSNativeCommandUseErrorActionPreference = $false }
$repo = Split-Path $PSScriptRoot -Parent
Set-Location $repo

$results = [ordered]@{}
$sw = [System.Diagnostics.Stopwatch]::StartNew()

function Invoke-Step([string]$name, [scriptblock]$body) {
    Write-Host "`n=== $name ===" -ForegroundColor Cyan
    $t = [System.Diagnostics.Stopwatch]::StartNew()
    & $body | Out-Default
    $code = $LASTEXITCODE
    $t.Stop()
    $results[$name] = if ($code -eq 0) { "OK  ($([int]$t.Elapsed.TotalSeconds)s)" } else { "FAIL($code) ($([int]$t.Elapsed.TotalSeconds)s)" }
    return $code -eq 0
}

# ---- 影子根解析（约定同 Run-L2Replay.ps1：$repo\_runs\l2-<Owner>\shadowroot）----
$ownerSafe = $(if ($env:USERNAME) { $env:USERNAME } else { 'local' }) -replace '[\\/:*?"<>|\s]', '_'
if (-not $ShadowRoot) { $ShadowRoot = $env:AIOS_REPLAY_PROJECT_ROOT }
if (-not $ShadowRoot) { $ShadowRoot = Join-Path $repo "_runs\l2-$ownerSafe\shadowroot" }
if (-not $NoShadowRoot -and (Test-Path 'D:\AVEVA\Projects\E3D3.1') -and
    -not (Test-Path (Join-Path $ShadowRoot 'AvevaMarineSample\ams000\ams8000_0001'))) {
    Write-Host "影子根不存在，按约定造一份：$ShadowRoot" -ForegroundColor Yellow
    & (Join-Path $PSScriptRoot 'replay\New-ShadowProjectRoot.ps1') -Target $ShadowRoot -Replayed 'AvevaMarineSample\ams000\ams8000_0001'
}
$replayLive = -not $NoShadowRoot -and $ShadowRoot -and (Test-Path (Join-Path $ShadowRoot 'AvevaMarineSample'))

# ---- 门 ----
$ok = $true
if (-not $ReplayOnly) {
    if (-not (Invoke-Step 'increment_cases_registry' { cargo test --locked --test increment_cases_registry --quiet })) { $ok = $false }
    if (-not (Invoke-Step 'pml_increment_contract' { Push-Location pml_increment_contract; try { cargo test --quiet } finally { Pop-Location } })) { $ok = $false }
    if (-not $SkipLib) {
        if (-not (Invoke-Step 'cargo test --lib' { cargo test --locked --lib --quiet })) { $ok = $false }
    }
}

$envNote = if ($replayLive) { "实跑（影子根 $ShadowRoot，--include-ignored，约 30 分钟）" } else { '只自测+ignored（无影子根）' }
Write-Host "`n回放层模式：$envNote" -ForegroundColor Yellow
if ($replayLive) {
    $env:AIOS_REPLAY_PROJECT_ROOT = $ShadowRoot
    if (-not (Invoke-Step 'increment_replay' { cargo test --locked --test increment_replay -- --include-ignored --test-threads=1 })) { $ok = $false }
} else {
    if (-not (Invoke-Step 'increment_replay' { cargo test --locked --test increment_replay -- --test-threads=1 })) { $ok = $false }
}

# INC-F03 的宏逐元素对拍：回放实跑过才对拍最新 run dir 的 task-changes 清单。
if ($replayLive) {
    if (-not (Invoke-Step 'task_changes_parity' { python scripts\check_task_changes_parity.py --case ams8000-equi-move-chain })) { $ok = $false }
}

# ---- 汇总 ----
$sw.Stop()
Write-Host "`n=== nightly 汇总（$([int]$sw.Elapsed.TotalMinutes)min） ===" -ForegroundColor Cyan
foreach ($k in $results.Keys) { Write-Host ("  {0,-28} {1}" -f $k, $results[$k]) }
if (-not $replayLive) { Write-Host '  回放链：skip（置 AIOS_REPLAY_PROJECT_ROOT 或保证 D:\AVEVA\Projects\E3D3.1 在，即实跑）' -ForegroundColor DarkYellow }
if (-not $ok) { exit 1 }
Write-Host 'ALL GREEN' -ForegroundColor Green
