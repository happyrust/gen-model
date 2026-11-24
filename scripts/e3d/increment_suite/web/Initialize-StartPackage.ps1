#requires -Version 7
<#
.SYNOPSIS
    定起点：把私有副本现在的样子记成「起始数据包」，以后每条用例都从这里出发，跑完用 Reset-StartPackage.ps1 就地还原回来。
    只有一份工程，不复制工程目录。一份副本只定一次；已经定过就拒绝，不覆盖。

    写下的东西都在 <副本>\.baseline\：
      start-manifest.json + start-manifest.blocks.bin   全量清单：每个文件的大小、修改时间、SHA256、每 4096 字节一块的摘要，库文件的会话号
      keep\keep.bin + keep\keep.json                     留存段：库目录里每个文件的头一段和尾一段的原字节，<代号>com 整个留（几十 MB，只留这一次）
      start.json                                        描述文件：上面几样的校验和、主要库的会话号、起点真值（rvm\truth.json）的校验和
      backend\                                          后端起点数据（见下）
    另在 <工作区>\READY-run.md 加一行，说明这份副本现在归这条轨道用。

    有 E3D 进程、有会话锁、后端的端口在监听时不动手。做的过程中拿着入口脚本用的那把会话锁，别人这时开不了 E3D。
    写完马上按起点把整份副本核一遍，核不过就把刚写的都删掉。

    副本的起点定好之后，接着留「后端起点数据」（本机配置有 web 段时；做法在 _lib\BackendStart.ps1）：
    隔离后端对着起点上的副本从头初始化 → 等三水位齐平、任务都到终态 → 取一份快照（三水位、模型树、模型记录；连取两次得一样）→
    停后端 → 把它运行目录里的数据存进 <副本>\.baseline\backend\（data\ + 清单 + 快照 + 描述文件 backend-start.json，
    描述里记着后端程序的校验和、运行配置的校验和、盯的库、副本起点的校验和）。数据库的口令不进这份数据。做完后端是停着的。
    以后每条用例开头用 Reset-StartPackage.ps1 -Start 把这份数据放回去再起后端，省掉每次从头初始化。
      -BackendOnly   副本的起点已经定过，只（重新）留后端起点数据：换了后端程序、改了运行配置之后用。要求副本就在起点；
                     后端开着会先停掉（只停这套脚本起的进程）。原来留的那份在新的一份留成之后才换掉。
      -SkipBackend   只定副本的起点，不留后端起点数据。

    退出码：0 定好了；2 现在不能动手、已经定过，或（-BackendOnly）副本不在起点；7 配置、开关或副本不对，（-BackendOnly）还没定起点；
            1 做的过程中出错（已清理）；6 副本的起点是好的，但后端起点数据没留成（之后用 -BackendOnly 重做）。

.EXAMPLE
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Initialize-StartPackage.ps1 -Copy ams -LocalConfig <本机配置>
.EXAMPLE
    pwsh -NoProfile -File scripts/e3d/increment_suite/web/Initialize-StartPackage.ps1 -Copy ams -BackendOnly -LocalConfig <本机配置>
