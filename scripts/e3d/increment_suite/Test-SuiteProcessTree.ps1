#requires -Version 7
<#
.SYNOPSIS
    `SuiteProcessTree.ps1` 与 `Invoke-SuiteMacro.ps1` 进程归属收尾逻辑的离线自测（GitHub #326）。

.DESCRIPTION
    不启动真实 E3D，覆盖：
      1. `Invoke-SuiteMacro.ps1` 与 `SuiteProcessTree.ps1` 的 PowerShell 语法解析；
      2. 纯进程表测试：多层父子链、入口外新开 E3D（原 #326 误杀场景）、`driver.log` 的
         `detached pid` 兜底及子进程展开、PID 复用早于本步启动时刻防护、父子环防护；
      3. 真实无害子进程树演练：拉起一组嵌套 `pwsh`（模拟驱动器 → 孙进程）与一个同级独立
         `pwsh`（模拟入口外新开 E3D），校验真实 `Get-LiveProcessTable` 仅将嵌套树归为
         Owned、独立兄弟归为 External，并在 `finally` 完整收掉全部测试进程。
#>

$ErrorActionPreference = 'Stop'
$suiteDir = $PSScriptRoot
. (Join-Path $suiteDir 'SuiteProcessTree.ps1')

$passed = 0
function Assert-True([bool]$Condition, [string]$Message) {
    if (-not $Condition) { throw "ASSERT FAILED: $Message" }
}
function Run-Test([string]$Name, [scriptblock]$Body) {
    & $Body
    $script:passed++
    Write-Host ("  PASS: {0}" -f $Name)
}

Write-Host '=== Test-SuiteProcessTree (#326) ==='

Run-Test 'PowerShell syntax check for SuiteProcessTree.ps1 and Invoke-SuiteMacro.ps1' {
    foreach ($file in @('SuiteProcessTree.ps1', 'Invoke-SuiteMacro.ps1')) {
        $tokens = $null; $errors = $null
        [void][System.Management.Automation.Language.Parser]::ParseFile(
            (Join-Path $suiteDir $file), [ref]$tokens, [ref]$errors
        )
        Assert-True ($errors.Count -eq 0) ("$file has syntax errors: " + (($errors | ForEach-Object { $_.Message }) -join '; '))
    }
}

Run-Test 'Direct driver descendant tree marks own des + pdmsconsole as Owned' {
    $stepStart = [datetime]'2026-11-21T16:00:00'
    $table = @(
        [pscustomobject]@{ ProcessId = 100; ParentProcessId = 10; Name = 'l3_suite.exe'; StartTime = $stepStart }
        [pscustomobject]@{ ProcessId = 200; ParentProcessId = 100; Name = 'pwsh.exe'; StartTime = $stepStart.AddSeconds(1) }
        [pscustomobject]@{ ProcessId = 300; ParentProcessId = 200; Name = 'des.exe'; StartTime = $stepStart.AddSeconds(2) }
        [pscustomobject]@{ ProcessId = 400; ParentProcessId = 300; Name = 'pdmsconsole.exe'; StartTime = $stepStart.AddSeconds(3) }
    )
    $liveE3d = @(
        [pscustomobject]@{ Id = 300; Name = 'des'; StartTime = $stepStart.AddSeconds(2) }
        [pscustomobject]@{ Id = 400; Name = 'pdmsconsole'; StartTime = $stepStart.AddSeconds(3) }
    )
    $split = Split-SuiteE3dProcesses -LiveE3d $liveE3d -ProcessTable $table -TrackedOwnedPids @(100) -DetachedPids @() -StepStart $stepStart
    Assert-True ($split.Owned.Count -eq 2) "expected 2 owned, got $($split.Owned.Count)"
    Assert-True ($split.External.Count -eq 0) "expected 0 external, got $($split.External.Count)"
}

