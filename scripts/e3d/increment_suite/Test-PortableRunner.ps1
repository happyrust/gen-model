#requires -Version 7
<#
.SYNOPSIS
    PR-1 / PR-3 便携目标运行器与静态契约自动化测试（离线零 E3D 启动）。
#>
$ErrorActionPreference = 'Stop'
$suiteDir = $PSScriptRoot
$repo = (Resolve-Path -LiteralPath (Join-Path $suiteDir '..\..\..')).Path
. (Join-Path $suiteDir 'SuitePortable.ps1')

$passed = 0
$failed = 0
function Assert-True([bool]$Cond, [string]$Name, [string]$Detail = '') {
    if ($Cond) {
        $script:passed++
        Write-Host "  PASS  $Name"
    }
    else {
        $script:failed++
        Write-Host "  FAIL  $Name  $Detail"
    }
}

$tmpRoot = Join-Path $repo "output\test-portable-runner-$PID"
if (Test-Path -LiteralPath $tmpRoot) { Remove-Item -LiteralPath $tmpRoot -Recurse -Force }
New-Item -ItemType Directory -Force -Path $tmpRoot | Out-Null

try {
    # 1. Stage assignment & parsing
    $p1 = Split-SuiteStepPhase -Spec 'phase=init:portable/init_host.mac@8000'
    Assert-True ($p1.phase -eq 'init' -and $p1.spec -eq 'portable/init_host.mac@8000') 'Split-SuiteStepPhase explicit phase'
    $badPhase = $false
    try { [void](Split-SuiteStepPhase -Spec 'phase=bogus:x.mac') } catch { $badPhase = $true }
    Assert-True $badPhase 'Split-SuiteStepPhase rejects invalid phase'

    $inferredInit = Resolve-SuiteStepPhase -ExplicitPhase '' -Kind 'write' -Spec 'portable/init_host.mac@8000'
    $inferredAdm = Resolve-SuiteStepPhase -ExplicitPhase '' -Kind 'probe' -Spec 'adm:portable/init_dedicated_admin.mac'
    $inferredRestore = Resolve-SuiteStepPhase -ExplicitPhase '' -Kind 'write' -Spec 'xform/move_restore.mac'
    Assert-True ($inferredInit -eq 'init' -and $inferredAdm -eq 'admin' -and $inferredRestore -eq 'restore') 'Resolve-SuiteStepPhase deterministic inference'

    # 2. Portable macro contract positive & negative tests
    foreach ($mac in (Get-ChildItem -LiteralPath (Join-Path $suiteDir 'portable') -Filter '*.mac' | Sort-Object Name)) {
        $mode = if ($mac.Name -match '_admin') { 'admin' } else { 'design' }
        $txt = Get-Content -LiteralPath $mac.FullName -Raw -Encoding UTF8
        $errs = @(Test-PortableMacroContract -TemplateText $txt -Label $mac.Name -Mode $mode)
        Assert-True ($errs.Count -eq 0) "Portable macro passes contract: $($mac.Name)" ($errs -join '; ')
    }

    $badMacroPath = Join-Path $tmpRoot 'bad_apply.mac'
    $badMacroText = @"
ALPHA LOG "{{LOG_PATH}}" OVER
{{WORLD_ANCHOR}}
/1RX03-EQUI
COPY /C-OR-1R345-C
=13244/108852
{{UNKNOWN_VAR}}
SAVEWORK 'one'
SAVEWORK 'two'
QUIT
`$P BAD-DONE
ALPHA LOG END
"@
    Set-Content -LiteralPath $badMacroPath -Value $badMacroText -Encoding utf8NoBOM
    $negErrs = @(Test-PortableMacroContract -TemplateText $badMacroText -Label 'bad_apply.mac' -Mode 'design')
    $negJoined = $negErrs -join "`n"
    foreach ($rule in @('no_world_anchor', 'no_prod_navigation', 'no_prod_copy', 'no_hardcoded_refno', 'allowed_placeholders', 'single_savework', 'no_session_exit')) {
        Assert-True ($negJoined -match "\[$rule\]") "Contract catches [$rule]" $negJoined
    }

    # 3. Business DB SHA256 invariance helper
    $fakeProj = Join-Path $tmpRoot 'FakeProj'
    $fakeCodeDir = Join-Path $fakeProj 'fp000'
    New-Item -ItemType Directory -Force -Path $fakeCodeDir | Out-Null
    Set-Content -LiteralPath (Join-Path $fakeCodeDir 'fp8000_0001') -Value 'biz-data-v1' -NoNewline
    Set-Content -LiteralPath (Join-Path $fakeCodeDir 'fp9901_0001') -Value 'dedicated-v1' -NoNewline
    Set-Content -LiteralPath (Join-Path $fakeCodeDir 'fpsys') -Value 'sys-v1' -NoNewline
    Set-Content -LiteralPath (Join-Path $fakeCodeDir 'fpcom') -Value 'com-v1' -NoNewline
    $hBefore = Get-BusinessDbFileHashes -ProjectDir $fakeProj -ProjectCode 'FP' -ExcludeDbnums @(9901)
    Assert-True ($hBefore.Contains('fp8000_0001') -and -not $hBefore.Contains('fp9901_0001') -and -not $hBefore.Contains('fpsys') -and -not $hBefore.Contains('fpcom')) 'Only numbered business DBs hashed (control DBs fpsys/fpcom and dedicated DB excluded)'
    Set-Content -LiteralPath (Join-Path $fakeCodeDir 'fp9901_0001') -Value 'dedicated-v2-mutated' -NoNewline
    Set-Content -LiteralPath (Join-Path $fakeCodeDir 'fpsys') -Value 'sys-v2-admin-create-db' -NoNewline
    Set-Content -LiteralPath (Join-Path $fakeCodeDir 'fpcom') -Value 'com-v2-login' -NoNewline
    $hAfterOk = Get-BusinessDbFileHashes -ProjectDir $fakeProj -ProjectCode 'FP' -ExcludeDbnums @(9901)
    Assert-True ((Compare-BusinessDbFileHashes -Before $hBefore -After $hAfterOk).Count -eq 0) 'Business DB hashes unchanged when dedicated DB and control DBs (sys/com) change'
    Set-Content -LiteralPath (Join-Path $fakeCodeDir 'fp8000_0001') -Value 'biz-data-v2-CORRUPT' -NoNewline
    $hAfterBad = Get-BusinessDbFileHashes -ProjectDir $fakeProj -ProjectCode 'FP' -ExcludeDbnums @(9901)
    Assert-True ((Compare-BusinessDbFileHashes -Before $hBefore -After $hAfterBad).Count -eq 1) 'Business DB hash diff detects 1-byte mutation'

    # 4. End-to-end Invoke-SuiteMacro.ps1 -Target -CheckOnly via INCR_SUITE_LOCAL_CONFIG (host & dedicated)
    $runsDir = Join-Path $tmpRoot 'runs'
    $cfgPath = Join-Path $tmpRoot 'local-portable.json'
    $cfgObj = [ordered]@{
        round             = 'test-portable'
        workspace         = $tmpRoot
        runs_dir          = $runsDir
        install_dir       = (Join-Path $tmpRoot 'fake-e3d')
        admin_install_dir = (Join-Path $tmpRoot 'fake-admin')
        l3_exe            = (Join-Path $tmpRoot 'bin\l3_suite.exe')
        fixture_exe       = (Join-Path $tmpRoot 'bin\db_session_fixture.exe')
        targets           = [ordered]@{
            ams_host = [ordered]@{
                mode                = 'host'
                host_mode_confirmed = $true
                root                = $tmpRoot
                project_name        = 'FakeProj'
                project_code        = 'FP'
                mdb                 = '/ALL'
                default_dbnum       = 8000
                world_refno         = '24384/0'
                site_origin         = 'E 500000 N 500000 U 0'
                dbs                 = [ordered]@{ '8000' = 'fp000\fp8000_0001' }
            }
            ams_ded = [ordered]@{
                mode         = 'dedicated'
                root         = $tmpRoot
                project_name = 'FakeProj'
                project_code = 'FP'
                mdb          = '/ALL'
                world_refno  = '26285/0'
                site_origin  = 'E 600000 N 600000 U 0'
                dedicated    = [ordered]@{
                    team    = 'AIOSPT'
                    db_name = 'PTDESI1'
                    dbno    = 6991
                    mdb     = '/ALL'
                    keep_db = $false
                }
            }
            unconfirmed_host = [ordered]@{
                mode         = 'host'
                root         = $tmpRoot
                project_name = 'FakeProj'
                project_code = 'FP'
                mdb          = '/ALL'
            }
        }
    }
    Set-Content -LiteralPath $cfgPath -Value ($cfgObj | ConvertTo-Json -Depth 8) -Encoding utf8NoBOM
    Set-Content -LiteralPath (Join-Path $fakeProj 'evarsFakeProj.bat') -Value 'rem fake evars' -Encoding ascii

    $prevEnv = $env:INCR_SUITE_LOCAL_CONFIG
    $env:INCR_SUITE_LOCAL_CONFIG = $cfgPath
    try {
        # Host mode -CheckOnly pass
        $outHost = & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label host-ok -Target ams_host -CheckOnly `
            -Macro 'phase=init:portable/init_host.mac@8000,phase=baseline:export:{{RUN_PREFIX}}-ROOT,phase=teardown:portable/teardown_host.mac@8000,phase=probe:portable/probe_residue.mac' 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'Invoke-SuiteMacro -Target ams_host -CheckOnly passes via INCR_SUITE_LOCAL_CONFIG' ($outHost -join "`n")

        $planFile = Get-ChildItem -LiteralPath $runsDir -Recurse -Filter 'check-plan.json' | Sort-Object LastWriteTime | Select-Object -Last 1
        Assert-True ($null -ne $planFile) 'check-plan.json emitted in -CheckOnly mode'
        if ($planFile) {
            $planJson = Get-Content -LiteralPath $planFile.FullName -Raw -Encoding UTF8 | ConvertFrom-Json
            $phases = @($planJson.steps | ForEach-Object phase) -join ','
            Assert-True ($phases -eq 'init,baseline,teardown,probe') "check-plan.json phases match ($phases)"
            Assert-True ($planJson.target_mode -eq 'host') "check-plan.json target_mode=host ($($planJson.target_mode))"
        }

        # Dedicated mode + adm: routing -CheckOnly pass
        $outDed = & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label ded-ok -Target ams_ded -CheckOnly `
            -Macro 'phase=init:adm:portable/init_dedicated_admin.mac,phase=init:portable/init_dedicated_design.mac@6991,phase=teardown:portable/teardown_dedicated_design.mac@6991,phase=teardown:adm:portable/teardown_dedicated_admin.mac' 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'Invoke-SuiteMacro -Target ams_ded adm: + design -CheckOnly passes' ($outDed -join "`n")

        # Negative test: -Target rejects violating macro with exit code 2
        $outBad = & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label bad-check -Target ams_host -CheckOnly `
            -Macro $badMacroPath 2>&1
        $outBadText = $outBad -join "`n"
        Assert-True ($LASTEXITCODE -eq 2 -and $outBadText -match 'no_world_anchor' -and $outBadText -match 'no_prod_copy') 'Invoke-SuiteMacro -Target rejects violations with exit 2 and rule names' $outBadText

        # Negative test: unconfirmed host target rejected when not -CheckOnly
        $unconfirmedRejected = $false
        try {
            [void](Resolve-TargetExecutionContext -Config ($cfgObj | ConvertTo-Json -Depth 8 | ConvertFrom-Json) -TargetName 'unconfirmed_host')
        }
        catch {
            if ($_.Exception.Message -match 'ConfirmHostMode') { $unconfirmedRejected = $true }
        }
        Assert-True $unconfirmedRejected 'Host mode requires explicit confirmation unless -ConfirmHostMode / host_mode_confirmed'

        # Regression H3: wildcard/short RunPrefix and malformed site_origin rejected
        $badPrefixRejected = $false
        try { [void](Resolve-TargetExecutionContext -Config ($cfgObj | ConvertTo-Json -Depth 8 | ConvertFrom-Json) -TargetName 'ams_host' -RunPrefixOverride '/*' -CheckOnly) } catch { $badPrefixRejected = $true }
        Assert-True $badPrefixRejected 'H3: wildcard RunPrefix /* rejected'

        $badOriginRejected = $false
        try { [void](Resolve-TargetExecutionContext -Config ($cfgObj | ConvertTo-Json -Depth 8 | ConvertFrom-Json) -TargetName 'ams_host' -SiteOriginOverride "E 0 N 0 U 0`nDELETE SITE" -CheckOnly) } catch { $badOriginRejected = $true }
        Assert-True $badOriginRejected 'H3: newline PML injection in SiteOrigin rejected'

        $trailingNlOrigin = $false
        try { [void](Resolve-TargetExecutionContext -Config ($cfgObj | ConvertTo-Json -Depth 8 | ConvertFrom-Json) -TargetName 'ams_host' -SiteOriginOverride "E 0`nN 0 U 0" -CheckOnly) } catch { $trailingNlOrigin = $true }
        Assert-True $trailingNlOrigin 'R2-1: internal newline in SiteOrigin rejected'

        $trailingNlPrefix = $false
        try { [void](Resolve-TargetExecutionContext -Config ($cfgObj | ConvertTo-Json -Depth 8 | ConvertFrom-Json) -TargetName 'ams_host' -RunPrefixOverride "/AIOS-PT-ABC`n" -CheckOnly) } catch { $trailingNlPrefix = $true }
        Assert-True $trailingNlPrefix 'R2-1: trailing newline in RunPrefix rejected (\z anchor)'

        $outVarBypass = & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label var-bypass -Target ams_host -CheckOnly -Var 'RUN_PREFIX=/*' `
            -Macro 'portable/teardown_host.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 2) "R2-1: -Var RUN_PREFIX=/* rejected under -Target (exit=$LASTEXITCODE)" ($outVarBypass -join "`n")

        $outStemBypass = & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label stem-bypass -Target ams_host -CheckOnly -Var 'RUN_PREFIX_STEM=evil' `
            -Macro 'portable/teardown_host.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 2) "Round 7: -Var RUN_PREFIX_STEM=evil rejected under -Target (exit=$LASTEXITCODE)" ($outStemBypass -join "`n")

        $outLowerBypass = & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label lower-bypass -Target ams_host -CheckOnly -Var 'RUN_PREFIX_LOWER=/evil' `
            -Macro 'portable/teardown_host.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 2) "PR-12: -Var RUN_PREFIX_LOWER=/evil rejected under -Target (exit=$LASTEXITCODE)" ($outLowerBypass -join "`n")

        $outMultiNoPrefix = & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label multi-noprefix -Target ams_host -CheckOnly `
            -Macro 'portable/cases/window_two_saves_apply.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 2) "PR-12: two-SAVEWORK macro without multisave: rejected (exit=$LASTEXITCODE)" ($outMultiNoPrefix -join "`n")

        $outMultiOk = & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label multi-ok -Target ams_host -CheckOnly `
            -Macro 'multisave:portable/cases/window_two_saves_apply.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 0) "PR-12: multisave: prefix allows valid 2-SAVEWORK leg (exit=$LASTEXITCODE)" ($outMultiOk -join "`n")

        $outMultiBadCount = & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label multi-badcount -Target ams_host -CheckOnly `
            -Macro 'multisave:portable/teardown_host.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 2) "PR-12: multisave: on 1-SAVEWORK macro rejected (exit=$LASTEXITCODE)" ($outMultiBadCount -join "`n")

        $outT3Core = & pwsh -NoProfile -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Target ams_host -Who T1 -Label w1-t3-core-check -Batch w1-t3-core -CheckOnly 2>&1
        $outT3CoreText = ($outT3Core -join "`n")
        Assert-True ($LASTEXITCODE -eq 0) "PR-12: Run-PortableIncrement -Batch w1-t3-core -CheckOnly passes (exit=$LASTEXITCODE)" $outT3CoreText
        $t3PlanFile = Get-ChildItem -LiteralPath $runsDir -Recurse -Filter 'check-plan.json' | Where-Object { $_.Directory.Name -like '*-w1-t3-core-check' } | Sort-Object LastWriteTime | Select-Object -Last 1
        Assert-True ($null -ne $t3PlanFile) 'PR-12: w1-t3-core -CheckOnly emits check-plan.json'
        if ($t3PlanFile) {
            $t3Plan = Get-Content -LiteralPath $t3PlanFile.FullName -Raw -Encoding UTF8 | ConvertFrom-Json
            $msSteps = @($t3Plan.steps | Where-Object { $_.allow_multi_save -eq $true })
            $noopSteps = @($t3Plan.steps | Where-Object { $_.allow_noop_savework -eq $true })
            Assert-True ($msSteps.Count -eq 1 -and $msSteps[0].spec -eq 'portable/cases/window_two_saves_apply.mac@8000') "PR-12: w1-t3-core sets allow_multi_save only on window_two_saves_apply.mac (count=$($msSteps.Count))"
            Assert-True ($noopSteps.Count -eq 1 -and $noopSteps[0].spec -eq 'portable/cases/window_save_nochange.mac@8000') "PR-12: w1-t3-core sets allow_noop_savework only on window_save_nochange.mac (count=$($noopSteps.Count))"
        }

        $outT3UdaSkip = & pwsh -NoProfile -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Target ams_host -Who T1 -Label w1-t3-uda-skip -Batch w1-t3-uda -CheckOnly 2>&1
        $outT3UdaText = ($outT3UdaSkip -join "`n")
        Assert-True ($LASTEXITCODE -eq 0 -and ($outT3UdaText -match 'SKIP A10-uda-text') -and ($outT3UdaText -match 'SKIP A10-uda-unset') -and ($outT3UdaText -match 'SKIP A11-same-value')) 'PR-12: w1-t3-uda skips all 3 without uda_text capability' $outT3UdaText

        $outAdmDryRun = & pwsh -NoProfile -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label adm-dry -Target ams_ded -CheckOnly -DryRun `
            -Macro 'adm:portable/init_dedicated_admin.mac' 2>&1
        Assert-True ($LASTEXITCODE -eq 2) "R2-3: adm: rejected under -DryRun (exit=$LASTEXITCODE)" ($outAdmDryRun -join "`n")

        $outWhoTrav = & pwsh -NoProfile -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Who '../escape' -Label trav -Target ams_host -CheckOnly 2>&1
        Assert-True ($LASTEXITCODE -ne 0) 'R2-6: Run-PortableIncrement rejects path traversal -Who' ($outWhoTrav -join "`n")

        $ps51Exit = & powershell -NoProfile -Command "[BitConverter]::ToUInt32([BitConverter]::GetBytes([int]-1073741819), 0)"
        Assert-True ($LASTEXITCODE -eq 0 -and ([string]$ps51Exit).Trim() -eq '3221225477') "R2-2: Windows PowerShell 5.1 unsigned exit conversion ($ps51Exit)"

        # Regression M6: dedicated.mdb propagates to context.mdb and MdbOverride wins
        $cfgDedMdb = $cfgObj | ConvertTo-Json -Depth 8 | ConvertFrom-Json
        $cfgDedMdb.targets.ams_ded.dedicated.mdb = '/PT_ONLY'
        $ctxDedMdb = Resolve-TargetExecutionContext -Config $cfgDedMdb -TargetName 'ams_ded' -CheckOnly
        Assert-True ($ctxDedMdb.mdb -eq '/PT_ONLY' -and $ctxDedMdb.dedicated.mdb -eq '/PT_ONLY') 'M6: dedicated.mdb aligned for DESIGN and ADMIN'
        $ctxDedOverride = Resolve-TargetExecutionContext -Config $cfgDedMdb -TargetName 'ams_ded' -MdbOverride '/OVERRIDE' -CheckOnly
        Assert-True ($ctxDedOverride.mdb -eq '/OVERRIDE' -and $ctxDedOverride.dedicated.mdb -eq '/OVERRIDE') 'M6: -Mdb overrides dedicated.mdb'

        # 5. Run-PortableIncrement.ps1 -CheckOnly -RunTier1Gate (both host and dedicated)
        $outOrchHost = & pwsh -NoProfile -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Who TEST -Label orch-host -Target ams_host -CheckOnly -RunTier1Gate 2>&1
        Assert-True ($LASTEXITCODE -eq 0 -and ($outOrchHost -join "`n") -match '6/6') 'Run-PortableIncrement.ps1 -Target ams_host -CheckOnly -RunTier1Gate passes' ($outOrchHost -join "`n")

        $outOrchDed = & pwsh -NoProfile -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Who TEST -Label orch-ded -Target ams_ded -CheckOnly 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'Run-PortableIncrement.ps1 -Target ams_ded -CheckOnly passes' ($outOrchDed -join "`n")

        # 6. New-SuiteReplayCase.ps1 phase-based start (excludes init & teardown)
        $fakeBatchDir = Join-Path $tmpRoot 'fake-batch'
        New-Item -ItemType Directory -Force -Path $fakeBatchDir | Out-Null
        $fakeFinal = Join-Path $tmpRoot 'fake-final.db'
        Set-Content -LiteralPath $fakeFinal -Value 'db' -NoNewline
        $fakeResult = [ordered]@{
            who         = 'TEST'
            label       = 'portable-phase'
            target_mode = 'host'
            copy        = 'ams_host'
            started     = '2026-12-04 17:00:00'
            verdict     = 'pass'
            steps       = @(
                [ordered]@{ index = 1; phase = 'init'; kind = 'write'; spec = 'portable/init_host.mac@8000'; dbs = @('8000'); sesno_before = @{ '8000' = 100 }; sesno_after = @{ '8000' = 102 }; refs = @{ '/AIOS-PT-EQ-A' = '24384/10' } },
                [ordered]@{ index = 2; phase = 'apply'; kind = 'write'; spec = 'xform/move_apply.mac@8000'; dbs = @('8000'); sesno_before = @{ '8000' = 102 }; sesno_after = @{ '8000' = 104 }; refs = @{} },
                [ordered]@{ index = 3; phase = 'restore'; kind = 'write'; spec = 'xform/move_restore.mac@8000'; dbs = @('8000'); sesno_before = @{ '8000' = 104 }; sesno_after = @{ '8000' = 105 }; refs = @{} },
                [ordered]@{ index = 4; phase = 'teardown'; kind = 'write'; spec = 'portable/teardown_host.mac@8000'; dbs = @('8000'); sesno_before = @{ '8000' = 105 }; sesno_after = @{ '8000' = 107 }; refs = @{} }
            )
        }
        Set-Content -LiteralPath (Join-Path $fakeBatchDir 'result.json') -Value ($fakeResult | ConvertTo-Json -Depth 8) -Encoding utf8NoBOM
        $replayOut = Join-Path $tmpRoot 'replay-case.json'
        $outReplay = & pwsh -NoProfile -File (Join-Path $suiteDir 'New-SuiteReplayCase.ps1') `
            -Batch $fakeBatchDir -Name 'portable-phase-case' -Final $fakeFinal -Out $replayOut -Units '/AIOS-PT-EQ-A' -LocalConfig $cfgPath 2>&1
        Assert-True ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $replayOut)) 'New-SuiteReplayCase.ps1 supports -Target phase-based batches' ($outReplay -join "`n")
        if (Test-Path -LiteralPath $replayOut) {
            $rj = Get-Content -LiteralPath $replayOut -Raw -Encoding UTF8 | ConvertFrom-Json
            $stepTos = @($rj.steps | ForEach-Object to) -join ','
            Assert-True ($rj.start -eq 102 -and $stepTos -eq '103,104,105') "Replay skeleton start=102 (after init), steps=103,104,105 (teardown excluded), got start=$($rj.start) steps=$stepTos"
        }

        # 8. E3D page-0 open + expunge counter mask (offset 380..387) vs real data/header mutation detection
        $mockDb = Join-Path $tmpRoot 'mock_ams7998_0001'
        $bytes = New-Object byte[] 4096
        for ($i = 0; $i -lt $bytes.Length; $i++) { $bytes[$i] = [byte](($i * 13) -band 0xFF) }
        [IO.File]::WriteAllBytes($mockDb, $bytes)
        $hBase = Get-E3dDbContentSha256 -FilePath $mockDb

        # Mutate ONLY E3D open (380..383) and EXPUNGE epoch (384..387) counters -> hash MUST stay identical
        $bytes[380] = 0; $bytes[381] = 0; $bytes[382] = 0x0B; $bytes[383] = 0xBC
        $bytes[384] = 0; $bytes[385] = 0; $bytes[386] = 0; $bytes[387] = 0x04
        [IO.File]::WriteAllBytes($mockDb, $bytes)
        $hCounterOnly = Get-E3dDbContentSha256 -FilePath $mockDb
        Assert-True ($hCounterOnly -eq $hBase) 'Get-E3dDbContentSha256 ignores E3D page-0 open/expunge counters at offset 380..387'

        # Mutate adjacent header byte 379 -> hash MUST change
        $bytes[379] = [byte]($bytes[379] -bxor 0x01)
        [IO.File]::WriteAllBytes($mockDb, $bytes)
        $h379 = Get-E3dDbContentSha256 -FilePath $mockDb
        Assert-True ($h379 -ne $hBase) 'Get-E3dDbContentSha256 detects mutation at offset 379'

        # Restore 379, mutate byte 388 -> hash MUST change
        $bytes[379] = [byte]($bytes[379] -bxor 0x01)
        $bytes[388] = [byte]($bytes[388] -bxor 0x01)
        [IO.File]::WriteAllBytes($mockDb, $bytes)
        $h388 = Get-E3dDbContentSha256 -FilePath $mockDb
        Assert-True ($h388 -ne $hBase) 'Get-E3dDbContentSha256 detects mutation at offset 388'

        # Restore 388, mutate data page byte 2048 -> hash MUST change
        $bytes[388] = [byte]($bytes[388] -bxor 0x01)
        $bytes[2048] = [byte]($bytes[2048] -bxor 0x01)
        [IO.File]::WriteAllBytes($mockDb, $bytes)
        $hData = Get-E3dDbContentSha256 -FilePath $mockDb
        Assert-True ($hData -ne $hBase) 'Get-E3dDbContentSha256 detects mutation in data page (>=2048)'

        # Reject out-of-range dedicated dbno (>7000) per E3D (1,252)
        $badDbnoCfg = $cfgObj | ConvertTo-Json -Depth 8 | ConvertFrom-Json
        $badDbnoCfg.targets.ams_ded.dedicated.dbno = 9901
        $threwDbno = $false
        try {
            $null = Resolve-TargetExecutionContext -Config $badDbnoCfg -TargetName 'ams_ded' -CheckOnly
        }
        catch { $threwDbno = ($_.Exception.Message -match '1\.\.7000') }
        Assert-True $threwDbno 'Resolve-TargetExecutionContext rejects dedicated.dbno > 7000'

        # 9. Portable manifest + PR-8/PR-9/PR-10 probe parser + requires skip/run logic + blank project unpack
        $pManifest = Read-PortableManifest -SuiteDir $suiteDir
        Assert-True ($pManifest.cases.Count -eq 200 -and [int]$pManifest.summary.batch_2a -eq 31 -and [int]$pManifest.summary.batch_2b -eq 7 -and [int]$pManifest.summary.batch_3a_nk -eq 8 -and [int]$pManifest.summary.batch_w1_t3_core -eq 23 -and [int]$pManifest.summary.batch_w1_t3_uda -eq 3 -and [int]$pManifest.summary.batch_w1_t4_t5 -eq 19 -and [int]$pManifest.summary.batch_w1_t5_core -eq 9 -and [int]$pManifest.summary.batch_w2_pipe_core -eq 10 -and [int]$pManifest.summary.batch_w2_t3_pipe -eq 14 -and [int]$pManifest.summary.batch_w2_t3_uda -eq 2 -and [int]$pManifest.summary.batch_w2_pipeconn -eq 3 -and [int]$pManifest.summary.batch_w3_cable -eq 2 -and [int]$pManifest.summary.batch_w3_support -eq 16 -and [int]$pManifest.summary.batch_w3_pjoi -eq 9 -and [int]$pManifest.summary.batch_w3_t5_stru -eq 5 -and [int]$pManifest.summary.batch_w3_t5_cmpf -eq 6 -and [int]$pManifest.summary.batch_w3_joint2 -eq 16 -and [int]$pManifest.summary.batch_w4_dual_db -eq 7 -and [int]$pManifest.summary.batch_w5_stress -eq 8 -and [int]$pManifest.summary.batch_4a_proto -eq 2) "Portable manifest loads 200 portable cases across all batches (total=$($pManifest.cases.Count))"

        # Full capability probe output -> pipe_spec + pipe_elbo + pipe_elbo_swap + pipe_nozz_conn + uda + uda_text + uda_bend_text + uda_zone_text + uda_zone_text_2
        $probeFull = Parse-PortableProbeLog -LogLines @(
            'PORTABLE-PROBE-CATA SPEC_COUNT=12',
            'PORTABLE-PROBE-CATA CATA_PSPE=/A3B',
            'PORTABLE-PROBE-CATA CATA_HSTU=/A3B/TUBE100',
            'PORTABLE-PROBE-CATA CATA_ELBO_SPRE=/A3B/ELBO100',
            'PORTABLE-PROBE-CATA CATA_ELBO_SPRE_2=/A3B/ELBO200',
            'PORTABLE-PROBE-CATA CATA_NOZZ_CATR=/NOZZ-BW/NZ1',
            'PORTABLE-PROBE-CATA CATA_NOZZ_PSPE=/A3B',
            'PORTABLE-PROBE-CATA CATA_FOUND=1',
            'PORTABLE-PROBE-UDA UDA_COUNT=5',
            'PORTABLE-PROBE-UDA UDA_EQUI_NAME=:EQNA',
            'PORTABLE-PROBE-UDA UDA_EQUI_TYPE=TEXT',
            'PORTABLE-PROBE-UDA UDA_BEND_NAME=:BMNT',
            'PORTABLE-PROBE-UDA UDA_ZONE_NAME=:Z1',
            'PORTABLE-PROBE-UDA UDA_ZONE_NAME_2=:Z2',
            'PORTABLE-PROBE-UDA UDA_FOUND=1'
        )
        Assert-True (($probeFull.capabilities -contains 'pipe_spec') -and ($probeFull.capabilities -contains 'pipe_elbo') -and ($probeFull.capabilities -contains 'pipe_elbo_swap') -and ($probeFull.capabilities -contains 'pipe_nozz_conn') -and ($probeFull.capabilities -contains 'uda') -and ($probeFull.capabilities -contains 'uda_text') -and ($probeFull.capabilities -contains 'uda_bend_text') -and ($probeFull.capabilities -contains 'uda_zone_text') -and ($probeFull.capabilities -contains 'uda_zone_text_2')) 'Parse-PortableProbeLog detects full Wave 2 pipe and UDA capabilities'
        Assert-True ($probeFull.vars['CATA_PSPE'] -eq '/A3B' -and $probeFull.vars['CATA_HSTU'] -eq '/A3B/TUBE100' -and $probeFull.vars['CATA_ELBO_SPRE_2'] -eq '/A3B/ELBO200' -and $probeFull.vars['CATA_NOZZ_CATR'] -eq '/NOZZ-BW/NZ1' -and $probeFull.vars['CATA_NOZZ_PSPE'] -eq '/A3B' -and $probeFull.vars['UDA_EQUI_NAME'] -eq ':EQNA' -and $probeFull.vars['UDA_BEND_NAME'] -eq ':BMNT' -and $probeFull.vars['UDA_ZONE_NAME_2'] -eq ':Z2') 'Parse-PortableProbeLog extracts validated CATA_* and UDA_* vars'

        # Single ZONE UDA must grant uda_zone_text only, NOT uda_zone_text_2
        $probeZone1 = Parse-PortableProbeLog -LogLines @(
            'PORTABLE-PROBE-CATA CATA_FOUND=0',
            'PORTABLE-PROBE-UDA UDA_EQUI_NAME=:EQNA',
            'PORTABLE-PROBE-UDA UDA_EQUI_TYPE=TEXT',
            'PORTABLE-PROBE-UDA UDA_ZONE_NAME=:Z1',
            'PORTABLE-PROBE-UDA UDA_ZONE_NAME_2=:Z1',
            'PORTABLE-PROBE-UDA UDA_FOUND=1'
        )
        Assert-True (($probeZone1.capabilities -contains 'uda_zone_text') -and -not ($probeZone1.capabilities -contains 'uda_zone_text_2')) 'Parse-PortableProbeLog rejects duplicate UDA_ZONE_NAME_2 for uda_zone_text_2'

        # Single-ELBO / identical-ELBO2 grants pipe_elbo only, NOT pipe_elbo_swap
        $probeSingleElbo = Parse-PortableProbeLog -LogLines @(
            'PORTABLE-PROBE-CATA CATA_PSPE=/A3B',
            'PORTABLE-PROBE-CATA CATA_HSTU=/A3B/TUBE100',
            'PORTABLE-PROBE-CATA CATA_ELBO_SPRE=/A3B/ELBO100',
            'PORTABLE-PROBE-CATA CATA_ELBO_SPRE_2=/A3B/ELBO100',
            'PORTABLE-PROBE-CATA CATA_FOUND=1',
            'PORTABLE-PROBE-UDA UDA_FOUND=0'
        )
        Assert-True (($probeSingleElbo.capabilities -contains 'pipe_elbo') -and -not ($probeSingleElbo.capabilities -contains 'pipe_elbo_swap')) 'Parse-PortableProbeLog rejects identical CATA_ELBO_SPRE_2 for pipe_elbo_swap'

        # Non-TEXT UDA must grant 'uda' only, NOT 'uda_text'
        $probeRealUda = Parse-PortableProbeLog -LogLines @(
            'PORTABLE-PROBE-CATA CATA_FOUND=0',
            'PORTABLE-PROBE-UDA UDA_COUNT=1',
            'PORTABLE-PROBE-UDA UDA_EQUI_NAME=:NUMUDA',
            'PORTABLE-PROBE-UDA UDA_EQUI_TYPE=REAL',
            'PORTABLE-PROBE-UDA UDA_FOUND=1'
        )
        Assert-True (($probeRealUda.capabilities -contains 'uda') -and -not ($probeRealUda.capabilities -contains 'uda_text')) 'Parse-PortableProbeLog gates uda_text strictly to TEXT UDA'

        # Partial capability (catalogue only, no UDA)
        $probePartial = Parse-PortableProbeLog -LogLines @(
            'PORTABLE-PROBE-CATA CATA_PSPE=/A3B',
            'PORTABLE-PROBE-CATA CATA_HSTU=/A3B/TUBE100',
            'PORTABLE-PROBE-CATA CATA_FOUND=1',
            'PORTABLE-PROBE-UDA UDA_FOUND=0'
        )
        Assert-True (($probePartial.capabilities -contains 'pipe_spec') -and -not ($probePartial.capabilities -contains 'uda')) 'Parse-PortableProbeLog handles partial hit (catalogue only, no UDA)'

        # Zero capability (blank project) + injection attempt rejected
        $probeZero = Parse-PortableProbeLog -LogLines @(
            'PORTABLE-PROBE-CATA CATA_PSPE=/A3B; DELETE SITE',
            'PORTABLE-PROBE-CATA CATA_HSTU=/A3B/TUBE',
            'PORTABLE-PROBE-CATA CATA_NOZZ_CATR=/NZ; EVIL',
            'PORTABLE-PROBE-CATA CATA_FOUND=1',
            'PORTABLE-PROBE-UDA UDA_EQUI_NAME=:BAD NAME',
            'PORTABLE-PROBE-UDA UDA_BEND_NAME=:B1;EVIL',
            'PORTABLE-PROBE-UDA UDA_ZONE_NAME=:Z1 EVIL',
            'PORTABLE-PROBE-UDA UDA_FOUND=1'
        )
        Assert-True ($probeZero.capabilities.Count -eq 0 -and $probeZero.vars.Count -eq 0) 'Parse-PortableProbeLog rejects malformed/injected CATA and UDA tokens'

        # Case-insensitive ZONE UDA duplicate rejection + Wave 3 stru/supp/cable capabilities & fail-closed switches
        $probeZoneCaseDup = Parse-PortableProbeLog -LogLines @(
            'PORTABLE-PROBE-CATA CATA_FOUND=0',
            'PORTABLE-PROBE-UDA UDA_EQUI_NAME=:EQNA',
            'PORTABLE-PROBE-UDA UDA_EQUI_TYPE=TEXT',
            'PORTABLE-PROBE-UDA UDA_ZONE_NAME=:Z1',
            'PORTABLE-PROBE-UDA UDA_ZONE_NAME_2=:z1',
            'PORTABLE-PROBE-UDA UDA_FOUND=1'
        )
        Assert-True (($probeZoneCaseDup.capabilities -contains 'uda_zone_text') -and -not ($probeZoneCaseDup.capabilities -contains 'uda_zone_text_2')) 'Parse-PortableProbeLog rejects case-only duplicate UDA_ZONE_NAME_2'

        $probeW3Full = Parse-PortableProbeLog -RequireComplete -RequireStru -RequireSupp -RequireCable -LogLines @(
            'PORTABLE-PROBE-CATA CATA_PSPE=/A3B',
            'PORTABLE-PROBE-CATA CATA_HSTU=/A3B/T1',
            'PORTABLE-PROBE-CATA CATA_HSTU_2=/A3B/T2',
            'PORTABLE-PROBE-CATA CATA_TEE_SPRE=/A3B/TEE1',
            'PORTABLE-PROBE-CATA CATA_FOUND=1',
            'PORTABLE-PROBE-CATA-DONE',
            'PORTABLE-PROBE-UDA UDA_FOUND=0',
            'PORTABLE-PROBE-UDA-DONE',
            'PORTABLE-PROBE-STRU CATA_STRU_PROF_SPRE=/STL/UB1',
            'PORTABLE-PROBE-STRU CATA_STRU_JOIN_SPRE=/JNT/J1',
            'PORTABLE-PROBE-STRU CATA_STRU_JOIN_SPRE_2=/JNT/J2',
            'PORTABLE-PROBE-STRU CATA_STRU_FIXI_SPRE=/FIX/F1',
            'PORTABLE-PROBE-STRU CATA_STRU_FIXI_SPRE_2=/FIX/F2',
            'PORTABLE-PROBE-STRU CATA_STRU_SBFI_SPRE=/WALL/SB1',
            'PORTABLE-PROBE-STRU CATA_STRU_FOUND=1',
            'PORTABLE-PROBE-STRU-DONE',
            'PORTABLE-PROBE-SUPP CATA_SUPP_ANCI_SPRE=/SUP/A1',
            'PORTABLE-PROBE-SUPP CATA_SUPP_ANCI_SPRE_2=/SUP/A2',
            'PORTABLE-PROBE-SUPP CATA_SUPP_PLAT_SPRE=/SUP/P1',
            'PORTABLE-PROBE-SUPP CATA_SUPP_FOUND=1',
            'PORTABLE-PROBE-SUPP-DONE',
            'PORTABLE-PROBE-CABLE CATA_CABLE_SPEC=/CABL/C1',
            'PORTABLE-PROBE-CABLE CATA_CWAY_SPEC=/CWAY/W1',
            'PORTABLE-PROBE-CABLE CATA_CABLE_FOUND=1',
            'PORTABLE-PROBE-CABLE-DONE'
        )
        Assert-True (($probeW3Full.capabilities -contains 'pipe_hstu_swap') -and ($probeW3Full.capabilities -contains 'pipe_tee') -and ($probeW3Full.capabilities -contains 'stru_spec') -and ($probeW3Full.capabilities -contains 'stru_joint') -and ($probeW3Full.capabilities -contains 'stru_joint_swap') -and ($probeW3Full.capabilities -contains 'stru_fixing') -and ($probeW3Full.capabilities -contains 'stru_fixing_swap') -and ($probeW3Full.capabilities -contains 'stru_sbfi') -and ($probeW3Full.capabilities -contains 'supp_spec') -and ($probeW3Full.capabilities -contains 'supp_plat') -and ($probeW3Full.capabilities -contains 'cable_spec')) 'Parse-PortableProbeLog parses Wave 3 stru/supp/cable and pipe swap/tee capabilities'
        Assert-True ($probeW3Full.vars['CATA_STRU_JOIN_SPRE_2'] -eq '/JNT/J2' -and $probeW3Full.vars['CATA_SUPP_PLAT_SPRE'] -eq '/SUP/P1' -and $probeW3Full.vars['CATA_CWAY_SPEC'] -eq '/CWAY/W1') 'Parse-PortableProbeLog extracts validated Wave 3 vars'

        $probeHstuCaseDup = Parse-PortableProbeLog -LogLines @(
            'PORTABLE-PROBE-CATA CATA_PSPE=/A3B',
            'PORTABLE-PROBE-CATA CATA_HSTU=/A3B/T1',
            'PORTABLE-PROBE-CATA CATA_HSTU_2=/a3b/t1',
            'PORTABLE-PROBE-CATA CATA_FOUND=1',
            'PORTABLE-PROBE-UDA UDA_FOUND=0'
        )
        Assert-True (($probeHstuCaseDup.capabilities -contains 'pipe_spec') -and -not ($probeHstuCaseDup.capabilities -contains 'pipe_hstu_swap')) 'Parse-PortableProbeLog rejects case-only duplicate CATA_HSTU_2 for pipe_hstu_swap'

        foreach ($reqFlag in @('RequireStru', 'RequireSupp', 'RequireCable')) {
            $threwMissing = $false
            try {
                $callParams = @{
                    LogLines = @('PORTABLE-PROBE-CATA CATA_FOUND=0', 'PORTABLE-PROBE-UDA UDA_FOUND=0')
                }
                $callParams[$reqFlag] = $true
                $null = Parse-PortableProbeLog @callParams
            }
            catch { $threwMissing = $true }
            Assert-True $threwMissing "Parse-PortableProbeLog -$reqFlag fails closed even without -RequireComplete"
        }

        # Case selection: blank project skips P8-pipe-bran-minimal, runs C01-move
        $selBlank = Resolve-PortableCaseSelection -Manifest $pManifest -CaseIds @('C01-move', 'P8-pipe-bran-minimal') -Capabilities @()
        Assert-True ($selBlank.runnable.Count -eq 1 -and $selBlank.runnable[0].id -eq 'C01-move' -and $selBlank.skipped.Count -eq 1 -and $selBlank.skipped[0].id -eq 'P8-pipe-bran-minimal' -and $selBlank.needs_probe) 'Resolve-PortableCaseSelection skips unsatisfied requires cleanly with reason'

        # Case selection: with pipe_spec capability, both run
        $selWithPipe = Resolve-PortableCaseSelection -Manifest $pManifest -CaseIds @('C01-move', 'P8-pipe-bran-minimal') -Capabilities @('pipe_spec')
        Assert-True ($selWithPipe.runnable.Count -eq 2 -and $selWithPipe.skipped.Count -eq 0) 'Resolve-PortableCaseSelection runs P8-pipe-bran-minimal when pipe_spec is present'

        # Case selection: P8-uda-equi-write requires uda_text specifically
        $selUdaOnly = Resolve-PortableCaseSelection -Manifest $pManifest -CaseIds @('P8-uda-equi-write') -Capabilities @('uda')
        Assert-True ($selUdaOnly.runnable.Count -eq 0 -and $selUdaOnly.skipped.Count -eq 1) 'Resolve-PortableCaseSelection skips P8-uda-equi-write when only non-TEXT uda present'
        $selUdaText = Resolve-PortableCaseSelection -Manifest $pManifest -CaseIds @('P8-uda-equi-write') -Capabilities @('uda', 'uda_text')
        Assert-True ($selUdaText.runnable.Count -eq 1 -and $selUdaText.skipped.Count -eq 0) 'Resolve-PortableCaseSelection runs P8-uda-equi-write when uda_text present'

        # Run-PortableIncrement.ps1 -Batch 2a,2b -CheckOnly validates all 38 migrated cases end-to-end
        $outBatchCheck = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'batch2-check' -Batch '2a,2b' -CheckOnly -LocalConfig $cfgPath 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'Run-PortableIncrement.ps1 -Batch 2a,2b -CheckOnly validates all 38 Batch 2 portable cases' ($outBatchCheck -join "`n")

        # Run-PortableIncrement.ps1 -Batch 3a-nk -CheckOnly validates all 8 migrated T6-name-keyed cases
        $outNkCheck = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'batch3a-nk-check' -Batch '3a-nk' -CheckOnly -LocalConfig $cfgPath 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'Run-PortableIncrement.ps1 -Batch 3a-nk -CheckOnly validates all 8 name-keyed portable cases' ($outNkCheck -join "`n")

        $outW2Skip = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'w2-pipe-skip' -Batch 'w2-pipe-core' -CheckOnly -LocalConfig $cfgPath 2>&1
        $outW2SkipText = ($outW2Skip -join "`n")
        Assert-True ($LASTEXITCODE -eq 0 -and ($outW2SkipText -match 'SKIP E04-spre-swap') -and ($outW2SkipText -match 'SKIP A8-qualified-spre-clear')) 'PR-13: w2-pipe-core skips all 10 cleanly when capabilities missing' $outW2SkipText

        $outW2Render = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who 'T1' -Label 'w2-pipe-render' -Target 'ams_host' -CheckOnly -LocalConfig $cfgPath `
            -Var 'CATA_PSPE=/A3B,CATA_HSTU=/A3B/T1,CATA_ELBO_SPRE=/A3B/E1,CATA_ELBO_SPRE_2=/A3B/E2' `
            -Macro 'portable/cases/pipe_setup_w2_8000.mac@8000,portable/cases/pipe_spre_swap_apply.mac@8000,noop:portable/cases/pipe_spre_same_apply.mac@8000,portable/cases/ida_gaps_qualified_spre_clear_restore.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'PR-13: w2-pipe-core CATA_* macros render and pass Invoke-SuiteMacro -CheckOnly' ($outW2Render -join "`n")

        $outW2Slice2Skip = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'w2-slice2-skip' -Batch 'w2-t3-pipe,w2-t3-uda,w2-pipeconn' -CheckOnly -LocalConfig $cfgPath 2>&1
        $outW2Slice2Text = ($outW2Slice2Skip -join "`n")
        Assert-True ($LASTEXITCODE -eq 0 -and ($outW2Slice2Text -match 'SKIP A5-bran-conn-nozz') -and ($outW2Slice2Text -match 'SKIP A10-uda-zone-reset') -and ($outW2Slice2Text -match 'SKIP A9-ref-backwrite')) 'PR-14: w2-t3-pipe,w2-t3-uda,w2-pipeconn skip all 19 cleanly when capabilities missing' $outW2Slice2Text

        $outW2Slice2Render = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who 'T1' -Label 'w2-slice2-render' -Target 'ams_host' -CheckOnly -LocalConfig $cfgPath `
            -Var 'CATA_PSPE=/A3B,CATA_HSTU=/A3B/T1,CATA_ELBO_SPRE=/A3B/E1,CATA_ELBO_SPRE_2=/A3B/E2,CATA_NOZZ_CATR=/NZ/N1,CATA_NOZZ_PSPE=/A3B,UDA_BEND_NAME=:BMNT,UDA_ZONE_NAME=:Z1,UDA_ZONE_NAME_2=:Z2' `
            -Macro 'portable/cases/ident_setup_t3_pipe.mac@8000,portable/cases/pipeconn_setup_t1_8000.mac@8000,portable/cases/ident_unit_recreate_changed_apply.mac@8000,portable/cases/meta_uda_member_apply.mac@8000,portable/cases/meta_uda_zone_1_set.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'PR-14: w2-t3-pipe/uda/pipeconn macros render and pass Invoke-SuiteMacro -CheckOnly' ($outW2Slice2Render -join "`n")

        $outW3Slice1Skip = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'w3-slice1-skip' -Batch 'w3-cable,w3-support' -CheckOnly -LocalConfig $cfgPath 2>&1
        $outW3Slice1Text = ($outW3Slice1Skip -join "`n")
        Assert-True ($LASTEXITCODE -eq 0 -and ($outW3Slice1Text -match 'SKIP D6-cable-rnode-move') -and ($outW3Slice1Text -match 'SKIP A6-compre-lstu-samedb') -and ($outW3Slice1Text -match 'SKIP S2-bulk-copy-only')) 'PR-15: w3-cable,w3-support skip all 18 cleanly when capabilities missing' $outW3Slice1Text

        $outW3Slice1Render = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who 'T1' -Label 'w3-slice1-render' -Target 'ams_host' -CheckOnly -LocalConfig $cfgPath `
            -Var 'CATA_PSPE=/A3B,CATA_HSTU=/A3B/T1,CATA_HSTU_2=/A3B/T2,CATA_TEE_SPRE=/A3B/TEE1,CATA_SUPP_ANCI_SPRE=/SUP/A1,CATA_STRU_PROF_SPRE=/STL/UB1' `
            -Macro 'portable/cases/cable_setup_w3.mac@8000,portable/cases/cable_rnode_move_apply.mac@8000,portable/cases/support_setup_w3.mac@8000,portable/cases/support_compre_bulk_apply.mac@8000,portable/cases/support_compre_target_own_setup.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'PR-15: w3-cable/w3-support macros render and pass Invoke-SuiteMacro -CheckOnly' ($outW3Slice1Render -join "`n")

        $outW3Slice2Skip = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'w3-slice2-skip' -Batch 'w3-pjoi,w3-t5-stru,w3-t5-cmpf' -CheckOnly -LocalConfig $cfgPath 2>&1
        $outW3Slice2Text = ($outW3Slice2Skip -join "`n")
        Assert-True ($LASTEXITCODE -eq 0 -and ($outW3Slice2Text -match 'SKIP D5-pjoi-spre') -and ($outW3Slice2Text -match 'SKIP D7-fixing-delete-auto-prune') -and ($outW3Slice2Text -match 'SKIP D3-cmpf-sbfi-desp') -and ($outW3Slice2Text -match 'SKIP D3-stwall-fitt-zdis') -and ($outW3Slice2Text -match 'SKIP D5-cofi-pfre-clear')) 'PR-16: w3-pjoi,w3-t5-stru,w3-t5-cmpf skip all 20 cleanly when capabilities missing' $outW3Slice2Text

        $outW3Slice2Render = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who 'T1' -Label 'w3-slice2-render' -Target 'ams_host' -CheckOnly -LocalConfig $cfgPath `
            -Var 'CATA_STRU_PROF_SPRE=/STL/UB1,CATA_STRU_JOIN_SPRE=/JNT/J1,CATA_STRU_JOIN_SPRE_2=/JNT/J2,CATA_STRU_JOIN_CUT_SPRE=/JNT/JC1,CATA_STRU_PJOI_SPRE=/PJ/J1,CATA_STRU_PJOI_SPRE_2=/PJ/J2,CATA_STRU_PJOI_CUT_SPRE=/PJ/JC1,CATA_STRU_PJOI_FREE_SPRE=/PJ/JF1,CATA_STRU_FIXI_SPRE=/FIX/F1,CATA_STRU_SBFI_SPRE=/SBFI/S1' `
            -Macro 'portable/cases/joint_setup_w3_pjoi.mac@8000,portable/cases/joint_setup_w3_pjoi_aps_cut.mac@8000,portable/cases/joint_setup_w3_pjoi_free.mac@8000,portable/cases/joint_pjoi_spre_apply.mac@8000,portable/cases/joint_aps_pjoi_desp_apply.mac@8000,portable/cases/ida_gaps_setup_w3_p1.mac@8000,portable/cases/ida_gaps_setup_w3_p1_cut.mac@8000,portable/cases/ida_gaps_fixing_prune_restore.mac@8000,portable/cases/ida_gaps_setup_w3_p2.mac@8000,portable/cases/ida_gaps_cmpf_sbfi_desp_apply.mac@8000,portable/cases/ida_gaps_setup_w1_p6.mac@8000,portable/cases/ida_gaps_setup_w3_p6_stwall.mac@8000,portable/cases/ida_gaps_setup_w3_p6_cofi.mac@8000,portable/cases/ida_gaps_floor_cmpf_move_apply.mac@8000,portable/cases/ida_gaps_stwall_fitt_zdis_apply.mac@8000,portable/cases/ida_gaps_stwall_fitt_zdis_restore.mac@8000,portable/cases/ida_gaps_cmpf_cofi_move_apply.mac@8000,portable/cases/ida_gaps_cmpf_cofi_move_restore.mac@8000,portable/cases/ida_gaps_cofi_pfre_clear_apply.mac@8000,portable/cases/ida_gaps_cofi_pfre_clear_restore.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'PR-16: w3-pjoi/w3-t5-stru/w3-t5-cmpf macros render and pass Invoke-SuiteMacro -CheckOnly' ($outW3Slice2Render -join "`n")

        # T7-stress: Run-PortableIncrement.ps1 -Batch w5-stress -CheckOnly plans 5 setups, 5 baselines, 12 apply legs, and 8 restore legs
        $outW5StressCheck = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'batch-w5-stress-check' -Batch 'w5-stress' -CheckOnly -LocalConfig $cfgPath 2>&1
        $w5PlanDir = Get-ChildItem -LiteralPath (Join-Path $runsDir 'T1') -Directory -Filter '*-batch-w5-stress-check' | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
        $w5Plan = if ($w5PlanDir) { Get-Content -LiteralPath (Join-Path $w5PlanDir.FullName 'check-plan.json') -Raw -Encoding UTF8 | ConvertFrom-Json } else { $null }
        $w5InitSetups = if ($w5Plan) { @($w5Plan.steps | Where-Object { $_.phase -eq 'init' -and $_.spec -match 'stress_setup_' }).Count } else { 0 }
        $w5Baselines = if ($w5Plan) { @($w5Plan.steps | Where-Object { $_.phase -eq 'baseline' }).Count } else { 0 }
        $w5ApplyWrites = if ($w5Plan) { @($w5Plan.steps | Where-Object { $_.phase -eq 'apply' -and $_.kind -eq 'write' }).Count } else { 0 }
        $w5RestoreWrites = if ($w5Plan) { @($w5Plan.steps | Where-Object { $_.phase -eq 'restore' -and $_.kind -eq 'write' }).Count } else { 0 }
        Assert-True ($LASTEXITCODE -eq 0 -and $w5InitSetups -eq 5 -and $w5Baselines -eq 5 -and $w5ApplyWrites -eq 12 -and $w5RestoreWrites -eq 8) "T7-stress: w5-stress plans 5 setups, 5 baselines, 12 apply writes, 8 restore writes (setups=$w5InitSetups baselines=$w5Baselines apply=$w5ApplyWrites restore=$w5RestoreWrites)" ($outW5StressCheck -join "`n")

        $outW5StressRender = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who 'T1' -Label 'w5-stress-render' -Target 'ams_host' -CheckOnly -LocalConfig $cfgPath `
            -Macro 'portable/cases/stress_setup_bulk.mac@8000,portable/cases/stress_setup_rigid_attr.mac@8000,portable/cases/stress_setup_csg.mac@8000,portable/cases/stress_setup_room.mac@8000,portable/cases/stress_setup_mix_burst.mac@8000,portable/cases/stress_bulk_create_apply.mac@8000,portable/cases/stress_bulk_copy_apply.mac@8000,portable/cases/stress_rigid_zone_move_apply.mac@8000,portable/cases/stress_bulk_attr_storm_apply.mac@8000,portable/cases/stress_bulk_csg_regen_apply.mac@8000,portable/cases/stress_room_bulk_members_apply.mac@8000,portable/cases/stress_mixed_churn_apply.mac@8000,portable/cases/stress_rapid_burst_1_apply.mac@8000,portable/cases/stress_rapid_burst_restore.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'T7-stress: w5-stress setups and representative legs render and pass Invoke-SuiteMacro -CheckOnly' ($outW5StressRender -join "`n")

        # PR-10: Run-PortableIncrement.ps1 -Batch w1-t4-t5 -CheckOnly plans deduplicated setups + 6 multi-site/bblock baseline exports + all 19 cases
        $outW1Check = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'batch-w1-t4-t5-check' -Batch 'w1-t4-t5' -CheckOnly -LocalConfig $cfgPath 2>&1
        $w1PlanDir = Get-ChildItem -LiteralPath (Join-Path $runsDir 'T1') -Directory -Filter '*-batch-w1-t4-t5-check' | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
        $w1Plan = if ($w1PlanDir) { Get-Content -LiteralPath (Join-Path $w1PlanDir.FullName 'check-plan.json') -Raw -Encoding UTF8 | ConvertFrom-Json } else { $null }
        $w1InitSetups = if ($w1Plan) { @($w1Plan.steps | Where-Object { $_.phase -eq 'init' -and $_.spec -match '_setup_' }).Count } else { 0 }
        $w1Baselines = if ($w1Plan) { @($w1Plan.steps | Where-Object { $_.phase -eq 'baseline' }).Count } else { 0 }
        $w1ClaimNoop = if ($w1Plan) { @($w1Plan.steps | Where-Object { $_.spec -match 'pipeline_stamp_claim_' -and $_.allow_noop_savework }) } else { @() }
        $w1NormalWrites = if ($w1Plan) { @($w1Plan.steps | Where-Object { $_.spec -match 'pipeline_(small|bulk)_create_' -and -not $_.allow_noop_savework }) } else { @() }
        Assert-True ($LASTEXITCODE -eq 0 -and $w1InitSetups -eq 5 -and $w1Baselines -eq 6 -and $w1ClaimNoop.Count -eq 3 -and $w1NormalWrites.Count -eq 4) "PR-10: Run-PortableIncrement.ps1 -Batch w1-t4-t5 -CheckOnly schedules 5 setups, 6 baseline exports, 3 allow_noop_savework claim steps, and 4 normal writes (setups=$w1InitSetups baselines=$w1Baselines claimNoop=$($w1ClaimNoop.Count) normalWrites=$($w1NormalWrites.Count))" ($outW1Check -join "`n")

        # PR-10: noop: step modifier contract tests
        $outNoopOk = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label noop-ok -Target ams_host -CheckOnly `
            -Macro 'phase=apply:noop:portable/cases/pipeline_stamp_claim_unclaim_save.mac@8000,phase=apply:portable/cases/pipeline_small_create_apply.mac@8000' 2>&1
        $noopPlanDir = Get-ChildItem -LiteralPath (Join-Path $runsDir 'TEST') -Directory -Filter '*-noop-ok' | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
        $noopPlan = if ($noopPlanDir) { Get-Content -LiteralPath (Join-Path $noopPlanDir.FullName 'check-plan.json') -Raw -Encoding UTF8 | ConvertFrom-Json } else { $null }
        Assert-True ($LASTEXITCODE -eq 0 -and $noopPlan -and $noopPlan.steps[0].allow_noop_savework -and -not $noopPlan.steps[1].allow_noop_savework) 'PR-10: noop: SAVEWORK step records allow_noop_savework=true while normal write records false' ($outNoopOk -join "`n")

        $outNoopProbe = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label noop-probe -Target ams_host -CheckOnly `
            -Macro 'phase=probe:noop:portable/probe_residue.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 2 -and (($outNoopProbe -join "`n") -match '没有 SAVEWORK')) 'PR-10: noop: on non-SAVEWORK probe fails static check with exit 2' ($outNoopProbe -join "`n")

        $outNoopAdm = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label noop-adm -Target ams_ded -CheckOnly `
            -Macro 'phase=init:noop:adm:portable/init_dedicated_admin.mac' 2>&1
        Assert-True ($LASTEXITCODE -eq 2 -and (($outNoopAdm -join "`n") -match 'noop:')) 'PR-10: noop: combined with adm: fails static check with exit 2' ($outNoopAdm -join "`n")

        # PR-11: noop: combined with multi-DB @8000+7998 fails static check with exit 2
        $outNoopMulti = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who TEST -Label noop-multidb -Target ams_host -CheckOnly `
            -Macro 'phase=apply:noop:portable/cases/pipeline_stamp_claim_unclaim_save.mac@8000+7998' 2>&1
        Assert-True ($LASTEXITCODE -eq 2 -and (($outNoopMulti -join "`n") -match '不支持多库')) 'PR-11: noop: with multi-DB @8000+7998 fails static check with exit 2' ($outNoopMulti -join "`n")

        # PR-11: Run-PortableIncrement.ps1 -Batch w1-t5-core -CheckOnly plans 3 deduplicated setups and 3 baseline exports
        $outW1CoreCheck = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'batch-w1-t5-core-check' -Batch 'w1-t5-core' -CheckOnly -LocalConfig $cfgPath 2>&1
        $w1CoreDir = Get-ChildItem -LiteralPath (Join-Path $runsDir 'T1') -Directory -Filter '*-batch-w1-t5-core-check' | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
        $w1CorePlan = if ($w1CoreDir) { Get-Content -LiteralPath (Join-Path $w1CoreDir.FullName 'check-plan.json') -Raw -Encoding UTF8 | ConvertFrom-Json } else { $null }
        $w1CoreSetups = if ($w1CorePlan) { @($w1CorePlan.steps | Where-Object { $_.phase -eq 'init' -and $_.spec -match 'ida_gaps_setup_w1_p[123]\.mac' }).Count } else { 0 }
        $w1CoreBaselines = if ($w1CorePlan) { @($w1CorePlan.steps | Where-Object { $_.phase -eq 'baseline' }).Count } else { 0 }
        Assert-True ($LASTEXITCODE -eq 0 -and $w1CoreSetups -eq 3 -and $w1CoreBaselines -eq 3) "PR-11: Run-PortableIncrement.ps1 -Batch w1-t5-core -CheckOnly schedules 3 deduplicated setups and 3 baseline exports (setups=$w1CoreSetups baselines=$w1CoreBaselines)" ($outW1CoreCheck -join "`n")

        # PR-10: Test-AcceptedNoopSaveworkDriverResult fail-closed evidence verification
        $evDir = Join-Path $tmpRoot 'noop-evidence'
        $null = New-Item -ItemType Directory -Path $evDir -Force
        $validEv = @{
            outcome              = 'completed'
            before_identity      = @{ dbnum = 101; db_type = 'DESI'; world_refno = '8293/0' }
            after_identity       = @{ dbnum = 101; db_type = 'DESI'; world_refno = '8293/0' }
            before_sesno         = 11
            after_sesno          = 11
            classification_error = $null
            attempts             = @(
                @{
                    alive_seen        = $true
                    done_seen         = $true
                    exit_status       = 0
                    timed_out         = $false
                    forced_after_done = $false
                }
            )
        }
        $noopStderr = 'Error: check-driver: macro completed without advancing the target DB session (11 -> 11)'
        $evOkPath = Join-Path $evDir 'ok.json'
        Set-Content -LiteralPath $evOkPath -Value ($validEv | ConvertTo-Json -Depth 6) -Encoding utf8NoBOM
        Assert-True (Test-AcceptedNoopSaveworkDriverResult -ExitCode 1 -EvidenceJsonPath $evOkPath -StderrText $noopStderr) 'PR-10: Test-AcceptedNoopSaveworkDriverResult accepts valid completed 11->11 no-op SAVEWORK evidence'

        Assert-True (-not (Test-AcceptedNoopSaveworkDriverResult -ExitCode 1 -EvidenceJsonPath (Join-Path $evDir 'missing.json') -StderrText $noopStderr)) 'PR-10: Test-AcceptedNoopSaveworkDriverResult rejects missing evidence json'
        Assert-True (-not (Test-AcceptedNoopSaveworkDriverResult -ExitCode 1 -EvidenceJsonPath $evOkPath -StderrText 'Error: some other error')) 'PR-10: Test-AcceptedNoopSaveworkDriverResult rejects unrelated stderr'

        foreach ($badCase in @(
            @{ name = 'failed_before_save'; mutate = { param($o) $o.outcome = 'failed_before_save' } },
            @{ name = 'forced_after_done'; mutate = { param($o) $o.attempts[0].forced_after_done = $true } },
            @{ name = 'classification_error'; mutate = { param($o) $o.classification_error = 'some error' } },
            @{ name = 'world_refno_mismatch'; mutate = { param($o) $o.after_identity.world_refno = '9999/0' } }
        )) {
            $badCopy = ($validEv | ConvertTo-Json -Depth 6) | ConvertFrom-Json
            & $badCase.mutate $badCopy
            $badPath = Join-Path $evDir "$($badCase.name).json"
            Set-Content -LiteralPath $badPath -Value ($badCopy | ConvertTo-Json -Depth 6) -Encoding utf8NoBOM
            Assert-True (-not (Test-AcceptedNoopSaveworkDriverResult -ExitCode 1 -EvidenceJsonPath $badPath -StderrText $noopStderr)) "PR-10: Test-AcceptedNoopSaveworkDriverResult rejects $($badCase.name)"
        }

        # Round 7: S1-nk-copyof-equi preserves leading /Copy-of- prefix when rendered
        $outCopyOfCheck = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'copyof-stem-check' -Case 'S1-nk-copyof-equi' -CheckOnly -LocalConfig $cfgPath 2>&1
        $copyOfMacroRendered = Get-ChildItem -LiteralPath (Join-Path $runsDir 'T1') -Directory -Filter '*-copyof-stem-check' | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1 | ForEach-Object { Get-ChildItem -LiteralPath $_.FullName -Filter '*copyof_equi_apply.mac' | Select-Object -First 1 }
        $copyOfText = if ($copyOfMacroRendered) { Get-Content -LiteralPath $copyOfMacroRendered.FullName -Raw -Encoding UTF8 } else { '' }
        Assert-True ($LASTEXITCODE -eq 0 -and $copyOfText -match '/Copy-of-AIOS-PT-[A-Za-z0-9_-]+-EQ-B') 'Round 7: S1-nk-copyof-equi renders leading /Copy-of-<RUN_PREFIX_STEM>- prefix' ($outCopyOfCheck -join "`n")

        # Round 7: run_admin_entrymacro.bat survives quoted empty L3_E3D_PID_FILE="" without cmd syntax error
        $fakeAdmRoot = Join-Path $tmpRoot 'fake-adm'
        $fakeProjRoot = Join-Path $fakeAdmRoot 'projects\BlankTest'
        $fakeAdmTmp = Join-Path $fakeAdmRoot 'tmp'
        New-Item -ItemType Directory -Force -Path $fakeAdmRoot, $fakeProjRoot, $fakeAdmTmp | Out-Null
        Set-Content -LiteralPath (Join-Path $fakeAdmRoot 'adm.exe') -Value '' -NoNewline
        $fakeMac = Join-Path $fakeAdmRoot 'probe.mac'
        Set-Content -LiteralPath $fakeMac -Value "`$P OK`n" -NoNewline
        $fakeEvars = Join-Path $fakeProjRoot 'evarsBlankTest.bat'
        Set-Content -LiteralPath $fakeEvars -Value "@echo off`r`nexit /b 42`r`n" -NoNewline
        $batPath = Join-Path (Split-Path -Parent $suiteDir) 'run_admin_entrymacro.bat'
        $prevAdmEnv = @{
            L3_E3D_PID_FILE = $env:L3_E3D_PID_FILE
            L3_E3D_INSTALL_DIR = $env:L3_E3D_INSTALL_DIR
            L3_E3D_PROJECTS_DIR = $env:L3_E3D_PROJECTS_DIR
            L3_E3D_PROJECT_NAME = $env:L3_E3D_PROJECT_NAME
            L3_E3D_PROJECT_EVAR = $env:L3_E3D_PROJECT_EVAR
            TEMP = $env:TEMP
        }
        try {
            $env:TEMP = $fakeAdmTmp
            $env:L3_E3D_PID_FILE = '""'
            $env:L3_E3D_INSTALL_DIR = $fakeAdmRoot
            $env:L3_E3D_PROJECTS_DIR = Join-Path $fakeAdmRoot 'projects'
            $env:L3_E3D_PROJECT_NAME = 'BlankTest'
            Remove-Item Env:L3_E3D_PROJECT_EVAR -ErrorAction SilentlyContinue
            $admBatOut = & cmd /c $batPath $fakeMac 2>&1
            $admBatExit = $LASTEXITCODE
        }
        finally {
            foreach ($ek in $prevAdmEnv.Keys) {
                if ($null -eq $prevAdmEnv[$ek]) { Remove-Item "Env:$ek" -ErrorAction SilentlyContinue }
                else { Set-Item "Env:$ek" -Value $prevAdmEnv[$ek] }
            }
        }
        $admBatStr = ($admBatOut -join "`n")
        Assert-True ($admBatExit -eq 42 -and ($admBatStr -match 'E3D admin session dir:') -and ($admBatStr -notmatch 'syntax of the command is incorrect')) "Round 7: run_admin_entrymacro.bat handles L3_E3D_PID_FILE=`"`" cleanly (exit=$admBatExit)" $admBatStr

        # New-PortableBlankProject.ps1 unpacks verified blank fixture and refuses clobber without -Force
        $blankDest = Join-Path $tmpRoot 'blank-unpack'
        $unpackJson = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'tools\New-PortableBlankProject.ps1') -UnpackTo $blankDest -Json 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'New-PortableBlankProject.ps1 unpacks and verifies blank project fixture' ($unpackJson -join "`n")
        $unpackObj = ($unpackJson -join "`n") | ConvertFrom-Json
        Assert-True ($unpackObj.status -eq 'ok' -and (Test-Path -LiteralPath $unpackObj.evars_bat) -and (Test-Path -LiteralPath $unpackObj.db_file)) 'New-PortableBlankProject.ps1 verifies evarsPortableBlank.bat and aps0101_0001'
        $null = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'tools\New-PortableBlankProject.ps1') -UnpackTo $blankDest 2>&1
        Assert-True ($LASTEXITCODE -ne 0) 'New-PortableBlankProject.ps1 refuses existing directory without -Force'

        # Run-PortableIncrement.ps1 -Case P8-pipe-bran-minimal -CheckOnly cleanly skips when no capability present
        $outSkipCheck = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'skip-check' -Case 'P8-pipe-bran-minimal' -CheckOnly -LocalConfig $cfgPath 2>&1
        Assert-True ($LASTEXITCODE -eq 0 -and (($outSkipCheck -join "`n") -match 'SKIP P8-pipe-bran-minimal')) 'Run-PortableIncrement.ps1 cleanly skips P8-pipe-bran-minimal with exit 0 when capability missing' ($outSkipCheck -join "`n")

        # 10. Round 5 fail-closed guards: embedded newline in probe log, -RequireComplete, malformed manifests
        $threwNlProbe = $false
        try { $null = Parse-PortableProbeLog -LogLines @("PORTABLE-PROBE-CATA CATA_PSPE=/A3B`nDELETE SITE") }
        catch { $threwNlProbe = ($_.Exception.Message -match '嵌入换行') }
        Assert-True $threwNlProbe 'Round 5: Parse-PortableProbeLog rejects embedded newline before regex match'

        $threwIncomplete = $false
        try { $null = Parse-PortableProbeLog -LogLines @('PORTABLE-PROBE-CATA CATA_FOUND=0') -RequireComplete }
        catch { $threwIncomplete = ($_.Exception.Message -match '不完整') }
        Assert-True $threwIncomplete 'Round 5: Parse-PortableProbeLog -RequireComplete fails closed when -DONE or UDA_FOUND missing'

        $completeOk = Parse-PortableProbeLog -LogLines @(
            'PORTABLE-PROBE-CATA CATA_FOUND=0',
            'PORTABLE-PROBE-CATA-DONE',
            'PORTABLE-PROBE-UDA UDA_FOUND=0',
            'PORTABLE-PROBE-UDA-DONE'
        ) -RequireComplete
        Assert-True ($completeOk.capabilities.Count -eq 0) 'Round 5: Parse-PortableProbeLog -RequireComplete accepts explicit zero-capability completion'

        # Malformed manifests (null cases, duplicate ids) rejected
        $badSuite = Join-Path $tmpRoot 'bad-suite'
        $null = New-Item -ItemType Directory -Path (Join-Path $badSuite 'portable') -Force
        Set-Content -LiteralPath (Join-Path $badSuite 'portable\portable-manifest.json') -Value '{"version":1,"cases":null}' -Encoding utf8NoBOM
        $threwNullCases = $false
        try { $null = Read-PortableManifest -SuiteDir $badSuite } catch { $threwNullCases = $true }
        Assert-True $threwNullCases 'Round 5: Read-PortableManifest rejects cases: null'

        Set-Content -LiteralPath (Join-Path $badSuite 'portable\portable-manifest.json') -Value '{"version":1,"cases":[{"id":"DUP","legs":["a.mac"]},{"id":"DUP","legs":["b.mac"]}]}' -Encoding utf8NoBOM
        $threwDupId = $false
        try { $null = Read-PortableManifest -SuiteDir $badSuite } catch { $threwDupId = ($_.Exception.Message -match '重复用例') }
        Assert-True $threwDupId 'Round 5: Read-PortableManifest rejects duplicate case ids'

        # PR-16 guards: [name_too_long] >50 chars, Catalogue error regex, stru_joint_cut, empty SBFI
        $longPrefixArgs = @(
            '-NoProfile', '-NonInteractive', '-File', (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1'),
            '-Who', 'T1', '-Label', 'name-len-guard', '-Target', 'ams_host',
            '-LocalConfig', $cfgPath, '-CheckOnly',
            '-RunPrefix', '/AIOS-PT-TOO-LONG-PREFIX-FOR-50-CHAR-CHECK',
            '-Var', 'CATA_STRU_PROF_SPRE=/S1,CATA_STRU_JOIN_SPRE=/J1,CATA_STRU_FIXI_SPRE=/FX1',
            '-Macro', 'portable/cases/ida_gaps_setup_w1_p1.mac,portable/cases/ida_gaps_setup_w3_p1.mac'
        )
        $outLongName = & pwsh @longPrefixArgs 2>&1
        Assert-True ($LASTEXITCODE -ne 0 -and (($outLongName -join "`n") -match '\[name_too_long\]')) 'PR-16: Invoke-SuiteMacro rejects rendered element names > 50 chars with [name_too_long]' ($outLongName -join "`n")

        $invSrc = Get-Content -LiteralPath (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') -Raw -Encoding UTF8
        Assert-True ($invSrc.Contains('(?:\(\d+,\s*\d+\)|Catalogue error\b)')) 'PR-16: Invoke-SuiteMacro detects Catalogue error lines alongside (n,m)'
        Assert-True ('  Catalogue error for component /X OPAR 5 out of range' -match '^\s*(?:\(\d+,\s*\d+\)|Catalogue error\b)') 'PR-16: errorLines regex matches Catalogue error line'

        $struCutParsed = Parse-PortableProbeLog -LogLines @(
            'PORTABLE-PROBE-CATA CATA_FOUND=0',
            'PORTABLE-PROBE-CATA-DONE',
            'PORTABLE-PROBE-UDA UDA_FOUND=0',
            'PORTABLE-PROBE-UDA-DONE',
            'PORTABLE-PROBE-STRU CATA_STRU_PROF_SPRE=/S1',
            'PORTABLE-PROBE-STRU CATA_STRU_JOIN_SPRE=/J1',
            'PORTABLE-PROBE-STRU CATA_STRU_JOIN_CUT_SPRE=/JC1',
            'PORTABLE-PROBE-STRU CATA_STRU_PJOI_SPRE=/PJ1',
            'PORTABLE-PROBE-STRU CATA_STRU_PJOI_SPRE_2=/PJ2',
            'PORTABLE-PROBE-STRU CATA_STRU_PJOI_CUT_SPRE=/PJC1',
            'PORTABLE-PROBE-STRU CATA_STRU_PJOI_FREE_SPRE=/PJF1',
            'PORTABLE-PROBE-STRU CATA_STRU_PJOI_LOOSE_SPRE=/PJL1',
            'PORTABLE-PROBE-STRU CATA_STRU_FIXI_SPRE=/FX1',
            'PORTABLE-PROBE-STRU CATA_STRU_FIXI_END_SPRE=/FE1',
            'PORTABLE-PROBE-STRU CATA_STRU_FIXI_END_SPRE_2=/FE2',
            'PORTABLE-PROBE-STRU CATA_STRU_SBFI_SPRE=',
            'PORTABLE-PROBE-STRU CATA_STRU_FOUND=1',
            'PORTABLE-PROBE-STRU-DONE'
        ) -RequireComplete -RequireStru
        Assert-True ($struCutParsed.capabilities -contains 'stru_joint_cut') 'PR-16: Parse-PortableProbeLog emits stru_joint_cut when CATA_STRU_JOIN_CUT_SPRE present'
        Assert-True ($struCutParsed.capabilities -contains 'stru_pjoi' -and $struCutParsed.capabilities -contains 'stru_pjoi_swap' -and $struCutParsed.capabilities -contains 'stru_pjoi_cut' -and $struCutParsed.capabilities -contains 'stru_pjoi_free' -and $struCutParsed.capabilities -contains 'stru_pjoi_loose') 'PR-16: Parse-PortableProbeLog emits stru_pjoi / _swap / _cut / _free / _loose capabilities'
        Assert-True ($struCutParsed.capabilities -contains 'stru_fixing_end' -and $struCutParsed.capabilities -contains 'stru_fixing_end_swap') 'PR-17: Parse-PortableProbeLog emits stru_fixing_end and stru_fixing_end_swap capabilities'
        Assert-True ($struCutParsed.capabilities -notcontains 'stru_sbfi') 'PR-16: Parse-PortableProbeLog omits stru_sbfi when CATA_STRU_SBFI_SPRE empty'

        # PR-17: w3-joint2 skips cleanly when stru capabilities missing and resolves when stru capabilities present
        $outJ2Skip = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Target 'ams_host' -Who 'T1' -Label 'j2-skip' -Batch 'w3-joint2' -CheckOnly -LocalConfig $cfgPath 2>&1
        Assert-True ($LASTEXITCODE -eq 0 -and (($outJ2Skip -join "`n") -match 'SKIP D5-sjoi-spre') -and (($outJ2Skip -join "`n") -match 'SKIP D5-loosejoint-become')) 'PR-17: w3-joint2 skips all 16 cleanly when stru capabilities missing' ($outJ2Skip -join "`n")

        $outJ2Render = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who 'T1' -Label 'w3-joint2-render' -Target 'ams_host' -CheckOnly -LocalConfig $cfgPath `
            -Var 'CATA_STRU_PROF_SPRE=/STL/UB1,CATA_STRU_JOIN_SPRE=/JNT/J1,CATA_STRU_JOIN_SPRE_2=/JNT/J2,CATA_STRU_PJOI_SPRE=/PJ/J1,CATA_STRU_PJOI_SPRE_2=/PJ/J2,CATA_STRU_PJOI_CUT_SPRE=/PJ/JC1,CATA_STRU_PJOI_LOOSE_SPRE=/PJ/JL1,CATA_STRU_FIXI_SPRE=/FIX/F1,CATA_STRU_FIXI_SPRE_2=/FIX/F2,CATA_STRU_FIXI_END_SPRE=/FE/E1,CATA_STRU_FIXI_END_SPRE_2=/FE/E2' `
            -Macro 'portable/cases/joint_setup_w3_joint2.mac@8000,portable/cases/joint_setup_w3_joint2_loose.mac@8000,portable/cases/joint_sjoi_spre_apply.mac@8000,portable/cases/joint_fixing_spre_apply.mac@8000,portable/cases/joint_fixing_endatu_spre_apply.mac@8000,portable/cases/joint_pjoi_spre_cut_apply.mac@8000,portable/cases/joint_loosejoint_become_apply.mac@8000,portable/cases/joint_loosejoint_become_restore.mac@8000' 2>&1
        Assert-True ($LASTEXITCODE -eq 0) 'PR-17: w3-joint2 macros render and pass Invoke-SuiteMacro -CheckOnly' ($outJ2Render -join "`n")

        # PR-18: dual-DB validation, symbolic @primary/@secondary/@both guards, reserved vars, selection, and CheckOnly
        $dualCfg = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $dualCfg.targets | Add-Member -MemberType NoteProperty -Name 'ams_ded_dual' -Value ([pscustomobject]@{
            mode         = 'dedicated'
            root         = $tmpRoot
            project_name = 'FakeProj'
            project_code = 'FP'
            mdb          = '/ALL'
            world_refno  = '26285/0'
            site_origin  = 'E 600000 N 600000 U 0'
            dedicated    = [pscustomobject]@{
                team    = 'AIOSPT'
                db_name = 'PTDESI1'
                dbno    = 6991
                mdb     = '/ALL'
                keep_db = $false
            }
            dedicated_secondary = [pscustomobject]@{
                team        = 'AIOSPT'
                db_name     = 'PTDESI2'
                dbno        = 6992
                world_refno = '15184/0'
            }
        })
        $dualCtx = Resolve-TargetExecutionContext -Config $dualCfg -TargetName 'ams_ded_dual' -CheckOnly
        Assert-True ($dualCtx.has_dual_db -and [int]$dualCtx.dedicated_secondary.dbno -eq 6992 -and $dualCtx.dedicated_secondary.world_refno -eq '15184/0') 'PR-18: Resolve-TargetExecutionContext accepts valid dedicated_secondary with has_dual_db=true'

        $badDupDbCfg = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $badDupDbCfg.targets.ams_ded | Add-Member -MemberType NoteProperty -Name 'dedicated_secondary' -Value ([pscustomobject]@{
            team = 'AIOSPT'; db_name = 'PTDESI2'; dbno = 6991; world_refno = '15184/0'
        })
        $threwDupDbno = $false
        try { $null = Resolve-TargetExecutionContext -Config $badDupDbCfg -TargetName 'ams_ded' -CheckOnly } catch { $threwDupDbno = ($_.Exception.Message -match '不能与 dedicated\.dbno 相同') }
        Assert-True $threwDupDbno 'PR-18: Resolve-TargetExecutionContext rejects dedicated_secondary dbno colliding with primary'

        $badWorldCfg = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $badWorldCfg.targets.ams_ded | Add-Member -MemberType NoteProperty -Name 'dedicated_secondary' -Value ([pscustomobject]@{
            team = 'AIOSPT'; db_name = 'PTDESI2'; dbno = 6992; world_refno = 'invalid'
        })
        $threwBadWorld2 = $false
        try { $null = Resolve-TargetExecutionContext -Config $badWorldCfg -TargetName 'ams_ded' -CheckOnly } catch { $threwBadWorld2 = ($_.Exception.Message -match 'world_refno') }
        Assert-True $threwBadWorld2 'PR-18: Resolve-TargetExecutionContext rejects invalid dedicated_secondary.world_refno'

        $badTeamCfg = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
        $badTeamCfg.targets.ams_ded | Add-Member -MemberType NoteProperty -Name 'dedicated_secondary' -Value ([pscustomobject]@{
            team = ''; db_name = 'PTDESI2'; dbno = 6992; world_refno = '15184/0'
        })
        $threwBadTeam2 = $false
        try { $null = Resolve-TargetExecutionContext -Config $badTeamCfg -TargetName 'ams_ded' -CheckOnly } catch { $threwBadTeam2 = ($_.Exception.Message -match 'team|db_name') }
        Assert-True $threwBadTeam2 'PR-18: Resolve-TargetExecutionContext rejects missing dedicated_secondary.team'

        $dualCfgPath = Join-Path $tmpRoot 'local-portable-dual.json'
        $dualCfg | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $dualCfgPath -Encoding utf8NoBOM

        $outSecOnSingle = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who 'T1' -Label 'sec-on-single' -Target 'ams_host' -CheckOnly -LocalConfig $dualCfgPath `
            -Macro 'portable/cases/h03_move_apply.mac@secondary' 2>&1
        Assert-True ($LASTEXITCODE -eq 2) "PR-18: @secondary on single-DB target fails closed with exit 2 (got $LASTEXITCODE)" ($outSecOnSingle -join "`n")

        $outBothOnSingle = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
            -Who 'T1' -Label 'both-on-single' -Target 'ams_ded' -CheckOnly -LocalConfig $dualCfgPath `
            -Macro 'portable/cases/pipeline_two_db_save_apply.mac@both' 2>&1
        Assert-True ($LASTEXITCODE -eq 2) "PR-18: @both on single-DB dedicated target fails closed with exit 2 (got $LASTEXITCODE)" ($outBothOnSingle -join "`n")

        foreach ($rv2 in @('WORLD_REFNO_2', 'DB_TEAM_2', 'DB_NAME_2', 'DB_NO_2', 'TARGET_DB_2')) {
            $outRv2 = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Invoke-SuiteMacro.ps1') `
                -Who 'T1' -Label "rv2-$rv2" -Target 'ams_ded_dual' -CheckOnly -LocalConfig $dualCfgPath `
                -Var "${rv2}=override" -Macro 'portable/init_host.mac@primary' 2>&1
            Assert-True ($LASTEXITCODE -eq 2 -and (($outRv2 -join "`n") -match '禁止用 -Var 覆盖')) "PR-18: rejects reserved dual-DB -Var override $rv2 (exit=$LASTEXITCODE)" ($outRv2 -join "`n")
        }

        $selNoDual = Resolve-PortableCaseSelection -Manifest $pManifest -Batches @('w4-dual-db') -Capabilities @()
        Assert-True ($selNoDual.runnable.Count -eq 0 -and $selNoDual.skipped.Count -eq 7) 'PR-18: Resolve-PortableCaseSelection skips all 7 w4-dual-db cases when dual_db missing'

        $selDualOnly = Resolve-PortableCaseSelection -Manifest $pManifest -Batches @('w4-dual-db') -Capabilities @('dual_db')
        Assert-True ($selDualOnly.runnable.Count -eq 5 -and $selDualOnly.skipped.Count -eq 2) 'PR-18: Resolve-PortableCaseSelection selects 5 base dual-DB cases with @("dual_db")'

        $selDualFull = Resolve-PortableCaseSelection -Manifest $pManifest -Batches @('w4-dual-db') -Capabilities @('dual_db', 'pipe_spec', 'pipe_hstu_swap', 'pipe_tee', 'supp_spec')
        Assert-True ($selDualFull.runnable.Count -eq 7 -and $selDualFull.skipped.Count -eq 0) 'PR-18: Resolve-PortableCaseSelection selects all 7 dual-DB cases when all capabilities present'

        $outW4Check = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Target 'ams_ded_dual' -Who 'T1' -Label 'w4-dual-check' -Batch 'w4-dual-db' -Case 'F03-cross-db-copy,H03-companion-move,D8-room-panel-xdb,D8-room-rename-xdb,W9-two-db-one-save' `
            -CheckOnly -LocalConfig $dualCfgPath 2>&1
        $w4Text = $outW4Check -join "`n"
        Assert-True ($LASTEXITCODE -eq 0 -and ($w4Text -match 'init_dedicated_admin_dual\.mac') -and ($w4Text -match 'probe_world_dual\.mac') -and ($w4Text -match 'teardown_dedicated_admin_dual\.mac')) 'PR-18: Run-PortableIncrement -CheckOnly renders dual-DB lifecycle and symbolic routing cleanly' $w4Text

        # 12. Wave C hardening: fail-closed Get-BusinessDbFileHashes, -AlwaysRunTeardown, -AssumeAllCapabilities, -FailOnEmptySelection, -VerifyBackend
        $missingCodeDir = Join-Path $tmpRoot 'MissingCodeProj'
        New-Item -ItemType Directory -Force -Path $missingCodeDir | Out-Null
        $threwMissingCode = $false
        try { $null = Get-BusinessDbFileHashes -ProjectDir $missingCodeDir -ProjectCode 'NOPE' -ExcludeDbnums @(9901) } catch { $threwMissingCode = ($_.Exception.Message -match '业务库目录不存在') }
        Assert-True $threwMissingCode 'WaveC: Get-BusinessDbFileHashes fails closed when <project>000 directory is absent'

        $outTeardownFlag = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Target 'ams_host' -Who 'T1' -Label 'wc-teardown-flag' -Batch 'w1-t3-core' -CheckOnly 2>&1
        $tdPlan = Get-ChildItem -LiteralPath $runsDir -Recurse -Filter 'check-plan.json' | Where-Object { $_.Directory.Name -like '*-wc-teardown-flag' } | Sort-Object LastWriteTime | Select-Object -Last 1
        $tdPlanObj = if ($tdPlan) { Get-Content -LiteralPath $tdPlan.FullName -Raw -Encoding UTF8 | ConvertFrom-Json } else { $null }
        Assert-True ($LASTEXITCODE -eq 0 -and $null -ne $tdPlanObj -and [bool]$tdPlanObj.always_run_teardown -eq $true) 'WaveC: Run-PortableIncrement enables always_run_teardown unless -SkipTeardown' ($outTeardownFlag -join "`n")

        $outUdaAssumed = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Target 'ams_host' -Who 'T1' -Label 'wc-uda-assumed' -Batch 'w1-t3-uda' -CheckOnly -AssumeAllCapabilities -FailOnEmptySelection 2>&1
        $udaPlan = Get-ChildItem -LiteralPath $runsDir -Recurse -Filter 'check-plan.json' | Where-Object { $_.Directory.Name -like '*-wc-uda-assumed' } | Sort-Object LastWriteTime | Select-Object -Last 1
        Assert-True ($LASTEXITCODE -eq 0 -and $null -ne $udaPlan) 'WaveC: Run-PortableIncrement -CheckOnly -AssumeAllCapabilities -FailOnEmptySelection renders all 3 w1-t3-uda cases cleanly' ($outUdaAssumed -join "`n")

        $outFailEmpty = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Target 'ams_host' -Who 'T1' -Label 'wc-empty-fail' -Batch 'w1-t3-uda' -CheckOnly -FailOnEmptySelection 2>&1
        Assert-True ($LASTEXITCODE -eq 1 -and (($outFailEmpty -join "`n") -match 'FailOnEmptySelection')) 'WaveC: Run-PortableIncrement -FailOnEmptySelection exits 1 on 100%-skipped batch' ($outFailEmpty -join "`n")

        $outAssumeNoCheck = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Target 'ams_host' -Who 'T1' -Label 'wc-assume-bad' -Batch 'w1-t3-uda' -AssumeAllCapabilities 2>&1
        Assert-True ($LASTEXITCODE -ne 0 -and (($outAssumeNoCheck -join "`n") -match 'AssumeCapabilities')) 'WaveC: Run-PortableIncrement rejects -AssumeAllCapabilities without -CheckOnly' ($outAssumeNoCheck -join "`n")

        $outVerifyNoUrl = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-PortableIncrement.ps1') `
            -Target 'ams_host' -Who 'T1' -Label 'wc-verify-nourl' -Batch 'w1-t3-core' -CheckOnly -VerifyBackend 2>&1
        Assert-True ($LASTEXITCODE -ne 0 -and (($outVerifyNoUrl -join "`n") -match 'backend_url')) 'WaveC: Run-PortableIncrement rejects -VerifyBackend when target lacks backend_url' ($outVerifyNoUrl -join "`n")

        # Gate failure verdict propagation + verify_portable_run_semantics --report JSON cleanliness
        $gateRunDir = Join-Path $tmpRoot 'gate-fail-run'
        New-Item -ItemType Directory -Force -Path $gateRunDir | Out-Null
        Set-Content -LiteralPath (Join-Path $gateRunDir 'result.json') -Value '{"verdict":"pass","steps":[]}' -Encoding utf8NoBOM

        $semRepPath = Join-Path $gateRunDir 'semantic-verify-report.json'
        & python -I (Join-Path $suiteDir 'tools\verify_portable_run_semantics.py') --run-dir $gateRunDir --manifest (Join-Path $suiteDir 'portable\portable-manifest.json') --allow-zero-cases --report $semRepPath | Out-Null
        $semObj = if (Test-Path -LiteralPath $semRepPath) { Get-Content -LiteralPath $semRepPath -Raw -Encoding UTF8 | ConvertFrom-Json } else { $null }
        Assert-True ($LASTEXITCODE -eq 0 -and $null -ne $semObj -and $semObj.status -eq 'pass') 'WaveC v2: verify_portable_run_semantics --report writes valid clean JSON'

        $runnerSrc = Get-Content -LiteralPath (Join-Path $suiteDir 'Run-PortableIncrement.ps1') -Raw -Encoding UTF8
        if ($runnerSrc -match '(?s)(function Update-RunResultForGateFailure\s*\{.*?\n\})') {
            Invoke-Expression $Matches[1]
            Update-RunResultForGateFailure -RunDir $gateRunDir -FailedGate 'backend'
            $updatedRes = Get-Content -LiteralPath (Join-Path $gateRunDir 'result.json') -Raw -Encoding UTF8 | ConvertFrom-Json
            Assert-True ($updatedRes.verdict -eq 'fail' -and $updatedRes.stage_a_verdict -eq 'pass' -and $updatedRes.failed_gate -eq 'backend') 'WaveC v2: Update-RunResultForGateFailure flips result.json verdict to fail for retention classification'
        } else {
            Assert-True $false 'WaveC v2: Update-RunResultForGateFailure function definition found'
        }

        # 13. Wave D (B6): Legacy live-write isolation guardrails
        . (Join-Path $repo 'scripts\e3d\LinkageE3dCommon.ps1')
        $b6Root = Join-Path $tmpRoot 'b6-guardrails'
        $fakeForb = Join-Path $b6Root 'forbidden-live\E3D3.1'
        $fakeForbProj = Join-Path $fakeForb 'AvevaMarineSample'
        $fakeForbDbDir = Join-Path $fakeForbProj 'ams000'
        $fakeForbDb = Join-Path $fakeForbDbDir 'ams8000_0001'
        $fakeForbParent = Join-Path $b6Root 'forbidden-live'
        $fakeIsoProj = Join-Path $b6Root 'isolated\AvevaMarineSample'
        $fakeIsoDbDir = Join-Path $fakeIsoProj 'ams000'
        $fakeIsoDb = Join-Path $fakeIsoDbDir 'ams8000_0001'
        $fakeIsoDbHardlink = Join-Path $b6Root 'isolated\ams8000_hardlink_copy'
        $b6Junction = Join-Path $b6Root 'junction-proj'
        $b6AncestorJunc = Join-Path $b6Root 'ancestor-junc'
        New-Item -ItemType Directory -Force -Path $fakeForbDbDir, $fakeIsoDbDir | Out-Null
        Set-Content -LiteralPath $fakeForbDb -Value 'live-db-bytes' -NoNewline
        Set-Content -LiteralPath $fakeIsoDb -Value 'isolated-db-bytes' -NoNewline
        & fsutil hardlink create $fakeIsoDbHardlink $fakeIsoDb | Out-Null
        New-Item -ItemType Junction -Path $b6Junction -Target $fakeIsoProj | Out-Null
        New-Item -ItemType Junction -Path $b6AncestorJunc -Target (Join-Path $b6Root 'isolated') | Out-Null

        try {
            $threwEmpty = $false
            try { $null = Assert-IsolatedProjectDir -ProjectDir '' -ForbiddenSource $fakeForb -ScriptName 'Test' } catch { $threwEmpty = $true }
            Assert-True $threwEmpty 'WaveD B6: Assert-IsolatedProjectDir rejects empty ProjectDir'

            $threwExact = $false
            try { $null = Assert-IsolatedProjects -Root $fakeForb -Original $fakeForb } catch { $threwExact = $true }
            Assert-True $threwExact 'WaveD B6: Assert-IsolatedProjects rejects exact ForbiddenSource'

            $threwChild = $false
            try { $null = Assert-IsolatedProjectDir -ProjectDir $fakeForbProj -ForbiddenSource $fakeForb -ScriptName 'Test' } catch { $threwChild = $true }
            Assert-True $threwChild 'WaveD B6: Assert-IsolatedProjectDir rejects subdirectory of ForbiddenSource'

            $threwParent = $false
            try { $null = Assert-IsolatedProjects -Root $fakeForbParent -Original $fakeForb } catch { $threwParent = $true }
            Assert-True $threwParent 'WaveD B6: Assert-IsolatedProjects rejects parent containing ForbiddenSource'

            $fso = New-Object -ComObject Scripting.FileSystemObject
            $shortForbProj = $fso.GetFolder($fakeForbProj).ShortPath
            $threwShort = $false
            try { $null = Assert-IsolatedProjectDir -ProjectDir $shortForbProj -ForbiddenSource $fakeForb -ScriptName 'Test' } catch { $threwShort = $true }
            Assert-True $threwShort 'WaveD B6: Assert-IsolatedProjectDir rejects 8.3 short path inside ForbiddenSource'

            $threwUnc = $false
            try { $null = Assert-IsolatedProjectDir -ProjectDir ("\\?\" + $fakeIsoProj) -ForbiddenSource $fakeForb -ScriptName 'Test' } catch { $threwUnc = $true }
            Assert-True $threwUnc 'WaveD B6: Assert-IsolatedProjectDir rejects \\?\ device-namespace path'

            $prevBaselineEnv = $env:L3_E3D_BASELINE_DIR
            $env:L3_E3D_BASELINE_DIR = Join-Path $b6Root 'isolated'
            $threwEnv = $false
            try {
                $null = Assert-IsolatedProjectDir -ProjectDir $fakeIsoProj -ForbiddenSource $fakeForb -ScriptName 'Test'
            } catch {
                $threwEnv = $true
            } finally {
                if ($null -eq $prevBaselineEnv) { Remove-Item Env:L3_E3D_BASELINE_DIR -ErrorAction SilentlyContinue }
                else { $env:L3_E3D_BASELINE_DIR = $prevBaselineEnv }
            }
            Assert-True $threwEnv 'WaveD B6: Assert-IsolatedProjectDir rejects L3_E3D_BASELINE_DIR match'

            $threwJunc = $false
            try { $null = Assert-IsolatedProjectDir -ProjectDir $b6Junction -ForbiddenSource $fakeForb -ScriptName 'Test' } catch { $threwJunc = $true }
            Assert-True $threwJunc 'WaveD B6: Assert-IsolatedProjectDir rejects Windows junction'

            $deepThroughJunc = Join-Path $b6AncestorJunc 'AvevaMarineSample\ams000\ams8000_0001'
            $threwDeepJuncProj = $false
            try { $null = Assert-IsolatedProjectDir -ProjectDir (Join-Path $b6AncestorJunc 'AvevaMarineSample\ams000') -ForbiddenSource $fakeForb -ScriptName 'Test' } catch { $threwDeepJuncProj = $true }
            $threwDeepJuncDb = $false
            try { $null = Assert-IsolatedDbFile -DbFile $deepThroughJunc -ForbiddenSource $fakeForb -ScriptName 'Test' } catch { $threwDeepJuncDb = $true }
            Assert-True ($threwDeepJuncProj -and $threwDeepJuncDb) 'WaveD B6: Assert-Isolated* rejects multi-level ancestor junction'

            $threwHardlink = $false
            try { $null = Assert-IsolatedDbFile -DbFile $fakeIsoDb -ForbiddenSource $fakeForb -ScriptName 'Test' } catch { $threwHardlink = $true }
            Assert-True $threwHardlink 'WaveD B6: Assert-IsolatedDbFile rejects hardlinked DB file fail-closed'
            if (Test-Path -LiteralPath $fakeIsoDbHardlink) { Remove-Item -LiteralPath $fakeIsoDbHardlink -Force }

            $okIsoProj = Assert-IsolatedProjectDir -ProjectDir $fakeIsoProj -ForbiddenSource $fakeForb -ScriptName 'Test'
            $okIsoDb = Assert-IsolatedDbFile -DbFile $fakeIsoDb -ForbiddenSource $fakeForb -ScriptName 'Test'
            Assert-True (($okIsoProj -eq [System.IO.Path]::GetFullPath($fakeIsoProj)) -and ($okIsoDb -eq [System.IO.Path]::GetFullPath($fakeIsoDb))) 'WaveD B6: Assert-IsolatedProjectDir & Assert-IsolatedDbFile accept clean isolated target'

            $nullOut = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-AmsIncrementInPlace.ps1') 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($nullOut -join "`n") -match 'Run-PortableIncrement')) "WaveD B6: Run-AmsIncrementInPlace rejects empty default ProjectDir (exit=$LASTEXITCODE)"
            $nullOutRvm = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Export-AmsRvm.ps1') 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($nullOutRvm -join "`n") -match 'Run-PortableIncrement|Export-SuiteRvmTruth|Invoke-SuiteMacro')) "WaveD B6: Export-AmsRvm rejects empty default ProjectDir (exit=$LASTEXITCODE)"
            $nullOutTty = & pwsh -NoProfile -NonInteractive -File (Join-Path $repo 'scripts\e3d\Test-TtyNetWindow.ps1') 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($nullOutTty -join "`n") -match 'Run-PortableIncrement')) "WaveD B6: Test-TtyNetWindow rejects empty default ProjectDir (exit=$LASTEXITCODE)"
            $nullOutPrep = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Prepare-AmsIncrementRvmAssets.ps1') -ExecuteReady -RunId 'b6empty01' -Output (Join-Path $b6Root 'prep-empty') 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($nullOutPrep -join "`n") -match 'Run-PortableIncrement')) "WaveD B6: Prepare-AmsIncrementRvmAssets -ExecuteReady rejects empty default ProjectDir (exit=$LASTEXITCODE)"

            $outSplitInplace = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-AmsIncrementInPlace.ps1') `
                -ProjectDir $fakeIsoProj -ForbiddenSource $fakeForb -DbFile $fakeForbDb 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outSplitInplace -join "`n") -match '正式原件')) "WaveD B6: Run-AmsIncrementInPlace rejects split isolated ProjectDir + forbidden DbFile (exit=$LASTEXITCODE)" ($outSplitInplace -join "`n")
            $outSplitRvm = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Export-AmsRvm.ps1') `
                -ProjectDir $fakeIsoProj -ForbiddenSource $fakeForb -DbFile $fakeForbDb 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outSplitRvm -join "`n") -match '正式原件')) "WaveD B6: Export-AmsRvm rejects split isolated ProjectDir + forbidden DbFile (exit=$LASTEXITCODE)" ($outSplitRvm -join "`n")
            $outSplitTty = & pwsh -NoProfile -NonInteractive -File (Join-Path $repo 'scripts\e3d\Test-TtyNetWindow.ps1') `
                -ProjectDir $fakeIsoProj -ForbiddenSource $fakeForb -DbFile $fakeForbDb 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outSplitTty -join "`n") -match '正式原件')) "WaveD B6: Test-TtyNetWindow rejects split isolated ProjectDir + forbidden DbFile (exit=$LASTEXITCODE)" ($outSplitTty -join "`n")

            $outLegacyInplace = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Run-AmsIncrementInPlace.ps1') `
                -ProjectDir $shortForbProj -ForbiddenSource $fakeForb -DbFile $fakeForbDb 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outLegacyInplace -join "`n") -match '正式原件')) "WaveD B6: Run-AmsIncrementInPlace rejects 8.3 ForbiddenSource before E3D (exit=$LASTEXITCODE)" ($outLegacyInplace -join "`n")

            $outLegacyRvm = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Export-AmsRvm.ps1') `
                -ProjectDir $fakeForbProj -ForbiddenSource $fakeForb -DbFile $fakeForbDb 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outLegacyRvm -join "`n") -match '正式原件')) "WaveD B6: Export-AmsRvm rejects ForbiddenSource before E3D (exit=$LASTEXITCODE)" ($outLegacyRvm -join "`n")

            $b6OutCaseRun = Join-Path $b6Root 'case-run-out'
            $outLegacyCase = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Export-AmsIncrementCaseRvm.ps1') `
                -Mode run -Case 'equi-move' -RunId 'b6test01' -Output $b6OutCaseRun -ProjectDir $fakeForbProj -ForbiddenSource $fakeForb -DbFile $fakeForbDb 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outLegacyCase -join "`n") -match '正式原件')) "WaveD B6: Export-AmsIncrementCaseRvm -Mode run rejects ForbiddenSource fail-closed (exit=$LASTEXITCODE)" ($outLegacyCase -join "`n")

            $b6OutAssets = Join-Path $b6Root 'assets-out'
            $outLegacyPrep = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Prepare-AmsIncrementRvmAssets.ps1') `
                -ExecuteReady -RunId 'b6test02' -Output $b6OutAssets -ProjectDir $fakeForbProj -ForbiddenSource $fakeForb 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outLegacyPrep -join "`n") -match '正式原件')) "WaveD B6: Prepare-AmsIncrementRvmAssets -ExecuteReady rejects ForbiddenSource (exit=$LASTEXITCODE)" ($outLegacyPrep -join "`n")

            $outLegacyAtt = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'New-SuiteAttDump.ps1') `
                -OutFile (Join-Path $b6Root 'att.txt') -IsolatedProjectsDir $fakeForb -Source $fakeForb 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outLegacyAtt -join "`n") -match '正式原件')) "WaveD B6: New-SuiteAttDump rejects Source match (exit=$LASTEXITCODE)" ($outLegacyAtt -join "`n")

            $outLegacyAttTrav = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'New-SuiteAttDump.ps1') `
                -OutFile (Join-Path $b6Root 'att2.txt') -IsolatedProjectsDir (Join-Path $b6Root 'isolated') -DbFile '..\forbidden-live\E3D3.1\AvevaMarineSample\ams000\ams8000_0001' -Source $fakeForb 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outLegacyAttTrav -join "`n") -match '正式原件|越出')) "WaveD B6: New-SuiteAttDump rejects DbFile traversal outside IsolatedProjectsDir (exit=$LASTEXITCODE)" ($outLegacyAttTrav -join "`n")

            $outLegacyTty = & pwsh -NoProfile -NonInteractive -File (Join-Path $repo 'scripts\e3d\Test-TtyNetWindow.ps1') `
                -ProjectDir $fakeForbProj -ForbiddenSource $fakeForb -DbFile $fakeForbDb 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outLegacyTty -join "`n") -match '正式原件')) "WaveD B6: Test-TtyNetWindow rejects ForbiddenSource (exit=$LASTEXITCODE)" ($outLegacyTty -join "`n")

            $outLegacyRec = & pwsh -NoProfile -NonInteractive -File (Join-Path $repo 'scripts\e3d\Record-Db8000SessionChain.ps1') `
                -TargetDbFile $fakeForbDb -ProjectDir $fakeForbProj -ForbiddenSource $fakeForb -Output 'output/b6-rec-neg' 2>&1
            Assert-True ($LASTEXITCODE -ne 0 -and (($outLegacyRec -join "`n") -match '正式原件')) "WaveD B6: Record-Db8000SessionChain rejects ForbiddenSource before cargo build (exit=$LASTEXITCODE)" ($outLegacyRec -join "`n")

            $b6OutCasePlan = Join-Path $b6Root 'case-plan-out'
            $outPlanOk = & pwsh -NoProfile -NonInteractive -File (Join-Path $suiteDir 'Export-AmsIncrementCaseRvm.ps1') `
                -Mode plan -Case 'equi-move' -RunId 'b6plan01' -Output $b6OutCasePlan 2>&1
            Assert-True ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath (Join-Path $b6OutCasePlan 'case.json')) -and (Test-Path -LiteralPath (Join-Path $b6OutCasePlan 'result.json'))) "WaveD B6: Export-AmsIncrementCaseRvm -Mode plan stays runnable offline without -ProjectDir (exit=$LASTEXITCODE)" ($outPlanOk -join "`n")
        }
        finally {
            if (Test-Path -LiteralPath $fakeIsoDbHardlink) { Remove-Item -LiteralPath $fakeIsoDbHardlink -Force -ErrorAction SilentlyContinue }
            if (Test-Path -LiteralPath $b6Junction) { [System.IO.Directory]::Delete($b6Junction) }
            if (Test-Path -LiteralPath $b6AncestorJunc) { [System.IO.Directory]::Delete($b6AncestorJunc) }
        }
    }
    finally {
        $env:INCR_SUITE_LOCAL_CONFIG = $prevEnv
    }
}
finally {
    if (Test-Path -LiteralPath $tmpRoot) { Remove-Item -LiteralPath $tmpRoot -Recurse -Force -ErrorAction SilentlyContinue }
}

Write-Host "`nSummary: $passed passed, $failed failed."
exit $(if ($failed -eq 0) { 0 } else { 1 })
