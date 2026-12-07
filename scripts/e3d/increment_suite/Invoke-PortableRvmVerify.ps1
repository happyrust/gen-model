#requires -Version 7
<#
.SYNOPSIS
    便携 RVM 单入口包装：显式传参调用 `rvm_verify compare`，以 `--report` 区分差异与程序出错，
    处理删除腿 `compared == 0` 与 `aabb_blind` 委托属性判据，并全程对凭据打码。

.DESCRIPTION
    退出码语义：
      0 = pass / blind_delegated
      1 = diff（模型与 E3D RVM 存在真实几何差异）
      2 = error（参数错误、可执行缺失、进程崩溃或无报告的异常退出）
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$RvmVerifyExe,
    [Parameter(Mandatory)][string]$Snapshot,
    [Parameter(Mandatory)][string]$Rvm,
    [Parameter(Mandatory)][string]$Url,
    [Parameter(Mandatory)][string]$Namespace,
    [Parameter(Mandatory)][string]$Database,
    [Parameter(Mandatory)][string]$User,
    [string]$Password = '',
    [Parameter(Mandatory)][string]$Report,
    [string]$PlantMeshDir = '',
    [double]$TolTranslationMm = 1.0,
    [double]$TolAabbMm = 1.0,
    [double]$TolSurfaceP95Mm = 12.0,
    [double]$TolSurfaceHausdorffMm = 30.0,
    [switch]$AllowZeroCompared,
    [switch]$BlindDelegated,
    [string]$LogFile = ''
)

$ErrorActionPreference = 'Stop'

function Resolve-RvmCompareOutcome {
    param(
        [Parameter(Mandatory)][int]$ExitCode,
        [Parameter(Mandatory)][bool]$ReportExists,
        $ReportObj,
        [switch]$AllowZeroCompared,
        [switch]$BlindDelegated
    )
    if ($BlindDelegated) {
        return [pscustomobject]@{
            verdict   = 'blind_delegated'
            exit_code = 0
            reason    = 'RVM 不可见腿，已委托属性判据主判'
        }
    }
    if ($ExitCode -eq 0) {
        return [pscustomobject]@{
            verdict   = 'pass'
            exit_code = 0
            reason    = 'rvm_verify compare passed (L1 + L3 + L4)'
        }
    }
    if ($ExitCode -eq 1 -and $ReportExists -and $null -ne $ReportObj) {
        $sum = if ($ReportObj.PSObject.Properties['summary']) { $ReportObj.summary } else { $ReportObj }
        $compared = if ($sum.PSObject.Properties['compared']) { [int]$sum.compared } else { -1 }
        $missing = if ($sum.PSObject.Properties['missing_in_gen']) { [int]$sum.missing_in_gen } else { -1 }
        $extra = if ($sum.PSObject.Properties['extra_in_gen']) { [int]$sum.extra_in_gen } else { -1 }
        $unresolved = if ($sum.PSObject.Properties['exempt_unresolved']) { [int]$sum.exempt_unresolved } else { -1 }
        $tubesMissing = if ($sum.PSObject.Properties['tubes_missing_in_gen']) { [int]$sum.tubes_missing_in_gen } else { -1 }
        $unsupported = if ($sum.PSObject.Properties['unsupported_checks']) { @($sum.unsupported_checks) } else { @('missing_field') }
        $scope = if ($sum.PSObject.Properties['baseline_scope']) { ([string]$sum.baseline_scope).ToLowerInvariant() } else { '' }
        if ($AllowZeroCompared -and $scope -eq 'narrow' -and $compared -eq 0 -and $missing -eq 0 -and $extra -eq 0 -and $unresolved -eq 0 -and $tubesMissing -eq 0 -and $unsupported.Count -eq 0) {
            return [pscustomobject]@{
                verdict   = 'pass'
                exit_code = 0
                reason    = 'delete leg verified: scope=narrow, compared=0, missing=0, extra=0, tubes_missing=0, unsupported=0'
            }
        }
        return [pscustomobject]@{
            verdict   = 'diff'
            exit_code = 1
            reason    = "rvm_verify compare reported mismatch (scope=$scope, compared=$compared, missing=$missing, extra=$extra, tubes_missing=$tubesMissing, unsupported=$($unsupported.Count))"
        }
    }
    return [pscustomobject]@{
        verdict   = 'error'
        exit_code = 2
        reason    = "rvm_verify compare crashed or errored without report (raw_exit=$ExitCode)"
    }
}

