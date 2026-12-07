# scripts/nightly-local.ps1 — 增量更新本机 nightly（spec T2-8，只覆盖本机）
#
# 跑法：
#   pwsh -NoProfile -File scripts\nightly-local.ps1
#   常用：-SkipLib（跳过单测）、-ReplayOnly、-NoShadowRoot（不建影子根，回放只跑自测）、-DryRun
#
# 顺序：登记表钉 -> pml 契约（若存在）-> lib -> 回放（走 Run-L2Replay.ps1）-> F03 对拍。
# 出口码：0 全过；非 0 有红。

[CmdletBinding()]
param(
    [switch]$SkipLib,
    [switch]$ReplayOnly,
    [switch]$NoShadowRoot,
    [string]$ShadowRoot = '',
    [string]$TargetDir = 'D:\Rust\target-l2-m1cwd',
    [switch]$ReleaseServer,
    [switch]$AllowStaleRelease,
    [switch]$AllowNewTargetDir,
    [switch]$Locked,
    [switch]$DryRun
)

$ErrorActionPreference = 'Stop'
if ($PSVersionTable.PSVersion.Major -ge 7) { $PSNativeCommandUseErrorActionPreference = $false }
$repo = Split-Path $PSScriptRoot -Parent
Set-Location $repo
$nightlyStartedAt = Get-Date

$results = [ordered]@{}
$sw = [System.Diagnostics.Stopwatch]::StartNew()

function Invoke-Step([string]$name, [scriptblock]$body) {
    Write-Host "`n=== $name ===" -ForegroundColor Cyan
    $t = [System.Diagnostics.Stopwatch]::StartNew()
    $global:LASTEXITCODE = 0
    & $body | Out-Default
    $code = if ($null -ne $LASTEXITCODE) { $LASTEXITCODE } else { 0 }
    $t.Stop()
    $results[$name] = if ($code -eq 0) { "OK  ($([int]$t.Elapsed.TotalSeconds)s)" } else { "FAIL($code) ($([int]$t.Elapsed.TotalSeconds)s)" }
    return ($code -eq 0)
}

$prevMinStack = [Environment]::GetEnvironmentVariable('RUST_MIN_STACK', 'Process')
if (-not $env:RUST_MIN_STACK) { $env:RUST_MIN_STACK = '16777216' }