Run-Test 'External E3D opened AFTER stepStart is classified External and never Owned (#326 regression)' {
    $stepStart = [datetime]'2026-11-21T16:00:00'
    $table = @(
        [pscustomobject]@{ ProcessId = 50; ParentProcessId = 1; Name = 'explorer.exe'; StartTime = $stepStart.AddHours(-2) }
        [pscustomobject]@{ ProcessId = 900; ParentProcessId = 50; Name = 'des.exe'; StartTime = $stepStart.AddSeconds(15) }
        [pscustomobject]@{ ProcessId = 901; ParentProcessId = 900; Name = 'pdmsconsole.exe'; StartTime = $stepStart.AddSeconds(16) }
    )
    $liveE3d = @(
        [pscustomobject]@{ Id = 900; Name = 'des'; StartTime = $stepStart.AddSeconds(15) }
        [pscustomobject]@{ Id = 901; Name = 'pdmsconsole'; StartTime = $stepStart.AddSeconds(16) }
    )
    $split = Split-SuiteE3dProcesses -LiveE3d $liveE3d -ProcessTable $table -TrackedOwnedPids @(100, 200) -DetachedPids @(300) -StepStart $stepStart
    Assert-True ($split.Owned.Count -eq 0) "external E3D must never be owned"
    Assert-True ($split.External.Count -eq 2) "expected 2 external processes"
}

Run-Test 'Detached des discovered only via driver.log plus its live child are Owned while external stays External' {
    $stepStart = [datetime]'2026-11-21T16:00:00'
    $logText = "E3D project root: X:\dummy`ndetached pid=500`n"
    $detached = @(Get-DriverDetachedPids -DriverLogText $logText)
    Assert-True ($detached.Count -eq 1 -and $detached[0] -eq 500) "expected detached pid 500"

    $table = @(
        [pscustomobject]@{ ProcessId = 500; ParentProcessId = 9999; Name = 'des.exe'; StartTime = $stepStart.AddSeconds(2) }
        [pscustomobject]@{ ProcessId = 501; ParentProcessId = 500; Name = 'pdmsconsole.exe'; StartTime = $stepStart.AddSeconds(3) }
        [pscustomobject]@{ ProcessId = 900; ParentProcessId = 50; Name = 'des.exe'; StartTime = $stepStart.AddSeconds(5) }
    )
    $liveE3d = @(
        [pscustomobject]@{ Id = 500; Name = 'des'; StartTime = $stepStart.AddSeconds(2) }
        [pscustomobject]@{ Id = 501; Name = 'pdmsconsole'; StartTime = $stepStart.AddSeconds(3) }
        [pscustomobject]@{ Id = 900; Name = 'des'; StartTime = $stepStart.AddSeconds(5) }
    )
    $split = Split-SuiteE3dProcesses -LiveE3d $liveE3d -ProcessTable $table -TrackedOwnedPids @(100) -DetachedPids $detached -StepStart $stepStart
    $ownedIds = @($split.Owned | ForEach-Object { $_.Id } | Sort-Object)
    $extIds = @($split.External | ForEach-Object { $_.Id } | Sort-Object)
    Assert-True (($ownedIds -join ',') -eq '500,501') "expected owned 500,501 got $($ownedIds -join ',')"
    Assert-True (($extIds -join ',') -eq '900') "expected external 900 got $($extIds -join ',')"
}

Run-Test 'PID reuse guard rejects pre-existing process started before stepStart' {
    $stepStart = [datetime]'2026-11-21T16:00:00'
    $table = @(
        [pscustomobject]@{ ProcessId = 500; ParentProcessId = 50; Name = 'des.exe'; StartTime = $stepStart.AddMinutes(-30) }
    )
    $liveE3d = @(
        [pscustomobject]@{ Id = 500; Name = 'des'; StartTime = $stepStart.AddMinutes(-30) }
    )
    $split = Split-SuiteE3dProcesses -LiveE3d $liveE3d -ProcessTable $table -TrackedOwnedPids @() -DetachedPids @(500) -StepStart $stepStart
    Assert-True ($split.Owned.Count -eq 0) "older pre-existing process must not be treated as owned"
    Assert-True ($split.External.Count -eq 1) "older pre-existing process must be external"
}