if ($BlindDelegated) {
    $out = Resolve-RvmCompareOutcome -ExitCode 0 -ReportExists:$false -ReportObj $null -BlindDelegated
    $dir = Split-Path -Parent $Report
    if ($dir) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    $payload = [ordered]@{
        verdict  = $out.verdict
        reason   = $out.reason
        snapshot = $Snapshot
        rvm      = $Rvm
    }
    [IO.File]::WriteAllText($Report, (($payload | ConvertTo-Json -Depth 6) + "`n"), (New-Object Text.UTF8Encoding($false)))
    Write-Host "RVM 判定：$($out.verdict)（$($out.reason)）"
    exit 0
}

foreach ($f in @($RvmVerifyExe, $Snapshot, $Rvm)) {
    if (-not (Test-Path -LiteralPath $f -PathType Leaf)) {
        Write-Host "RVM 错误：缺少文件 $f"
        exit 2
    }
}

if (Test-Path -LiteralPath $Report) {
    Remove-Item -LiteralPath $Report -Force
}
$reportDir = Split-Path -Parent $Report
if ($reportDir) { New-Item -ItemType Directory -Force -Path $reportDir | Out-Null }

$effectivePassword = if ($Password) {
    $Password
} elseif ($env:RVM_VERIFY_PASSWORD) {
    $env:RVM_VERIFY_PASSWORD
} elseif ($env:SURREAL_PASS) {
    $env:SURREAL_PASS
} else {
    ''
}

$rvmUrl = $Url -replace '(?i)^http://', 'ws://' -replace '(?i)^https://', 'wss://'

$cliArgs = @(
    'compare',
    '--snapshot', $Snapshot,
    '--rvm', $Rvm,
    '--url', $rvmUrl,
    '--ns', $Namespace,
    '--db', $Database,
    '--user', $User,
    '--tol-translation-mm', ([string]$TolTranslationMm),
    '--tol-aabb-mm', ([string]$TolAabbMm),
    '--tol-surface-p95-mm', ([string]$TolSurfaceP95Mm),
    '--tol-surface-hausdorff-mm', ([string]$TolSurfaceHausdorffMm),
    '--report', $Report
)

$prevMeshDir = $env:PLANT_MESH_DIR
$prevRvmPass = $env:RVM_VERIFY_PASSWORD
if ($PlantMeshDir) { $env:PLANT_MESH_DIR = $PlantMeshDir }
if ($effectivePassword) { $env:RVM_VERIFY_PASSWORD = $effectivePassword } else { Remove-Item Env:RVM_VERIFY_PASSWORD -ErrorAction SilentlyContinue }
$rawOutput = @()
$rawExit = 2
try {
    $rawOutput = & $RvmVerifyExe @cliArgs 2>&1
    $rawExit = $LASTEXITCODE
}
finally {
    $env:PLANT_MESH_DIR = $prevMeshDir
    $env:RVM_VERIFY_PASSWORD = $prevRvmPass
}

$sanitizedOutput = @($rawOutput | ForEach-Object {
    $s = [string]$_
    if ($effectivePassword -and $effectivePassword.Length -ge 2) { $s = $s.Replace($effectivePassword, '<REDACTED>') }
    $s
})
if ($LogFile) {
    $logDir = Split-Path -Parent $LogFile
    if ($logDir) { New-Item -ItemType Directory -Force -Path $logDir | Out-Null }
    $logBody = @("cmd: $RvmVerifyExe $($cliArgs -join ' ')", "password_env: RVM_VERIFY_PASSWORD=<REDACTED>", "raw_exit: $rawExit", '---') + $sanitizedOutput
    [IO.File]::WriteAllText($LogFile, (($logBody -join "`n") + "`n"), (New-Object Text.UTF8Encoding($false)))
}

$reportExists = Test-Path -LiteralPath $Report -PathType Leaf
$reportObj = $null
if ($reportExists) {
    try { $reportObj = Get-Content -LiteralPath $Report -Raw -Encoding UTF8 | ConvertFrom-Json }
    catch { $reportObj = $null }
}

$outcome = Resolve-RvmCompareOutcome -ExitCode $rawExit -ReportExists $reportExists -ReportObj $reportObj -AllowZeroCompared:$AllowZeroCompared
Write-Host "RVM 判定：$($outcome.verdict)（$($outcome.reason)）"
exit $outcome.exit_code
