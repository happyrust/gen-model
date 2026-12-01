#requires -Version 7
<#
.SYNOPSIS
    一键构建隔离 E3D 沙箱副本并串行执行「布置专业规则校验 (#178-#201)」全套 PML 建模与回读验证宏。

.DESCRIPTION
    安全红线保障：
      1. 所有写库操作严格限制在私有隔离副本（缺省 .agent-tmp/e3d-rule-check-layout/project/aps），
         包含原工程路径黑名单拦截、零 reparse point（junction/symlink）校验、零硬链接校验、
         以及执行前后原基线目录只读指纹核对。
      2. 不硬编码任何访问端点、令牌或秘密口令；复用仓库既有 scripts/e3d/run_ams_c_entrymacro.bat。
      3. 对同一沙箱库的全部 E3D TTY 会话严格串行执行，每步核验退出码、结束标记、零 E3D 报错行、
         以及目标数据库会话号（sesno）精确递增 +1。

.EXAMPLE
    # 静态纪律检查（不启动 E3D）
    pwsh -NoProfile -File scripts/e3d/rule_check_layout_suite/Invoke-LayoutRuleSuite.ps1 -CheckOnly

.EXAMPLE
    # 从基线重置私有沙箱库并实跑全部建模宏 + 回读校验
    pwsh -NoProfile -File scripts/e3d/rule_check_layout_suite/Invoke-LayoutRuleSuite.ps1 -ResetSandbox
#>
[CmdletBinding()]
param(
    [string]$SandboxRoot = '',
    [string]$BaselineRoot = '',
    [string]$InstallDir = '',
    [string]$OutputDir = '',
    [switch]$ResetSandbox,
    [switch]$DryRun,
    [switch]$CheckOnly,
    [int]$TimeoutSecs = 600
)

$ErrorActionPreference = 'Stop'
$suiteDir = $PSScriptRoot
$repoRoot = (Resolve-Path -LiteralPath (Join-Path $suiteDir '..\..\..')).Path

if (-not $SandboxRoot) {
    $SandboxRoot = Join-Path $repoRoot '.agent-tmp\e3d-rule-check-layout\project\aps'
}
if (-not $BaselineRoot) {
    $BaselineRoot = if ($env:L3_E3D_BASELINE_DIR) { $env:L3_E3D_BASELINE_DIR } else { 'D:\AVEVA\Projects\E3D3.1' }
}
if (-not $InstallDir) {
    if ($env:L3_E3D_INSTALL_DIR -and (Test-Path -LiteralPath (Join-Path $env:L3_E3D_INSTALL_DIR 'des.exe'))) {
        $InstallDir = $env:L3_E3D_INSTALL_DIR
    } elseif (Test-Path -LiteralPath 'E:\reverse\e3d\shadow_e3d31_gen_model_test\des.exe') {
        $InstallDir = 'E:\reverse\e3d\shadow_e3d31_gen_model_test'
    } else {
        throw '未找到可用的 E3D 安装目录（请设置环境变量 L3_E3D_INSTALL_DIR）'
    }
}
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
if (-not $OutputDir) {
    $OutputDir = Join-Path $repoRoot ".agent-tmp\e3d-rule-check-layout\runs\$stamp"
}
if ($OutputDir -match '\s' -or $SandboxRoot -match '\s') {
    throw "路径不得包含空格（E3D 启动脚本限制）：SandboxRoot=$SandboxRoot OutputDir=$OutputDir"
}

function Write-Utf8NoBom([string]$Path, [string]$Text) {
    $parent = Split-Path -Parent $Path
    if ($parent) { New-Item -ItemType Directory -Force -Path $parent | Out-Null }
    [System.IO.File]::WriteAllText($Path, $Text, (New-Object System.Text.UTF8Encoding $false))
}

# ── 1. 静态审查全部 PML 宏 ──────────────────────────────────────────────────────
$stepsSpec = @(
    [ordered]@{ id = '00_setup_cata';        file = 'pml/00_setup_cata.mac';        kind = 'write'; dbnum = 250193; mdb = '/ALL -module=81 -modulename=Paragon' }
    [ordered]@{ id = '01_setup_stru';        file = 'pml/01_setup_stru.mac';        kind = 'write'; dbnum = 250132; mdb = '/ALL' }
    [ordered]@{ id = '02_group_a_space';     file = 'pml/02_group_a_space.mac';     kind = 'write'; dbnum = 250132; mdb = '/ALL' }
    [ordered]@{ id = '03_group_b_inst';      file = 'pml/03_group_b_inst.mac';      kind = 'write'; dbnum = 250132; mdb = '/ALL' }
    [ordered]@{ id = '04_group_c_bran';      file = 'pml/04_group_c_bran.mac';      kind = 'write'; dbnum = 250132; mdb = '/ALL' }
    [ordered]@{ id = '05_group_d_path_attr'; file = 'pml/05_group_d_path_attr.mac'; kind = 'write'; dbnum = 250132; mdb = '/ALL' }
    [ordered]@{ id = '06_readback_audit';    file = 'pml/06_readback_audit.mac';    kind = 'probe'; dbnum = 0;      mdb = '/ALL' }
)

New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$plan = New-Object System.Collections.Generic.List[object]
$problems = New-Object System.Collections.Generic.List[string]

foreach ($s in $stepsSpec) {
    $srcMacro = Join-Path $suiteDir ($s.file -replace '/', '\')
    if (-not (Test-Path -LiteralPath $srcMacro -PathType Leaf)) {
        $problems.Add("缺失宏文件：$srcMacro")
        continue
    }
    $renderedMacro = Join-Path $OutputDir "$($s.id).mac"
    $renderedLog = Join-Path $OutputDir "$($s.id).log"
    $raw = Get-Content -LiteralPath $srcMacro -Raw -Encoding UTF8
    $text = $raw.Replace('{{LOG_PATH}}', ($renderedLog -replace '\\', '/'))
    if ($text -match '\{\{') {
        $problems.Add("$($s.file)：存在未替换的占位符")
    }
    $bare = @($text -split "`r?`n" | ForEach-Object { $_.Trim() } | Where-Object { $_ -and -not $_.StartsWith('--') })
    $saves = @($bare | Where-Object { $_ -match '^(SAVEWORK\b|SAVE\s+WORK\b)' }).Count
    if ($s.kind -eq 'write' -and $saves -ne 1) {
        $problems.Add("$($s.file)：写步必须恰好 1 句 SAVEWORK（实得 $saves）")
    }
    if ($s.kind -eq 'probe' -and $saves -ne 0) {
        $problems.Add("$($s.file)：只读回读宏不得含 SAVEWORK")
    }
    if (@($bare | Where-Object { $_ -match '^(QUIT|FINISH)\b' }).Count) {
        $problems.Add("$($s.file)：不得自带 QUIT/FINISH（会话由 l3_suite 驱动器收尾）")
    }
    if (@($bare | Where-Object { $_ -match '^(MERGE|PURGE|COMPACT)\b' }).Count) {
        $problems.Add("$($s.file)：禁止包含 MERGE/PURGE/COMPACT")
    }
    $opens = @($bare | Where-Object { $_ -match '^ALPHA\s+LOG\s+"' }).Count
    $closes = @($bare | Where-Object { $_ -match '^ALPHA\s+LOG\s+END\b' }).Count
    if ($opens -ne 1 -or $closes -ne 1) {
        $problems.Add("$($s.file)：ALPHA LOG 未成对（open=$opens close=$closes）")
    }
    $doneMarker = $null
    foreach ($line in $bare) {
        if ($line -match '^\$P\s+(\S+-DONE)\s*$') { $doneMarker = $Matches[1] }
    }
    if (-not $doneMarker) {
        $problems.Add("$($s.file)：缺少 `$P ...-DONE 结束标记")
    }
    $nonAscii = @($bare | Where-Object { $_ -match '[^\x00-\x7F]' }).Count
    if ($nonAscii -gt 0) {
        $problems.Add("$($s.file)：非注释行包含 $nonAscii 行非 ASCII 字符")
    }

    $effectiveKind = $s.kind
    if ($DryRun -and $s.kind -eq 'write') {
        $text = [regex]::Replace($text, '(?im)^[ \t]*(SAVEWORK\b|SAVE[ \t]+WORK\b).*$', '$$P DRYRUN-SAVEWORK-SKIPPED')
        if ($text -notmatch '(?im)^[ \t]*ONERROR[ \t]+CONTINUE\b') {
            $text = "ONERROR CONTINUE`n" + $text
        }
        $effectiveKind = 'probe'
    }
    Write-Utf8NoBom $renderedMacro (($text -replace "`r`n", "`n").TrimEnd() + "`n")
    $plan.Add([pscustomobject]@{
        id     = $s.id
        file   = $s.file
        kind   = $effectiveKind
        dbnum  = [int]$s.dbnum
        mdb    = [string]$s.mdb
        macro  = $renderedMacro
        log    = $renderedLog
        marker = $doneMarker
    })
}

if ($problems.Count) {
    $problems | ForEach-Object { Write-Host "[STATIC-CHECK FAIL] $_" }
    exit 2
}
Write-Host "[STATIC-CHECK OK] 全部 $($plan.Count) 支 PML 宏审查通过（渲染目录：$OutputDir）"
if ($CheckOnly) { exit 0 }

# ── 2. 安全隔离与私有沙箱准备 ───────────────────────────────────────────────────
if (-not (Test-Path -LiteralPath $BaselineRoot -PathType Container)) {
    throw "基线 E3D 工程目录不存在：$BaselineRoot"
}
$resolvedBaseline = (Resolve-Path -LiteralPath $BaselineRoot).Path.TrimEnd('\')
New-Item -ItemType Directory -Force -Path $SandboxRoot | Out-Null
$resolvedSandbox = (Resolve-Path -LiteralPath $SandboxRoot).Path.TrimEnd('\')

if ($resolvedSandbox -ieq $resolvedBaseline -or $resolvedSandbox.StartsWith("$resolvedBaseline\", [StringComparison]::OrdinalIgnoreCase)) {
    throw "安全拦截：SandboxRoot ($resolvedSandbox) 严禁指向或位于原始基线目录 ($resolvedBaseline) 内！"
}
$agentTmpPrefix = (Join-Path $repoRoot '.agent-tmp').TrimEnd('\') + '\'
if (-not ($resolvedSandbox + '\').StartsWith($agentTmpPrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw "安全拦截：SandboxRoot ($resolvedSandbox) 必须位于 $agentTmpPrefix 下！"
}

$copyProjects = @('AvevaPlantSample', 'AvevaCatalogue', 'ZDJ', 'SCB')
$markerPath = Join-Path $resolvedSandbox '.private-copy.json'

if ($ResetSandbox -or -not (Test-Path -LiteralPath $markerPath)) {
    Write-Host "== 构建/重置隔离沙箱副本：$resolvedSandbox =="
    $tCopy = Get-Date
    foreach ($proj in $copyProjects) {
        $from = Join-Path $resolvedBaseline $proj
        $dest = Join-Path $resolvedSandbox $proj
        if (-not (Test-Path -LiteralPath $from -PathType Container)) {
            throw "基线缺少子工程：$from"
        }
        New-Item -ItemType Directory -Force -Path $dest | Out-Null
        foreach ($sub in Get-ChildItem -LiteralPath $from -Directory) {
            robocopy $sub.FullName (Join-Path $dest $sub.Name) /MIR /XJ /COPY:DAT /R:1 /W:1 /MT:8 /NFL /NDL /NP /NJH /NJS | Out-Null
            if ($LASTEXITCODE -ge 8) { throw "robocopy 失败 ($LASTEXITCODE): $($sub.FullName)" }
        }
        foreach ($bat in Get-ChildItem -LiteralPath $from -File -Filter 'evars*.bat') {
            Copy-Item -LiteralPath $bat.FullName -Destination (Join-Path $dest $bat.Name) -Force
        }
    }
    foreach ($proj in $copyProjects) {
        foreach ($bat in Get-ChildItem -LiteralPath (Join-Path $resolvedSandbox $proj) -File -Filter 'evars*.bat') {
            $t = [IO.File]::ReadAllText($bat.FullName)
            $fixed = $t.Replace('%projects_dir%\', "$resolvedSandbox\").Replace('%projects_dir%', "$resolvedSandbox\")
            Write-Utf8NoBom $bat.FullName $fixed
        }
    }
    $calls = foreach ($proj in $copyProjects) { "if exist `"$resolvedSandbox\$proj\evars$proj.bat`" call `"$resolvedSandbox\$proj\evars$proj.bat`"" }
    $custom = @('rem Auto-generated isolated custom_evars.bat for rule_check_layout_suite') + $calls
    Write-Utf8NoBom (Join-Path $resolvedSandbox 'custom_evars.bat') (($custom -join "`r`n") + "`r`n")

    $marker = [ordered]@{
        round        = 'e3d-rule-check-layout'
        root         = $resolvedSandbox
        key          = 'aps'
        project_name = 'AvevaPlantSample'
        project_code = 'APS'
        source       = $resolvedBaseline
        created_at   = (Get-Date).ToString('o')
    }
    Write-Utf8NoBom $markerPath (($marker | ConvertTo-Json) + "`n")
    Get-ChildItem -LiteralPath $resolvedSandbox -Recurse -File | Where-Object { $_.IsReadOnly } | ForEach-Object { $_.IsReadOnly = $false }
    Write-Host ("  沙箱副本就绪（耗时 {0:N1}s）" -f ((Get-Date) - $tCopy).TotalSeconds)
}

# 校验零 reparse point 与零硬链接
$reparse = Get-ChildItem -LiteralPath $resolvedSandbox -Recurse -Force -Attributes ReparsePoint -ErrorAction SilentlyContinue | Select-Object -First 1
if ($reparse) { throw "安全拦截：沙箱内发现 junction/符号链接 $($reparse.FullName)" }
foreach ($dbf in Get-ChildItem -LiteralPath (Join-Path $resolvedSandbox 'AvevaPlantSample\aps000') -File) {
    $hl = @(fsutil hardlink list $dbf.FullName 2>$null | Where-Object { $_ })
    if ($hl.Count -gt 1) { throw "安全拦截：数据库文件存在硬链接 $($dbf.FullName)" }
}

function Get-BaselineFingerprint([string]$dir) {
    $aps000 = Join-Path $dir 'AvevaPlantSample\aps000'
    $h = [ordered]@{}
    foreach ($f in Get-ChildItem -LiteralPath $aps000 -File | Sort-Object Name) {
        $h[$f.Name] = "$($f.Length)|$($f.LastWriteTimeUtc.Ticks)"
    }
    return $h
}
$baselineBefore = Get-BaselineFingerprint $resolvedBaseline

# ── 3. 工具与并发锁检查 ─────────────────────────────────────────────────────────
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repoRoot 'target' }
$l3Exe = Join-Path $targetDir 'debug\l3_suite.exe'
$fixtureExe = Join-Path $targetDir 'debug\db_session_fixture.exe'
$launcher = Join-Path $repoRoot 'scripts\e3d\run_ams_c_entrymacro.bat'
foreach ($req in @($l3Exe, $fixtureExe, $launcher, (Join-Path $InstallDir 'des.exe'))) {
    if (-not (Test-Path -LiteralPath $req -PathType Leaf)) { throw "缺少必需程序或脚本：$req" }
}

$sessionLock = Join-Path $repoRoot 'output\.e3d-session.lock'
if (Test-Path -LiteralPath $sessionLock) {
    throw "检测到会话锁 $sessionLock，请等待其他 E3D 会话结束后再运行"
}
$activeE3d = @(Get-Process -Name des,mon,adm,pdmsconsole -ErrorAction SilentlyContinue)
if ($activeE3d.Count) {
    throw "检测到正在运行的 E3D 进程：$($activeE3d.Name -join ', ')"
}

function Get-DbSesno([int]$dbnum) {
    if ($dbnum -le 0) { return $null }
    $dbPath = Join-Path $resolvedSandbox "AvevaPlantSample\aps000\aps${dbnum}_0001"
    $json = & $fixtureExe inspect --source $dbPath
    if ($LASTEXITCODE -ne 0) { throw "db_session_fixture inspect 失败：$dbPath" }
    return [int](($json -join "`n") | ConvertFrom-Json).latest_sesno
}

# ── 4. 串行执行 E3D TTY 宏 ─────────────────────────────────────────────────────
$suiteStart = Get-Date
$projectDir = Join-Path $resolvedSandbox 'AvevaPlantSample'
$stepResults = New-Object System.Collections.Generic.List[object]

New-Item -ItemType Directory -Force -Path (Split-Path -Parent $sessionLock) | Out-Null
Write-Utf8NoBom $sessionLock "who: rule_check_layout_suite`npid: $PID`nwhen: $(Get-Date -Format 'o')`nsandbox: $resolvedSandbox`n"

try {
    foreach ($p in $plan) {
        $stepOut = Join-Path $OutputDir "driver-$($p.id)"
        New-Item -ItemType Directory -Force -Path $stepOut | Out-Null
        $sesBefore = Get-DbSesno $p.dbnum

        $l3Args = @(
            '--check-driver', $p.macro,
            '--project-dir', $projectDir,
            '--e3d-project', 'APS',
            '--e3d-mdb', $p.mdb,
            '--output', $stepOut
        )
        if ($p.kind -eq 'write' -and $p.dbnum -gt 0) {
            $dbFile = Join-Path $projectDir "aps000\aps$($p.dbnum)_0001"
            $l3Args += @('--target-db-file', $dbFile, '--aios-project', 'AvevaPlantSample')
        }

        $psi = [Diagnostics.ProcessStartInfo]::new($l3Exe)
        foreach ($a in $l3Args) { $psi.ArgumentList.Add($a) }
        $psi.WorkingDirectory = $stepOut
        $psi.RedirectStandardOutput = $true
        $psi.RedirectStandardError = $true
        $psi.UseShellExecute = $false
        $psi.Environment['L3_E3D_INSTALL_DIR'] = $InstallDir
        $psi.Environment['L3_E3D_PROJECTS_DIR'] = $resolvedSandbox
        $psi.Environment['L3_E3D_PROJECT_NAME'] = 'AvevaPlantSample'
        $psi.Environment['L3_E3D_DRIVER'] = $launcher

        $tStep = Get-Date
        $proc = [Diagnostics.Process]::Start($psi)
        $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
        $stderrTask = $proc.StandardError.ReadToEndAsync()
        if (-not $proc.WaitForExit($TimeoutSecs * 1000)) {
            & taskkill.exe /PID $proc.Id /T /F 2>&1 | Out-Null
            throw "步骤 $($p.id) 超时（>${TimeoutSecs}s）"
        }
        [void][Threading.Tasks.Task]::WaitAll(@($stdoutTask, $stderrTask), 10000)
        Write-Utf8NoBom (Join-Path $stepOut 'console.stdout.log') $stdoutTask.Result
        Write-Utf8NoBom (Join-Path $stepOut 'console.stderr.log') $stderrTask.Result
        $rc = $proc.ExitCode

        # 等待残留 E3D 子进程完全退出
        for ($w = 0; $w -lt 20; $w++) {
            $rem = @(Get-Process -Name des,mon,adm,pdmsconsole -ErrorAction SilentlyContinue | Where-Object { try { $_.StartTime -ge $suiteStart } catch { $false } })
            if (-not $rem.Count) { break }
            Start-Sleep -Seconds 1
        }

        $secs = [math]::Round(((Get-Date) - $tStep).TotalSeconds, 1)
        $sesAfter = Get-DbSesno $p.dbnum

        $rawLog = if (Test-Path -LiteralPath $p.log) { Get-Content -LiteralPath $p.log -Raw -Encoding UTF8 } else { $null }
        $logText = if ($null -ne $rawLog) { [string]$rawLog } else { '' }
        $markerOk = $logText.Contains($p.marker)
        $errLines = @($logText -split "`r?`n" | Where-Object { $_ -match '^\s*\(\d+,\s*\d+\)' })

        $reasons = New-Object System.Collections.Generic.List[string]
        if ($rc -ne 0) { $reasons.Add("l3_suite exit=$rc") }
        if (-not $markerOk) { $reasons.Add("missing marker $($p.marker)") }
        if ($errLines.Count -gt 0) { $reasons.Add("E3D errors=$($errLines.Count), first=$($errLines[0].Trim())") }
        if ($p.kind -eq 'write' -and $sesAfter -ne ($sesBefore + 1)) {
            $reasons.Add("db $($p.dbnum) sesno expected $($sesBefore + 1), got $sesAfter")
        }

        # 解析 Ref / Name 对
        $refMap = [ordered]@{}
        $pendingRef = $null
        foreach ($line in ($logText -split "`r?`n")) {
            $trim = $line.Trim()
            if ($trim -match '^Ref\s+=?(\d+/\d+)$') { $pendingRef = $Matches[1]; continue }
            if ($pendingRef -and $trim -match '^Name\s+(/\S+)$') { $refMap[$Matches[1]] = $pendingRef }
            $pendingRef = $null
        }

        $verdict = if ($reasons.Count -eq 0) { 'pass' } else { 'fail' }
        $sesStr = if ($p.dbnum -gt 0) { "db$($p.dbnum):$sesBefore->$sesAfter" } else { 'read-only' }
        Write-Host ("  [{0}] {1,-22} {2,5}s  {3,-20} refs={4,3}  {5}" -f $verdict.ToUpper(), $p.id, $secs, $sesStr, $refMap.Count, ($reasons -join '; '))

        $stepResults.Add([pscustomobject][ordered]@{
            id           = $p.id
            kind         = $p.kind
            dbnum        = $p.dbnum
            verdict      = $verdict
            seconds      = $secs
            sesno_before = $sesBefore
            sesno_after  = $sesAfter
            error_count  = $errLines.Count
            ref_count    = $refMap.Count
            refs         = $refMap
            reasons      = @($reasons)
            log          = $p.log
        })

        if ($verdict -ne 'pass') {
            throw "步骤 $($p.id) 执行失败：$($reasons -join '; ')（详见日志 $($p.log)）"
        }
    }
} finally {
    Remove-Item -LiteralPath $sessionLock -Force -ErrorAction SilentlyContinue
}

# ── 5. 校验原基线工程 0 改动 ────────────────────────────────────────────────────
$baselineAfter = Get-BaselineFingerprint $resolvedBaseline
$baselineDiffs = 0
foreach ($k in $baselineBefore.Keys) {
    if ($baselineAfter[$k] -ne $baselineBefore[$k]) { $baselineDiffs++ }
}
if ($baselineDiffs -gt 0) {
    throw "严重告警：基线目录检测到 $baselineDiffs 个文件变化！"
}

# ── 6. 解析 06_readback_audit.log 产出结构化回读清单 ────────────────────────────
$auditLog = (Join-Path $OutputDir '06_readback_audit.log')
$auditItems = New-Object System.Collections.Generic.List[object]
if (Test-Path -LiteralPath $auditLog) {
    $cur = $null
    foreach ($rawLine in (Get-Content -LiteralPath $auditLog -Encoding UTF8)) {
        $line = $rawLine.Trim()
        if ($line -in @('[CATA-ITEM]', '[SITE-ROOT]', '[DESI-ITEM]')) {
            if ($cur -and $cur.refno) { $auditItems.Add([pscustomobject]$cur) }
            $cur = [ordered]@{ category = $line.Trim('[', ']'); refno = ''; name = ''; type = ''; owner = ''; wvol = $null; attrs = [ordered]@{} }
            continue
        }
        if (-not $cur) { continue }
        if ($line -match '^Ref\s+=?(\d+/\d+)$') { $cur.refno = $Matches[1]; continue }
        if ($line -match '^Name\s+(.+)$') { $cur.name = $Matches[1].Trim(); continue }
        if ($line -match '^Type\s+(\S+)$') { $cur.type = $Matches[1].Trim(); continue }
        if ($line -match '^Owner\s+(.+)$') { $cur.owner = $Matches[1].Trim(); continue }
        if ($line -match '^Wvolume\s+(.+)$') {
            $rawWvol = $Matches[1].Trim()
            if ($rawWvol -ne 'unset') {
                $nums = @([regex]::Matches($rawWvol, '-?\d+(?:\.\d+)?') | ForEach-Object { [double]$_.Value })
                if ($nums.Count -eq 6) { $cur.wvol = $nums } else { $cur.wvol = $rawWvol }
            }
            continue
        }
        if ($line -match '^(Spref|Pspec|Ispec|Flowdirection|Function|Description|Spsp|Position|Orientation|Hposition|Tposition|Xlength|Ylength|Zlength|:MDSComment|Catref|Detref|Dbnumber)\s+(.+)$') {
            $cur.attrs[$Matches[1]] = $Matches[2].Trim()
        }
    }
    if ($cur -and $cur.refno) { $auditItems.Add([pscustomobject]$cur) }
}

$totalSecs = [math]::Round(((Get-Date) - $suiteStart).TotalSeconds, 1)
$summary = [ordered]@{
    suite                  = 'rule_check_layout_suite'
    baseline_source        = $resolvedBaseline
    sandbox_root           = $resolvedSandbox
    target_dbs             = [ordered]@{ cata_dbnum = 250193; desi_dbnum = 250132 }
    dry_run                = [bool]$DryRun
    total_seconds          = $totalSecs
    baseline_files_changed = $baselineDiffs
    readback_element_count = $auditItems.Count
    steps                  = @($stepResults.ToArray())
    elements               = @($auditItems.ToArray())
}

$summaryJsonPath = Join-Path $OutputDir 'readback_summary.json'
$latestJsonPath = Join-Path (Split-Path -Parent (Split-Path -Parent $OutputDir)) 'latest_readback_summary.json'
Write-Utf8NoBom $summaryJsonPath (($summary | ConvertTo-Json -Depth 8) + "`n")
Write-Utf8NoBom $latestJsonPath (($summary | ConvertTo-Json -Depth 8) + "`n")

Write-Host "== 全套建模与回读完成：总耗时 ${totalSecs}s，新建并回读元素 $($auditItems.Count) 个，基线库改动 $baselineDiffs 处 =="
Write-Host "   回读汇总 JSON：$summaryJsonPath"
