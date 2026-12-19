#Requires -Version 7
<#
.SYNOPSIS
Times existing test entry points of gen-model, tools/deploy-dash and the sibling repos.

.DESCRIPTION
Each trial runs one existing command with a time limit and records exit code and seconds.
The script changes nothing except build outputs and its own log folder. A trial whose
folder or node_modules is missing is recorded as skipped, not failed.

.EXAMPLE
pwsh -NoProfile -File scripts/Invoke-ReleaseAcceptanceTrials.ps1
pwsh -NoProfile -File scripts/Invoke-ReleaseAcceptanceTrials.ps1 -Only dd-web-test,gm-python-portable
#>
param(
    [string]$OutDir,
    [string[]]$Only = @()
)
$ErrorActionPreference = 'Stop'
$gen = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$parent = Split-Path $gen -Parent
if (-not $OutDir) { $OutDir = Join-Path $gen ("output\release-acceptance\runs\" + (Get-Date -Format 'yyyyMMdd-HHmmss')) }
New-Item -ItemType Directory -Force $OutDir | Out-Null

$trials = @(
    @{ id = 'dd-web-test';        cwd = "$gen\tools\deploy-dash\web-vue"; exe = 'bun';    args = 'run test';        timeout = 300; needs = 'node_modules' }
    @{ id = 'dd-web-typecheck';   cwd = "$gen\tools\deploy-dash\web-vue"; exe = 'bun';    args = 'run typecheck';   timeout = 300; needs = 'node_modules' }
    @{ id = 'dd-web-domcheck';    cwd = "$gen\tools\deploy-dash\web-vue"; exe = 'bun';    args = 'run dom:check';   timeout = 180; needs = 'node_modules' }
    @{ id = 'dd-web-gate';        cwd = "$gen\tools\deploy-dash\web-vue"; exe = 'bun';    args = 'run gate';        timeout = 180; needs = 'node_modules' }
    @{ id = 'gm-python-portable'; cwd = $gen;                                 exe = 'python'; args = '-m unittest tests/python/test_portable_increment.py'; timeout = 300 }
    @{ id = 'gm-repo-invariants'; cwd = $gen;                                 exe = 'python'; args = 'scripts/check_repo_invariants.py'; timeout = 180 }
    @{ id = 'web-typecheck';      cwd = "$parent\plant3d-web";              exe = 'bun';    args = 'run type-check';  timeout = 420; needs = 'node_modules' }
    @{ id = 'web-unit-api';       cwd = "$parent\plant3d-web";              exe = 'bun';    args = 'x vitest run src/api'; timeout = 420; needs = 'node_modules' }
    @{ id = 'rs-web-metadata';    cwd = "$parent\rs-server\web\metadata";  exe = 'bun';    args = 'run test';        timeout = 420; needs = 'node_modules' }
    @{ id = 'dd-proto-cargo';     cwd = "$gen\tools\deploy-dash";          exe = 'cargo';  args = 'test -p deploy-dash-proto --offline'; timeout = 600 }
    @{ id = 'gm-increment-cargo'; cwd = $gen;                                 exe = 'cargo';  args = 'test -p aios-increment --lib --offline'; timeout = 900 }
)

$results = Join-Path $OutDir 'results.tsv'
"id`tcommand`tcwd`texit`tseconds`tverdict`tsummary" | Set-Content $results -Encoding utf8
foreach ($t in $trials) {
    if ($Only.Count -and $t.id -notin $Only) { continue }
    $command = "$($t.exe) $($t.args)"
    $log = Join-Path $OutDir "$($t.id).log"
    $skip = $null
    if (-not (Test-Path $t.cwd)) { $skip = 'folder missing' }
    elseif ($t.needs -and -not (Test-Path (Join-Path $t.cwd $t.needs))) { $skip = "$($t.needs) missing" }
    if ($skip) {
        "$($t.id)`t$command`t$($t.cwd)`t-`t0`tskipped`t$skip" | Add-Content $results -Encoding utf8
        continue
    }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $proc = Start-Process -FilePath $t.exe -ArgumentList $t.args -WorkingDirectory $t.cwd -NoNewWindow -PassThru -RedirectStandardOutput "$log.out" -RedirectStandardError "$log.err"
    $null = $proc.Handle
    if ($proc.WaitForExit($t.timeout * 1000)) {
        $exit = $proc.ExitCode
        $verdict = if ($exit -eq 0) { 'pass' } else { 'fail' }
    } else {
        taskkill /T /F /PID $proc.Id *> $null
        $exit = 'timeout'
        $verdict = "timeout after $($t.timeout)s"
    }
    $seconds = [int]$watch.Elapsed.TotalSeconds
    Get-Content "$log.out", "$log.err" -ErrorAction SilentlyContinue | Set-Content $log -Encoding utf8
    Remove-Item "$log.out", "$log.err" -ErrorAction SilentlyContinue
    $summary = (Select-String -Path $log -Pattern 'test result:|Test Files|^\s*Tests\s|^Ran \d+ tests|^OK|^FAILED|error TS|errors? found|panicked' |
        Select-Object -Last 3 | ForEach-Object { ($_.Line -replace "`e\[[0-9;]*m", '').Trim() }) -join ' / '
    "$($t.id)`t$command`t$($t.cwd)`t$exit`t$seconds`t$verdict`t$summary" | Add-Content $results -Encoding utf8
}
Get-Content $results