Run-Test 'Cycle guard terminates cleanly on corrupted parent-child graph' {
    $table = @(
        [pscustomobject]@{ ProcessId = 10; ParentProcessId = 20; Name = 'a'; StartTime = Get-Date }
        [pscustomobject]@{ ProcessId = 20; ParentProcessId = 10; Name = 'b'; StartTime = Get-Date }
        [pscustomobject]@{ ProcessId = 30; ParentProcessId = 20; Name = 'c'; StartTime = Get-Date }
    )
    $ids = @(Get-DescendantProcessIds -SeedPids @(10) -ProcessTable $table | Sort-Object)
    Assert-True (($ids -join ',') -eq '10,20,30') "expected 10,20,30 got $($ids -join ',')"
}

Run-Test 'Real live fake-process tree rehearsal separates nested child from independent sibling' {
    $stepStart = Get-Date
    $childPidFile = Join-Path ([IO.Path]::GetTempPath()) ("suite-tree-test-" + [guid]::NewGuid().ToString('N') + '.pid')
    $driverProc = $null
    $externalProc = $null
    $grandChildPid = 0
    try {
        $driverCmd = "`$c = Start-Process -FilePath pwsh -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 30' -PassThru -WindowStyle Hidden; [IO.File]::WriteAllText('$childPidFile', [string]`$c.Id); Start-Sleep -Seconds 30"
        $driverProc = Start-Process -FilePath pwsh -ArgumentList '-NoProfile', '-Command', $driverCmd -PassThru -WindowStyle Hidden
        $externalProc = Start-Process -FilePath pwsh -ArgumentList '-NoProfile', '-Command', 'Start-Sleep -Seconds 30' -PassThru -WindowStyle Hidden

        for ($i = 0; $i -lt 40; $i++) {
            if (Test-Path -LiteralPath $childPidFile) {
                $raw = [IO.File]::ReadAllText($childPidFile).Trim()
                if ([int]::TryParse($raw, [ref]$grandChildPid) -and $grandChildPid -gt 0) { break }
            }
            Start-Sleep -Milliseconds 150
        }
        Assert-True ($grandChildPid -gt 0) "failed to observe spawned grandchild pid"

        $table = Get-LiveProcessTable
        $tracked = @(Get-DescendantProcessIds -SeedPids @([int]$driverProc.Id) -ProcessTable $table)
        Assert-True ($tracked -contains $grandChildPid) "grandchild $grandChildPid must be inside driver tree"
        Assert-True ($tracked -notcontains [int]$externalProc.Id) "external sibling $($externalProc.Id) must not be inside driver tree"

        $liveSubset = @(
            (Get-Process -Id $grandChildPid -ErrorAction Stop),
            (Get-Process -Id $externalProc.Id -ErrorAction Stop)
        )
        $split = Split-SuiteE3dProcesses -LiveE3d $liveSubset -ProcessTable $table -TrackedOwnedPids $tracked -DetachedPids @() -StepStart $stepStart
        $ownedIds = @($split.Owned | ForEach-Object { $_.Id })
        $extIds = @($split.External | ForEach-Object { $_.Id })
        Assert-True (($ownedIds -join ',') -eq "$grandChildPid") "expected owned=$grandChildPid got $($ownedIds -join ',')"
        Assert-True (($extIds -join ',') -eq "$($externalProc.Id)") "expected external=$($externalProc.Id) got $($extIds -join ',')"
    }
    finally {
        foreach ($killId in @($grandChildPid, $(if ($driverProc) { $driverProc.Id } else { 0 }), $(if ($externalProc) { $externalProc.Id } else { 0 }))) {
            if ($killId -gt 0) { Stop-Process -Id $killId -Force -ErrorAction SilentlyContinue }
        }
        Remove-Item -LiteralPath $childPidFile -Force -ErrorAction SilentlyContinue
    }
}

Write-Host ("ALL {0} TESTS PASSED" -f $passed)
exit 0
