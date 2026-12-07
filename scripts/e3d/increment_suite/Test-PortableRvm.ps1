#requires -Version 7
<#
.SYNOPSIS
    PR-2 便携 RVM 对拍与单入口包装自动化测试（离线零 E3D、零 SurrealDB）。
#>
$ErrorActionPreference = 'Stop'
$suiteDir = $PSScriptRoot
$repo = (Resolve-Path -LiteralPath (Join-Path $suiteDir '..\..\..')).Path

$passed = 0
$failed = 0
function Assert-True([bool]$Cond, [string]$Name, [string]$Detail = '') {
    if ($Cond) { $script:passed++; Write-Host "  PASS  $Name" }
    else { $script:failed++; Write-Host "  FAIL  $Name  $Detail" }
}

$tmpRoot = Join-Path $repo "output\test-portable-rvm-$PID"
if (Test-Path -LiteralPath $tmpRoot) { Remove-Item -LiteralPath $tmpRoot -Recurse -Force }
New-Item -ItemType Directory -Force -Path $tmpRoot | Out-Null

try {
    # 1. Compare-SuiteRvmTruth -SiteOriginMm single-subtraction verification on real 725/727/730 snapshots
    $snap725 = Join-Path $repo 'tests\fixtures\sessions\ams8000-equi-move-chain\rvm-truth\725.json'
    $snap727 = Join-Path $repo 'tests\fixtures\sessions\ams8000-equi-move-chain\rvm-truth\727.json'
    $snap730 = Join-Path $repo 'tests\fixtures\sessions\ams8000-equi-move-chain\rvm-truth\730.json'

    $repSame = Join-Path $tmpRoot 'same.json'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Compare-SuiteRvmTruth.ps1') `
        -Before $snap725 -After $snap730 -Root '/1RX03-EQUI' -SiteOriginMm '1000,2000,500' -Report $repSame -Quiet
    $jSame = Get-Content -LiteralPath $repSame -Raw -Encoding UTF8 | ConvertFrom-Json
    Assert-True ($LASTEXITCODE -eq 0 -and $jSame.counts.unchanged -eq 1 -and $jSame.counts.moved -eq 0) 'Compare-SuiteRvmTruth 725 vs 730 unchanged with SiteOriginMm'

    $repMove = Join-Path $tmpRoot 'move.json'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Compare-SuiteRvmTruth.ps1') `
        -Before $snap725 -After $snap727 -Root '/1RX03-EQUI' -SiteOriginMm '1000,2000,500' -Report $repMove -Quiet
    $jMove = Get-Content -LiteralPath $repMove -Raw -Encoding UTF8 | ConvertFrom-Json
    $movedKey = @($jMove.moved.PSObject.Properties.Name)[0]
    $shiftZ = [double]$jMove.moved.$movedKey[2]
    Assert-True ($LASTEXITCODE -eq 0 -and [math]::Abs($shiftZ - 500.0) -lt 0.01) "Compare-SuiteRvmTruth 725->727 shiftZ=$shiftZ with SiteOriginMm"

    # Synthetic model checking relative AABB expectation after single origin subtraction + DelegateBlind
    $modelPath = Join-Path $tmpRoot 'mini-truth.json'
    $raw727 = Get-Content -LiteralPath $snap727 -Raw -Encoding UTF8 | ConvertFrom-Json
    $box727 = @($raw727.members | Where-Object { $null -ne $_.aabb_world_mm })[0].aabb_world_mm
    $relAabb = @(($box727[0] - 1000), ($box727[1] - 2000), ($box727[2] - 500), ($box727[3] - 1000), ($box727[4] - 2000), ($box727[5] - 500))
    $miniModel = [ordered]@{
        tolerances = [ordered]@{ aabb_mm = 1.0 }
        legs       = [ordered]@{
            'test/rel_leg.mac'   = [ordered]@{ resized = [ordered]@{ $movedKey = $relAabb }; unchanged_elsewhere = $true }
            'test/blind_leg.mac' = [ordered]@{ aabb_blind = $true; note = 'delegate to attr oracle' }
        }
    }
    Set-Content -LiteralPath $modelPath -Value ($miniModel | ConvertTo-Json -Depth 8) -Encoding utf8NoBOM

    $repRel = Join-Path $tmpRoot 'rel.json'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Compare-SuiteRvmTruth.ps1') `
        -Before $snap725 -After $snap727 -Model $modelPath -Leg 'test/rel_leg.mac' -Root '/1RX03-EQUI' -SiteOriginMm '1000,2000,500' -Report $repRel -Quiet
    $jRel = Get-Content -LiteralPath $repRel -Raw -Encoding UTF8 | ConvertFrom-Json
    Assert-True ($LASTEXITCODE -eq 0 -and $jRel.verdict -eq 'pass') 'Compare-SuiteRvmTruth relative AABB matches after SiteOriginMm subtraction'

    $repBlind = Join-Path $tmpRoot 'blind.json'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Compare-SuiteRvmTruth.ps1') `
        -Before $snap725 -After $snap730 -Model $modelPath -Leg 'test/blind_leg.mac' -Root '/1RX03-EQUI' -DelegateBlind -Report $repBlind -Quiet
    $jBlind = Get-Content -LiteralPath $repBlind -Raw -Encoding UTF8 | ConvertFrom-Json
    Assert-True ($LASTEXITCODE -eq 0 -and $jBlind.verdict -eq 'blind_delegated') "Compare-SuiteRvmTruth -DelegateBlind emits blind_delegated ($($jBlind.verdict))"

    # 2. Invoke-PortableRvmVerify.ps1 outcome matrix + credential redaction
    $dummyRvm = Join-Path $tmpRoot 'dummy.rvm'
    Set-Content -LiteralPath $dummyRvm -Value 'RVM' -NoNewline

    $mockCmd = Join-Path $tmpRoot 'mock_rvm_verify.cmd'
    $mockPy = Join-Path $tmpRoot 'mock_rvm_verify.py'
    Set-Content -LiteralPath $mockPy -Value @'
import json, os, sys
mode = os.environ.get('MOCK_RVM_MODE', 'pass')
rep = None
for i, a in enumerate(sys.argv):
    if a == '--report' and i + 1 < len(sys.argv):
        rep = sys.argv[i + 1]
print('mock args:', ' '.join(sys.argv[1:]))
print('mock env password present:', bool(os.environ.get('RVM_VERIFY_PASSWORD')))
if mode == 'pass':
    json.dump({'summary': {'compared': 2, 'missing_in_gen': 0, 'extra_in_gen': 0}}, open(rep, 'w'))
    sys.exit(0)
elif mode == 'diff':
    json.dump({'summary': {'compared': 2, 'missing_in_gen': 0, 'extra_in_gen': 1}}, open(rep, 'w'))
    sys.exit(1)
elif mode == 'delete_ok':
    json.dump({'summary': {'baseline_scope': 'narrow', 'compared': 0, 'missing_in_gen': 0, 'extra_in_gen': 0, 'exempt_unresolved': 0, 'tubes_missing_in_gen': 0, 'unsupported_checks': []}}, open(rep, 'w'))
    sys.exit(1)
elif mode == 'delete_bad_scope':
    json.dump({'summary': {'baseline_scope': 'wide', 'compared': 0, 'missing_in_gen': 0, 'extra_in_gen': 0, 'exempt_unresolved': 0, 'tubes_missing_in_gen': 0, 'unsupported_checks': ['world_rotation']}}, open(rep, 'w'))
    sys.exit(1)
elif mode == 'crash_no_report':
    print('fatal error before report')
    sys.exit(1)
'@ -Encoding utf8NoBOM
    Set-Content -LiteralPath $mockCmd -Value "@echo off`r`npython `"$mockPy`" %*`r`nexit /b %ERRORLEVEL%`r`n" -Encoding ascii

    $common = @{
        RvmVerifyExe = $mockCmd; Snapshot = $snap725; Rvm = $dummyRvm
        Url = 'ws://127.0.0.1:9999'; Namespace = '9999'; Database = 'PortableTest'; User = 'tester'; Password = 'SuperSecretPwdValue'
    }

    $env:MOCK_RVM_MODE = 'pass'
    $logPass = Join-Path $tmpRoot 'pass.log'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-PortableRvmVerify.ps1') @common -Report (Join-Path $tmpRoot 'r_pass.json') -LogFile $logPass | Out-Null
    $rcPass = $LASTEXITCODE
    $logText = Get-Content -LiteralPath $logPass -Raw -Encoding UTF8
    Assert-True ($rcPass -eq 0) "Invoke-PortableRvmVerify pass -> exit 0 (got $rcPass)"
    Assert-True (-not $logText.Contains('SuperSecretPwdValue') -and $logText.Contains('<REDACTED>') -and $logText.Contains('mock env password present: True') -and -not ($logText -match '--password')) 'Invoke-PortableRvmVerify passes password via env var and never CLI/log'

    $env:MOCK_RVM_MODE = 'diff'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-PortableRvmVerify.ps1') @common -Report (Join-Path $tmpRoot 'r_diff.json') | Out-Null
    Assert-True ($LASTEXITCODE -eq 1) "Invoke-PortableRvmVerify real diff -> exit 1 (got $LASTEXITCODE)"

    $env:MOCK_RVM_MODE = 'crash_no_report'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-PortableRvmVerify.ps1') @common -Report (Join-Path $tmpRoot 'r_err.json') | Out-Null
    Assert-True ($LASTEXITCODE -eq 2) "Invoke-PortableRvmVerify exit 1 without report -> exit 2 error (got $LASTEXITCODE)"

    $env:MOCK_RVM_MODE = 'delete_ok'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-PortableRvmVerify.ps1') @common -Report (Join-Path $tmpRoot 'r_del.json') -AllowZeroCompared | Out-Null
    Assert-True ($LASTEXITCODE -eq 0) "Invoke-PortableRvmVerify delete leg narrow+clean -> exit 0 (got $LASTEXITCODE)"

    $env:MOCK_RVM_MODE = 'delete_bad_scope'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-PortableRvmVerify.ps1') @common -Report (Join-Path $tmpRoot 'r_del_bad.json') -AllowZeroCompared | Out-Null
    Assert-True ($LASTEXITCODE -eq 1) "M8: Invoke-PortableRvmVerify rejects wide/unsupported under -AllowZeroCompared (got $LASTEXITCODE)"

    $env:MOCK_RVM_MODE = 'pass'
    $httpLog = Join-Path $tmpRoot 'http_ws.log'
    $httpArgs = $common.Clone()
    $httpArgs.Url = 'http://127.0.0.1:19999'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-PortableRvmVerify.ps1') @httpArgs -Report (Join-Path $tmpRoot 'r_http.json') -LogFile $httpLog | Out-Null
    $httpLogText = Get-Content -LiteralPath $httpLog -Raw -Encoding UTF8
    Assert-True ($LASTEXITCODE -eq 0 -and $httpLogText.Contains('--url ws://127.0.0.1:19999')) 'Invoke-PortableRvmVerify normalizes http:// to ws:// for rvm_verify' ($httpLogText)

    $httpsLog = Join-Path $tmpRoot 'https_wss.log'
    $httpsArgs = $common.Clone()
    $httpsArgs.Url = 'https://127.0.0.1:19443'
    & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-PortableRvmVerify.ps1') @httpsArgs -Report (Join-Path $tmpRoot 'r_https.json') -LogFile $httpsLog | Out-Null
    $httpsLogText = Get-Content -LiteralPath $httpsLog -Raw -Encoding UTF8
    Assert-True ($LASTEXITCODE -eq 0 -and $httpsLogText.Contains('--url wss://127.0.0.1:19443')) 'Invoke-PortableRvmVerify normalizes https:// to wss:// for rvm_verify' ($httpsLogText)

    & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-PortableRvmVerify.ps1') @common -Report (Join-Path $tmpRoot 'r_blind.json') -BlindDelegated | Out-Null
    $bRep = Get-Content -LiteralPath (Join-Path $tmpRoot 'r_blind.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    Assert-True ($LASTEXITCODE -eq 0 -and $bRep.verdict -eq 'blind_delegated') 'Invoke-PortableRvmVerify -BlindDelegated -> exit 0 & blind_delegated'
}
finally {
    Remove-Item Env:MOCK_RVM_MODE -ErrorAction SilentlyContinue
    if (Test-Path -LiteralPath $tmpRoot) { Remove-Item -LiteralPath $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue }
}

Write-Host "`nSummary: $passed passed, $failed failed."
exit $(if ($failed -eq 0) { 0 } else { 1 })