try {
    # ---- 影子根解析（约定同 Run-L2Replay.ps1：$repo\_runs\l2-<Owner>\shadowroot）----
    $ownerSafe = $(if ($env:USERNAME) { $env:USERNAME } else { 'local' }) -replace '[\\/:*?"<>|\s]', '_'
    if (-not $ShadowRoot) { $ShadowRoot = $env:AIOS_REPLAY_PROJECT_ROOT }
    if (-not $ShadowRoot) { $ShadowRoot = Join-Path $repo "_runs\l2-$ownerSafe\shadowroot" }

    $sourceExists = Test-Path -LiteralPath 'D:\AVEVA\Projects\E3D3.1'
    if (-not $NoShadowRoot -and $sourceExists -and -not $DryRun) {
        Write-Host "刷新影子根（全量 cases/*.json 自动推导 -Replayed 并重链陈旧文件）：$ShadowRoot" -ForegroundColor Yellow
        & (Join-Path $PSScriptRoot 'replay\New-ShadowProjectRoot.ps1') -Target $ShadowRoot -KeepReplayedLinked
        if ($LASTEXITCODE -ne 0) {
            Write-Host "造/刷新影子根失败（exit=$LASTEXITCODE）：$ShadowRoot" -ForegroundColor Red
            exit 1
        }
    }
    $replayLive = (-not $NoShadowRoot) -and [bool]$ShadowRoot -and (
        (Test-Path -LiteralPath (Join-Path $ShadowRoot 'AvevaMarineSample')) -or
        ($DryRun -and $sourceExists)
    )

    $lockArgs = if ($Locked) { @('--locked') } else { @() }
    $dbFeatures = 'project_hd,collab_relay'
    $features = 'project_hd,http_api,collab_relay'

    if ($DryRun) {
        Write-Host '===== nightly-local -DryRun =====' -ForegroundColor Cyan
        Write-Host "  repo            = $repo"
        Write-Host "  ShadowRoot      = $ShadowRoot"
        Write-Host "  TargetDir       = $TargetDir"
        Write-Host "  features        = $features"
        Write-Host "  replayLive      = $replayLive"
        if (-not $ReplayOnly) {
            Write-Host "  registry        = cargo test $($lockArgs -join ' ') -p aios-database --no-default-features --features $dbFeatures --test increment_cases_registry --quiet"
            if (Test-Path -LiteralPath 'pml_increment_contract/Cargo.toml' -PathType Leaf) {
                Write-Host "  pml_contract    = cargo test $($lockArgs -join ' ') --manifest-path pml_increment_contract/Cargo.toml --quiet"
            }
            Write-Host '  python_tests    = python -m unittest tests/python/test_increment_budget.py tests/python/test_portable_increment.py'
            if (-not $SkipLib) {
                Write-Host "  lib             = aios-database ($dbFeatures), aios-server ($features), aios-e3d-record"
            }
        }
        if ($replayLive) {
            Write-Host "  increment_replay = Run-L2Replay.ps1 -ShadowRoot $ShadowRoot -TargetDir $TargetDir -Features $features"
            Write-Host '  parity          = python scripts\check_task_changes_parity.py --case ams8000-equi-move-chain'
        } else {
            Write-Host "  increment_replay = cargo test $($lockArgs -join ' ') -p aios-database --no-default-features --features $dbFeatures --test increment_replay -- --test-threads=1"
        }
        exit 0
    }

    # ---- 门 ----
    $ok = $true
    if (-not $ReplayOnly) {
        if (-not (Invoke-Step 'increment_cases_registry' {
            & cargo test @lockArgs -p aios-database --no-default-features --features $dbFeatures --test increment_cases_registry --quiet
        })) { $ok = $false }

        if (Test-Path -LiteralPath 'pml_increment_contract/Cargo.toml' -PathType Leaf) {
            if (-not (Invoke-Step 'pml_increment_contract' {
                & cargo test @lockArgs --manifest-path pml_increment_contract/Cargo.toml --quiet
            })) { $ok = $false }
        }

        if (-not (Invoke-Step 'python_tests' {
            & python -m unittest tests/python/test_increment_budget.py tests/python/test_portable_increment.py
        })) { $ok = $false }

        if (-not $SkipLib) {
            if (-not (Invoke-Step 'aios-database --lib' {
                & cargo test @lockArgs -p aios-database --no-default-features --features $dbFeatures --lib --quiet
            })) { $ok = $false }
            if (-not (Invoke-Step 'aios-server --lib' {
                & cargo test @lockArgs -p aios-server --no-default-features --features $features --lib --quiet
            })) { $ok = $false }
            if (-not (Invoke-Step 'aios-e3d-record --lib' {
                & cargo test @lockArgs -p aios-e3d-record --lib --quiet
            })) { $ok = $false }
        }
    }

    $envNote = if ($replayLive) { "实跑（Run-L2Replay，影子根 $ShadowRoot）" } else { '只自测+ignored（无影子根）' }
    Write-Host "`n回放层模式：$envNote" -ForegroundColor Yellow

    $replayOk = $false
    if ($replayLive) {
        $replayParams = @{
            ShadowRoot        = $ShadowRoot
            TargetDir         = $TargetDir
            Features          = $features
            ReleaseServer     = $ReleaseServer.IsPresent
            AllowStaleRelease = $AllowStaleRelease.IsPresent
            AllowNewTargetDir = $AllowNewTargetDir.IsPresent
            Locked            = $Locked.IsPresent
        }
        $replayOk = Invoke-Step 'increment_replay' {
            & (Join-Path $PSScriptRoot 'replay\Run-L2Replay.ps1') @replayParams
        }
        if (-not $replayOk) { $ok = $false }
    } else {
        $replayOk = Invoke-Step 'increment_replay' {
            & cargo test @lockArgs -p aios-database --no-default-features --features $dbFeatures --test increment_replay -- --test-threads=1
        }
        if (-not $replayOk) { $ok = $false }
    }

    # INC-F03 的宏逐元素对拍：仅在本次实跑回放全过且确实产出了本次运行目录时执行，避免对拍陈旧或被 skip 的用例。
    if ($replayLive -and $replayOk) {
        $freshMoveRun = Get-ChildItem -Path (Join-Path $repo 'output\increment-replay') -Directory -Filter 'ams8000-equi-move-chain-*' -ErrorAction SilentlyContinue |
            Where-Object { $_.LastWriteTime -ge $nightlyStartedAt } |
            Select-Object -First 1
        if ($freshMoveRun) {
            if (-not (Invoke-Step 'task_changes_parity' {
                & python scripts\check_task_changes_parity.py --case ams8000-equi-move-chain
            })) { $ok = $false }
        } else {
            Write-Host "`n[task_changes_parity] 跳过：本轮未产出新的 ams8000-equi-move-chain 运行目录（可能为 known_red_skipped）" -ForegroundColor DarkYellow
            $results['task_changes_parity'] = 'SKIP (no fresh run)'
        }
    }

    # ---- 汇总 ----
    $sw.Stop()
    Write-Host "`n=== nightly 汇总（$([int]$sw.Elapsed.TotalMinutes)min） ===" -ForegroundColor Cyan
    foreach ($k in $results.Keys) { Write-Host ("  {0,-28} {1}" -f $k, $results[$k]) }
    if (-not $replayLive) {
        Write-Host '  回放链：skip（设置 AIOS_REPLAY_PROJECT_ROOT 或保持 D:\AVEVA\Projects\E3D3.1 存在即实跑）' -ForegroundColor DarkYellow
    }
    if (-not $ok) { exit 1 }
    Write-Host 'ALL GREEN' -ForegroundColor Green
} finally {
    if ($null -eq $prevMinStack) {
        Remove-Item Env:\RUST_MIN_STACK -ErrorAction SilentlyContinue
    } else {
        $env:RUST_MIN_STACK = $prevMinStack
    }
}