#>
param(
    [string]$Copy = 'ams',
    [switch]$BackendOnly,
    [switch]$SkipBackend,
    [string]$LocalConfig = '',
    [string]$Repo = '',
    [string]$Note = '',
    [int[]]$BackendPorts = @()
)
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
if (-not $Repo) { $Repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..\..')).Path }
. (Join-Path $PSScriptRoot '_lib\StartPackage.ps1')
. (Join-Path $PSScriptRoot '_lib\WebStack.ps1')
. (Join-Path $PSScriptRoot '_lib\BackendStart.ps1')
if (-not $LocalConfig -and $env:INCR_SUITE_WEB_LOCAL_CONFIG) { $LocalConfig = $env:INCR_SUITE_WEB_LOCAL_CONFIG }

if ($BackendOnly -and $SkipBackend) { Write-Host '-BackendOnly 和 -SkipBackend 不能一起用。'; exit 7 }
try {
    $loaded = Read-WebLocalConfig -LocalConfig $LocalConfig -Repo $Repo
    $cfg = $loaded.cfg
    $ci = Resolve-WebCopy -Cfg $cfg -Copy $Copy
    $settings = Read-WebStackSettings -Cfg $cfg -Repo $Repo
}
catch { Write-Host "配置或副本不对：$($_.Exception.Message)"; exit 7 }
if ($BackendOnly -and -not $settings) { Write-Host '本机配置里没有 web 段，留不了后端起点数据。'; exit 7 }
if (-not $BackendPorts.Count) { $BackendPorts = if ($settings) { @($settings.api_port, $settings.db_port) } else { @(9199, 8199) } }
$fx = [string]$cfg.fixture_exe
$paths = Get-StartPaths $ci.root

function Invoke-BackendPart($pack) {
    <#
        留后端起点数据。调用方拿着会话锁，副本就在起点。返回 0 留好了 / 6 没留成（原来留的那份不动）。
        过程和结果写一份记录到 <runs_dir>\web\_reset\。
    #>
    Write-Host ''
    Write-Host '留后端起点数据（后端对着起点上的副本从头初始化，做完停着）……'
    $r = $null
    try { $r = Initialize-BackendStart -Settings $settings -Cfg $cfg -Copy $ci -Start $pack -Note $Note }
    catch { Write-Host "后端起点数据没留成：$($_.Exception.Message)"; return 6 }
    $code = 0
    $after = $null
    if (-not $r.ok) { Write-Host "后端起点数据没留成：$($r.why)"; $code = 6 }
    else {
        # 留的过程中副本应该一直在起点（锁拿着，后端对副本只读）；顺手看一眼大小和修改时间
        $after = Get-CopyState -Start $pack -Mode stat -FixtureExe $fx
        if ($after.verdict -ne 'at-start') {
            Write-Host "注意：留的过程中副本变了（$($after.verdict)），这份后端起点数据不能信。先跑 Reset-StartPackage.ps1 -Copy $Copy，再用 -BackendOnly 重留。"
            $code = 6
        }
    }
    $s = $r.saved
    if ($s) {
        Write-Host $(if ($code -eq 0) { "后端起点数据留好了：$($s.dir)" } else { "后端起点数据存下了但不能信（见上）：$($s.dir)" })
        Write-Host "  后端从头初始化：第 $($r.steps.api_s) 秒接口应答，第 $($r.steps.ready_s) 秒三水位齐平，第 $($r.steps.idle_s) 秒确认闲下来；三水位 $(Format-WebStackLevels $s.levels)"
        Write-Host "  快照：$($s.snapshot.roots) 个根，树节点 $($s.snapshot.nodes) 个，模型记录 $($s.snapshot.records) 条"
        Write-Host ("  数据 {0} 个文件 {1:N1} MB（{2}）；.baseline\backend 目录共 {3} 个文件 {4:N1} MB" -f $s.files, ($s.bytes / 1MB),
            ((@($s.top | ForEach-Object { '{0} {1:N1} MB' -f $_.name, ($_.bytes / 1MB) })) -join '，'), $s.dir_files, ($s.dir_bytes / 1MB))
        Write-Host "  用时 $($r.steps.total_s) 秒（其中存盘 $($r.steps.save_s) 秒）。后端现在停着；每条用例开头用 Reset-StartPackage.ps1 -Copy $Copy -Start。"
    }
    $recordDir = Join-Path ([string]$cfg.runs_dir) 'web\_reset'
    New-Item -ItemType Directory -Force -Path $recordDir | Out-Null
    $recordFile = Join-Path $recordDir ('{0:yyyyMMdd-HHmmss-fff}-backend-start.json' -f (Get-Date))
    $doc = [ordered]@{
        what = 'backend-start'; copy = $Copy; root = $ci.root; ok = ($code -eq 0); why = $r.why; exit = $code
        steps = $r.steps; preflight = $r.preflight; init = $r.init
        saved = $(if ($s) { [ordered]@{ dir = $s.dir; files = $s.files; bytes = $s.bytes; top = $s.top; dir_files = $s.dir_files; dir_bytes = $s.dir_bytes; levels = $s.levels; snapshot = $s.snapshot } } else { $null })
        copy_after = $(if ($after) { $after.verdict } else { $null })
    }
    [IO.File]::WriteAllText($recordFile, (($doc | ConvertTo-Json -Depth 8) + "`n"), [Text.UTF8Encoding]::new($false))
    Write-Host "记录：$recordFile"
    return $code
}

if ($BackendOnly) {
    # ── 只（重新）留后端起点数据：副本的起点已经定过，而且副本现在就在起点 ──
    try { $pack = Read-StartPackage -CopyRoot $ci.root -VerifyPack }
    catch { Write-Host "副本的起点不能用：$($_.Exception.Message)"; exit 7 }
    $why = Get-StartBlockers -Repo $Repo
    if ($why.Count) { Write-Host "现在不能动手：$($why -join '；')"; exit 2 }
    $lock = $null
    try { $lock = Enter-SessionLock -Repo $Repo -Round ([string]$cfg.round) -What "留后端起点数据（私有副本 $Copy）" }
    catch { Write-Host "现在不能动手：$($_.Exception.Message)"; exit 2 }
    $code = 0
    try {
        if (@(Get-Process -Name $script:WebE3dProcessNames -ErrorAction SilentlyContinue).Count) { Write-Host '拿到锁的时候有 E3D 进程起来了，不动手。'; $code = 2 }
        else {
            Write-Host "副本 $Copy = $($ci.root)；起点定于 $($pack.descriptor.taken)"
            Write-Host '先核对副本就在起点……'
            $state = Get-CopyState -Start $pack -Mode full -FixtureExe $fx
            if ($state.verdict -ne 'at-start') {
                Write-Host "副本不在起点（$($state.verdict)：变了 $($state.changed.Count) 个，多了 $($state.added.Count) 个，少了 $($state.missing.Count) 个），后端起点数据得对着起点留。先跑 Reset-StartPackage.ps1 -Copy $Copy。"
                $code = 2
            }
            else {
                Write-Host "  $($state.files_hashed) 个文件逐个重算过，都等于清单，用时 $($state.seconds) 秒"
                $code = [int](@(Invoke-BackendPart $pack) | Select-Object -Last 1)
            }
        }
    }
    catch { Write-Host "出错：$($_.Exception.Message)"; $code = 6 }
    finally { Exit-SessionLock $lock }
    exit $code
}

foreach ($p in $paths.descriptor, $paths.manifest, $paths.blocks, $paths.keep_index, $paths.keep_pack) {
    if (Test-Path -LiteralPath $p) { Write-Host "这份副本已经定过起点（$p 在），不覆盖。要核对现状用 Reset-StartPackage.ps1 -CheckOnly。"; exit 2 }
}
$why = Get-StartBlockers -Repo $Repo -BackendPorts $BackendPorts
if ($why.Count) { Write-Host "现在不能定起点：$($why -join '；')"; exit 2 }

$lock = $null
$code = 0
$made = [Collections.Generic.List[string]]::new()
try {
    $lock = Enter-SessionLock -Repo $Repo -Round ([string]$cfg.round) -What "定起点（私有副本 $Copy）"
    Write-Host "副本 $Copy = $($ci.root)（工程 $($ci.project_name)）"
    Write-Host '做全量清单……'
    $made.Add($paths.manifest); $made.Add($paths.blocks)
    $m = New-CopyManifest -Root $ci.root -OutFile $paths.manifest -FixtureExe $fx -Note $(if ($Note) { $Note } else { '起点' })
    if ($m.unstable.Count) { throw "做清单的过程中有 $($m.unstable.Count) 个文件变了长度（有人在写副本）：$($m.unstable -join '、')" }
    Write-Host "  $($m.files) 个文件，$($m.bytes) 字节，库文件 $($m.db_files) 个，用时 $($m.seconds) 秒"
    $manifest = Read-CopyManifest $paths.manifest

    Write-Host '留下留存段……'
    $made.Add($paths.keep_pack); $made.Add($paths.keep_index)
    $keep = New-StartKeep -Manifest $manifest -OutDir $paths.keep_dir
    Write-Host "  $($keep.files) 个文件（整个留 $($keep.files_whole) 个，留头尾 $($keep.files_head_tail) 个），留存包 $($keep.pack_bytes) 字节，用时 $($keep.seconds) 秒"

    $ses = [ordered]@{}
    foreach ($k in $ci.db_files.Keys) { $ses[$k] = (Get-DbSessionInfo $fx $ci.db_files[$k]).latest }
    $truthSha = if (Test-Path -LiteralPath $paths.truth) { Get-FileSha256 $paths.truth } else { $null }
    $desc = [ordered]@{
        kind              = 'start-package'
        copy              = $Copy
        root              = $ci.root
        project           = $ci.project_name
        taken             = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss')
        note              = $Note
        manifest_file     = 'start-manifest.json'
        manifest_sha256   = $m.sha256
        files             = $m.files
        bytes             = $m.bytes
        db_files          = $m.db_files
        keep_index_file   = 'keep\keep.json'
        keep_index_sha256 = $keep.index_sha256
        keep_pack_file    = 'keep\keep.bin'
        keep_pack_bytes   = $keep.pack_bytes
        keep_pack_sha256  = $keep.pack_sha256
        keep_files        = $keep.files
        keep_files_whole  = $keep.files_whole
        keep_head_bytes   = $script:WebKeepHeadBytes
        keep_tail_bytes   = $script:WebKeepTailBytes
        sesno             = $ses
        truth_file        = 'rvm\truth.json'
        truth_sha256      = $truthSha
        how_to_check      = 'scripts/e3d/increment_suite/web/Reset-StartPackage.ps1 -Copy <副本> -CheckOnly'
        how_to_reset      = 'scripts/e3d/increment_suite/web/Reset-StartPackage.ps1 -Copy <副本>'
    }
    $made.Add($paths.descriptor)
    [IO.File]::WriteAllText($paths.descriptor, (($desc | ConvertTo-Json -Depth 5) + "`n"), [Text.UTF8Encoding]::new($false))

    Write-Host '按起点核一遍……'
    $start = Read-StartPackage -CopyRoot $ci.root -VerifyPack
    $state = Get-CopyState -Start $start -Mode full -FixtureExe $fx
    if ($state.verdict -ne 'at-start') { throw "刚定的起点核不过（$($state.verdict)：变了 $($state.changed.Count) 个，多了 $($state.added.Count) 个，少了 $($state.missing.Count) 个）——做的过程中有人动了副本" }
    Write-Host "  $($state.files_hashed) 个文件逐个重算过，都等于清单，用时 $($state.seconds) 秒"

    # 在工作区的 READY-run.md 加一行（只加一次）
    $ready = Join-Path ([string]$cfg.workspace) 'READY-run.md'
    $mark = "project\$Copy 的起点"
    if (Test-Path -LiteralPath $ready) {
        $text = [IO.File]::ReadAllText($ready)
        if (-not $text.Contains($mark)) {
            $line = "- $(Get-Date -Format 'yyyy-MM-dd HH:mm')：${mark}已定（「增量更新测试 · PML 触发 + plant3d-web 验收」这条轨道在用，入口的 -Who 是 WEB）。" +
                "起点记在 project\$Copy\.baseline\start.json；跑完用 gen-model 的 scripts/e3d/increment_suite/web/Reset-StartPackage.ps1 -Copy $Copy 就地还原。别的轨道要写这份副本，先在这里写一句。"
            $sep = if ($text.EndsWith("`n")) { "`n" } else { "`n`n" }
            [IO.File]::AppendAllText($ready, $sep + $line + "`n", [Text.UTF8Encoding]::new($false))
            Write-Host "已在 $ready 加了一行"
        }
    }
    else { Write-Host "没有 $ready，没加那一行" }

    Write-Host ''
    Write-Host "起点定好了：$($paths.descriptor)"
    Write-Host "  会话号：$(@($ses.GetEnumerator() | ForEach-Object { '库 ' + $_.Key + ' = ' + $_.Value }) -join '，')"
    Write-Host "  E3D 真值：$(if ($truthSha) { $paths.truth } else { '没有（rvm\truth.json 不在）' })"
    Write-Host "  .baseline 目录 $([math]::Round(((Get-ChildItem -LiteralPath $paths.dir -Recurse -File | Measure-Object Length -Sum).Sum / 1MB), 1)) MB"
}
catch {
    Write-Host "没有定成：$($_.Exception.Message)"
    foreach ($p in $made) { if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Force } }
    foreach ($p in ($paths.manifest + '.tmp'), ($paths.blocks + '.tmp')) { if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Force } }
    if ((Test-Path -LiteralPath $paths.keep_dir) -and -not @(Get-ChildItem -LiteralPath $paths.keep_dir -Force).Count) { Remove-Item -LiteralPath $paths.keep_dir -Force }
    Write-Host '刚写的起点文件已删掉，副本本身没有动过。'
    $code = 1
}
finally {
    # 定成了而且接着要留后端起点数据：锁先不放，留完再放；其余情况这里就放
    if (-not ($code -eq 0 -and $settings -and -not $SkipBackend)) { Exit-SessionLock $lock; $lock = $null }
}
if ($lock) {
    # 副本的起点定好了，接着留后端起点数据（这一段不成不动刚定的起点）
    try { $code = [int](@(Invoke-BackendPart $start) | Select-Object -Last 1) }
    catch { Write-Host "后端起点数据没留成：$($_.Exception.Message)"; $code = 6 }
    finally { Exit-SessionLock $lock }
    if ($code) { Write-Host "副本的起点已经定好，不受影响。后端起点数据之后单独重做：Initialize-StartPackage.ps1 -Copy $Copy -BackendOnly" }
}
elseif ($code -eq 0 -and -not $SkipBackend) { Write-Host '本机配置里没有 web 段，不留后端起点数据。' }
exit $code
