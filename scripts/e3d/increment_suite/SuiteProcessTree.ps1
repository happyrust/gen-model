#requires -Version 7
<#
.SYNOPSIS
    增量套件公共入口的 E3D 进程归属识别（GitHub #326）。

.DESCRIPTION
    `Invoke-SuiteMacro.ps1` 收尾时必须只识别并回收本次步序由驱动器自己拉起的 E3D 进程
    （`l3_suite` → `launch_detached.ps1` → `des` → `pdmsconsole`/`mon`/`adm`），绝不凭
    起始时间误杀在入口之外独立打开的 E3D 会话。

    两个独立来源互相兜底：
      1. 驱动器在跑时每隔 1 秒沿 `Win32_Process` 父子链登记所有后代 PID；
      2. 驱动器退出后从 `driver.log` 回读 `detached pid=<N>`（`launch_detached.ps1` 落盘的真实 PID），
         再按当前活动进程表向下展开其子进程（例如 `des` 拉起的 `pdmsconsole`）。
    最后叠加起始时间下界（`$StepStart.AddSeconds(-2)`）防 Windows PID 复用误命中更早存在的外部进程。
#>

function Get-LiveProcessTable {
    try {
        @(Get-CimInstance -ClassName Win32_Process -ErrorAction Stop | ForEach-Object {
                [pscustomobject]@{
                    ProcessId       = [int]$_.ProcessId
                    ParentProcessId = [int]$_.ParentProcessId
                    Name            = [string]$_.Name
                    StartTime       = $_.CreationDate
                }
            })
    }
    catch {
        @()
    }
}

function Get-DescendantProcessIds {
    param(
        [int[]]$SeedPids = @(),
        [object[]]$ProcessTable = @()
    )
    $visited = [System.Collections.Generic.HashSet[int]]::new()
    $queue = [System.Collections.Generic.Queue[int]]::new()
    foreach ($seed in $SeedPids) {
        if ($seed -gt 0 -and $visited.Add($seed)) {
            $queue.Enqueue($seed)
        }
    }
    if (-not $queue.Count) { return @() }

    $childrenByParent = @{}
    foreach ($row in $ProcessTable) {
        if ($null -eq $row) { continue }
        $ppid = [int]$row.ParentProcessId
        $pidVal = [int]$row.ProcessId
        if ($pidVal -le 0) { continue }
        if (-not $childrenByParent.ContainsKey($ppid)) {
            $childrenByParent[$ppid] = [System.Collections.Generic.List[int]]::new()
        }
        $childrenByParent[$ppid].Add($pidVal)
    }

    while ($queue.Count -gt 0) {
        $cur = $queue.Dequeue()
        if ($childrenByParent.ContainsKey($cur)) {
            foreach ($child in $childrenByParent[$cur]) {
                if ($visited.Add($child)) {
                    $queue.Enqueue($child)
                }
            }
        }
    }
    return @($visited)
}

function Get-DriverDetachedPids {
    param(
        [string]$DriverLogText = ''
    )
    if ([string]::IsNullOrEmpty($DriverLogText)) { return @() }
    $set = [System.Collections.Generic.HashSet[int]]::new()
    foreach ($m in [regex]::Matches($DriverLogText, 'detached pid=(\d+)')) {
        $val = 0
        if ([int]::TryParse($m.Groups[1].Value, [ref]$val) -and $val -gt 0) {
            [void]$set.Add($val)
        }
    }
    return @($set)
}

function Split-SuiteE3dProcesses {
    param(
        [object[]]$LiveE3d = @(),
        [object[]]$ProcessTable = @(),
        [int[]]$TrackedOwnedPids = @(),
        [int[]]$DetachedPids = @(),
        [datetime]$StepStart = [datetime]::MinValue
    )
    $seeds = [System.Collections.Generic.List[int]]::new()
    foreach ($p in $TrackedOwnedPids) { if ($p -gt 0) { $seeds.Add($p) } }
    foreach ($p in $DetachedPids) { if ($p -gt 0) { $seeds.Add($p) } }

    $ownedSet = [System.Collections.Generic.HashSet[int]]::new()
    foreach ($id in (Get-DescendantProcessIds -SeedPids $seeds.ToArray() -ProcessTable $ProcessTable)) {
        [void]$ownedSet.Add($id)
    }

    $floor = if ($StepStart -gt [datetime]::MinValue.AddSeconds(5)) { $StepStart.AddSeconds(-2) } else { [datetime]::MinValue }
    $owned = [System.Collections.Generic.List[object]]::new()
    $external = [System.Collections.Generic.List[object]]::new()

    foreach ($proc in $LiveE3d) {
        if ($null -eq $proc) { continue }
        $pidVal = if ($proc.PSObject.Properties['Id']) { [int]$proc.Id } else { [int]$proc.ProcessId }
        $started = $null
        try {
            if ($proc.PSObject.Properties['StartTime']) { $started = $proc.StartTime }
            elseif ($proc.PSObject.Properties['CreationDate']) { $started = $proc.CreationDate }
        }
        catch { $started = $null }

        $isOwned = $ownedSet.Contains($pidVal)
        # 防 PID 复用：如果该进程明确早于本步启动之前就已存在，绝不当作本步自有进程。
        if ($isOwned -and ($started -is [datetime]) -and $floor -gt [datetime]::MinValue -and $started -lt $floor) {
            $isOwned = $false
        }
        if ($isOwned) { $owned.Add($proc) } else { $external.Add($proc) }
    }

    return [pscustomobject]@{
        Owned    = @($owned.ToArray())
        External = @($external.ToArray())
    }
}
