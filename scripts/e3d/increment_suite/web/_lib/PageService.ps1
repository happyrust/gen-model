#requires -Version 7
<#
.SYNOPSIS
    这条轨道自己的页面服务的公共函数（只供 web/ 下的脚本点源引用，自己不做任何事）：读本机配置的 web.page 段、核对、看现状、起、停。
    要先点源 WebStack.ps1（用它的 Get-WebDenyList、Get-WebStackListeners）。

    页面服务 = 页面代码所在的工作树里的 e2e/increment-pml/serve.mjs：只听本机回环，接口只转到隔离后端（它自己在开听之前核对转发目标）。
    这里只管把它起起来、停掉，并且分清「端口上听着的是不是这套脚本起的那一个」：
      起的时候记两样东西——进程号文件（serve.mjs 开听之后自己写）和一份登记（端口、转到哪台后端、哪棵工作树、缓存目录）。
      端口上已经有进程在听时，只有「听着的就是进程号文件里那个、命令行确是 serve.mjs、登记和现在的设置一样」才接着用；
      其余情况一律不动、报出来（可能是别人的服务，也可能是指着另一台后端的旧服务：拿来跑用例，看到的就不是这台后端的数据）。
      停的时候只停进程号文件里记的、命令行确是 serve.mjs 的那个进程。
      起到一半不成（等不到监听、听着的对不上进程号文件、听的不只是本机回环、登记写不下来）时，把刚起的那一串进程按启动时拿到的进程句柄整串停掉，
      不留半截的服务（留着的话，下次来起会因为「端口有进程在听但没有登记」而不动，得由人先去停）。
    只看系统的监听表和进程表，不向任何端口发请求。

    临时文件：起服务时把 TEMP / TMP 指到记录目录下的 _tmp（不往系统盘写）。
#>

$script:WebPageServiceSchema = 'increment-web-page-service/1'
$script:WebPageServiceCommandPattern = 'increment-pml[\\/]serve\.mjs'
# 拷日志片段给人看时过滤掉的行（名字像账号口令的都不打印）
$script:WebPageLogMaskPattern = '(?i)passw|secret|token|login|user'

function Read-WebPageSettings {
    # 本机配置的 web.page 段。没有这一段回 $null（调用方决定报错还是跳过）；有但不全就抛错。-Settings 是 Read-WebStackSettings 的结果。
    param([Parameter(Mandatory)]$Cfg, [Parameter(Mandatory)]$Settings)
    $web = $Cfg.PSObject.Properties['web']
    if (-not $web -or -not $web.Value) { return $null }
    $prop = $web.Value.PSObject.Properties['page']
    if (-not $prop -or -not $prop.Value) { return $null }
    $page = $prop.Value
    foreach ($need in 'tree', 'port', 'vite_cache') {
        if (-not $page.PSObject.Properties[$need] -or $null -eq $page.$need -or "$($page.$need)" -eq '') { throw "本机配置的 web.page 段缺 $need" }
    }
    $optional = { param([string]$name, [string]$fallback) if ($page.PSObject.Properties[$name] -and $page.$name) { [string]$page.$name } else { $fallback } }
    $tree = ([string]$page.tree).TrimEnd('\')
    $recordDir = (& $optional 'record_dir' (Join-Path ([string]$Cfg.runs_dir) 'web\_page-service')).TrimEnd('\')
    $port = [int]$page.port
    return [pscustomobject]@{
        tree            = $tree
        serve_script    = (Join-Path $tree 'e2e\increment-pml\serve.mjs')
        run_script      = (Join-Path $tree 'e2e\increment-pml\run.mjs')
        port            = $port
        origin          = "http://127.0.0.1:$port"
        backend         = "http://127.0.0.1:$($Settings.api_port)"
        vite_cache      = ([string]$page.vite_cache).TrimEnd('\')
        record_dir      = $recordDir
        temp_dir        = (Join-Path $recordDir '_tmp')
        pid_file        = (Join-Path $recordDir 'page-service.pid')
        state_file      = (Join-Path $recordDir 'page-service.json')
        browser_channel = (& $optional 'browser_channel' 'chrome')
    }
}

function Test-WebPageSettings {
    # 起页面服务之前的核对（只看不起）。回问题清单，每条 { code； text }；空清单 = 可以起。
    param([Parameter(Mandatory)]$Page, [Parameter(Mandatory)]$Settings)
    $problems = [Collections.Generic.List[object]]::new()
    $add = { param([string]$code, [string]$text) $problems.Add([pscustomobject]@{ code = $code; text = $text }) }
    $deny = Get-WebDenyList
    if (@($deny.LivePorts) -contains $Page.port) { & $add 'live-port' "页面服务的端口 $($Page.port) 是别的工作线正在用的服务端口" }
    if ($Page.port -in @($Settings.api_port, $Settings.db_port)) { & $add 'port-clash' "页面服务的端口 $($Page.port) 和隔离后端的端口撞了" }
    foreach ($file in $Page.serve_script, $Page.run_script) {
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { & $add 'no-page-code' "页面代码的工作树里没有 $file" }
    }
    # 系统盘留给系统：记录、缓存、临时文件都不往那里写（页面代码的工作树也不该在那里：Vite 会往树里写东西）
    $systemDrive = [IO.Path]::GetPathRoot($env:SystemRoot)
    foreach ($item in @(@('tree', $Page.tree), @('vite_cache', $Page.vite_cache), @('record_dir', $Page.record_dir))) {
        $root = try { [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($item[1])) } catch { '' }
        if (-not $root) { & $add 'path-bad' "web.page 的 $($item[0]) 不是一个完整的路径" }
        elseif ($root -ieq $systemDrive) { & $add 'system-drive' "web.page 的 $($item[0]) 在系统盘上（$systemDrive）" }
    }
    if (-not (Get-Command node -CommandType Application -ErrorAction SilentlyContinue)) { & $add 'no-node' '找不到 node（页面服务和页面那一侧的 runner 都要它）' }
    return $problems.ToArray()
}

function Get-WebPageAddresses([Parameter(Mandatory)][int]$Port) {
    # 这个端口在哪些地址上监听（系统的监听表；没有就什么都不输出），调用方用 @(...) 收。
    [Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners() |
        Where-Object { $_.Port -eq $Port } | ForEach-Object { $_.Address.ToString() } | Sort-Object -Unique
}

function Get-WebPageState {
    <#
        页面服务的现状（只看）：
          listening   端口上有没有进程在听；addresses 在哪些地址上；owners 是哪些进程
          process_id  进程号文件里记的、还活着、命令行确是 serve.mjs 的进程（没有就是 0）
          ours        端口上听着的就是它
          same        登记的设置（端口、后端、工作树、缓存目录）和现在的一样；differs 列出不一样的几项
    #>
    param([Parameter(Mandatory)]$Page)
    $addresses = @(Get-WebPageAddresses $Page.port)
    $owners = @(Get-WebStackListeners $Page.port)
    $processId = 0
    if (Test-Path -LiteralPath $Page.pid_file -PathType Leaf) {
        $text = ([IO.File]::ReadAllText($Page.pid_file)).Trim()
        if ($text -match '^[0-9]+$') {
            $proc = Get-CimInstance Win32_Process -Filter "ProcessId=$text" -ErrorAction SilentlyContinue
            if ($proc -and [string]$proc.CommandLine -match $script:WebPageServiceCommandPattern) { $processId = [int]$text }
        }
    }
    $state = $null
    if (Test-Path -LiteralPath $Page.state_file -PathType Leaf) {
        try { $state = Get-Content -LiteralPath $Page.state_file -Raw -Encoding UTF8 | ConvertFrom-Json } catch { $state = $null }
    }
    $differs = [Collections.Generic.List[string]]::new()
    if (-not $state) { $differs.Add('没有登记') }
    else {
        if ([int]$state.process_id -ne $processId) { $differs.Add('进程号') }
        if ([int]$state.port -ne $Page.port) { $differs.Add('端口') }
        if ([string]$state.backend -cne $Page.backend) { $differs.Add('转到哪台后端') }
        if ([string]$state.tree -ine $Page.tree) { $differs.Add('页面代码的工作树') }
        if ([string]$state.vite_cache -ine $Page.vite_cache) { $differs.Add('缓存目录') }
    }
    return [pscustomobject]@{
        port = $Page.port; listening = [bool]$addresses.Count; addresses = $addresses; owners = $owners
        process_id = $processId; ours = [bool]($processId -and $owners -contains $processId)
        same = (-not $differs.Count); differs = $differs.ToArray(); state = $state
    }
}

function Format-WebPageState($State) {
    # 现状的一句话说法（打印、写记录都用它）
    $port = if ($State.listening) { "监听 $($State.addresses -join ', ')（进程 $($State.owners -join ', ')）" } else { '没有监听' }
    $mine = if (-not $State.process_id) { '登记的页面服务不在' }
    elseif (-not $State.ours) { "登记的页面服务（进程 $($State.process_id)）活着，但端口上听着的不是它" }
    elseif (-not $State.state) { "听着的是进程号文件里记的页面服务（进程 $($State.process_id)），但没有留登记（不是这套脚本起的，或者登记丢了）：说不准它转到哪台后端、用的哪棵工作树" }
    elseif (-not $State.same) { "听着的是登记的页面服务（进程 $($State.process_id)），但登记和现在的设置不一样：$($State.differs -join '、')" }
    else { "听着的就是登记的页面服务（进程 $($State.process_id)），设置一样" }
    return "端口 $($State.port)：$port；$mine"
}

function Wait-WebPageListening([Parameter(Mandatory)][int]$Port, [Parameter(Mandatory)][bool]$Want, [int]$Seconds = 30) {
    $deadline = (Get-Date).AddSeconds($Seconds)
    do {
        if ((@(Get-WebPageAddresses $Port).Count -gt 0) -eq $Want) { return $true }
        Start-Sleep -Milliseconds 500
    } while ((Get-Date) -lt $deadline)
    return ((@(Get-WebPageAddresses $Port).Count -gt 0) -eq $Want)
}

function Get-WebPageLogHead([string[]]$Files, [int]$Lines = 20) {
    # 服务输出的开头几行（过滤掉名字像账号口令的行），起不来的时候给人看原因
    foreach ($file in $Files) {
        if ($file -and (Test-Path -LiteralPath $file -PathType Leaf)) {
            Get-Content -LiteralPath $file -Encoding UTF8 | Where-Object { $_ -and $_ -notmatch $script:WebPageLogMaskPattern } | Select-Object -First $Lines
        }
    }
}

function Stop-WebPageSpawned {
    <#
        起到一半不成时的收拾：把刚起的那一串进程（cmd、它下面的 node、node 再起的子进程）按启动时拿到的进程句柄整串停掉。
        只动这一串：不靠端口、不靠进程号文件去找进程，端口上要是别人的进程在听，碰不到它。回一句话，接在报错后面。
    #>
    param([Parameter(Mandatory)]$Page, [Parameter(Mandatory)]$Process, [int]$WaitSecs = 10)
    $held = [bool]@(Get-WebPageAddresses $Page.port).Count
    $gone = $false; $problem = ''
    try {
        $Process.Kill($true)
        $gone = $Process.WaitForExit($WaitSecs * 1000)
    }
    catch { $problem = $_.Exception.Message }
    $text = if ($problem) { "刚起的进程没停成（$problem）" } elseif (-not $gone) { "刚起的进程等了 $WaitSecs 秒还没退出" } else { '刚起的进程已停掉' }
    if ($held) {
        # 端口要是这一串在听，停掉之后稍等就放出来；一直不放，就是别的进程在听
        $released = Wait-WebPageListening -Port $Page.port -Want $false -Seconds 5
        $text += $(if ($released) { "，端口 $($Page.port) 已放出" } elseif ($gone) { "；端口 $($Page.port) 上还在听的是别的进程（$(@(Get-WebStackListeners $Page.port) -join ', ')），没动它" } else { "，端口 $($Page.port) 还在监听" })
    }
    # 进程号文件是那个服务自己写的：它记的进程不在了就清掉，不留一份指着空处的记录
    if ((Test-Path -LiteralPath $Page.pid_file -PathType Leaf) -and -not (Get-WebPageState $Page).process_id) {
        Remove-Item -LiteralPath $Page.pid_file -Force -ErrorAction SilentlyContinue
    }
    return $text
}

function Start-WebPage {
    <#
        让页面服务在端口上听着：已经是这套脚本起的、设置也一样，就接着用；端口空着就起一个；其余情况不动。
        起 = 脱钩启动（不接管道，输出重定向到记录目录里的文件），等到端口在系统监听表里出现、进程号文件写出来，再核对只听在本机回环上。
        起到一半不成，先把刚起的那一串进程停掉再回（started 仍是 true：起过，只是没留下；text 里写明停没停掉）。
        回 { ok； started； reused； process_id； text； out_log； err_log； log_head }。
    #>
    param([Parameter(Mandatory)]$Page, [int]$WaitSecs = 90)
    $result = [ordered]@{ ok = $false; started = $false; reused = $false; process_id = 0; text = ''; out_log = ''; err_log = ''; log_head = @() }
    $before = Get-WebPageState $Page
    if ($before.listening) {
        if ($before.ours -and $before.same) {
            if (@($before.addresses | Where-Object { $_ -ne '127.0.0.1' }).Count) { $result.text = "页面服务的监听地址不只是本机回环（$($before.addresses -join ', ')），不用"; return [pscustomobject]$result }
            $result.ok = $true; $result.reused = $true; $result.process_id = $before.process_id
            $result.text = "页面服务已经在：$(Format-WebPageState $before)"
            return [pscustomobject]$result
        }
        $result.text = "不动——$(Format-WebPageState $before)"
        return [pscustomobject]$result
    }
    if ($before.process_id) {
        # 进程活着而端口没在听：可能正在起，也可能卡住了。再起一个只会抢端口，所以不动，由人先停掉它
        $result.text = "不动——登记的页面服务（进程 $($before.process_id)）活着，但端口 $($Page.port) 没有监听；先停掉它再起"
        return [pscustomobject]$result
    }
    New-Item -ItemType Directory -Force -Path $Page.record_dir, $Page.temp_dir, $Page.vite_cache | Out-Null
    foreach ($stale in $Page.pid_file, $Page.state_file) { if (Test-Path -LiteralPath $stale) { Remove-Item -LiteralPath $stale -Force } }
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $outLog = Join-Path $Page.record_dir "serve-$stamp.out.log"
    $errLog = Join-Path $Page.record_dir "serve-$stamp.err.log"
    $result.out_log = $outLog; $result.err_log = $errLog
    # cmd /c 后面这一串不以引号开头，所以里面给路径加的引号原样留着（路径里有空格也不会断开）
    $line = 'node e2e/increment-pml/serve.mjs --backend {0} --cache-dir "{1}" --port {2} --pid-file "{3}" > "{4}" 2> "{5}"' -f `
        $Page.backend, $Page.vite_cache, $Page.port, $Page.pid_file, $outLog, $errLog
    $keep = @{ TEMP = $env:TEMP; TMP = $env:TMP }
    try {
        $env:TEMP = $Page.temp_dir; $env:TMP = $Page.temp_dir
        $p = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\cmd.exe') -ArgumentList @('/c', "chcp 65001 >nul & $line") `
            -WorkingDirectory $Page.tree -WindowStyle Hidden -PassThru
        $null = $p.Handle
    }
    finally { $env:TEMP = $keep.TEMP; $env:TMP = $keep.TMP }
    $result.started = $true
    $up = Wait-WebPageListening -Port $Page.port -Want $true -Seconds $WaitSecs
    # 进程号文件是开听之后才写的，稍等一下
    $after = Get-WebPageState $Page
    for ($i = 0; $up -and -not $after.process_id -and $i -lt 20; $i++) { Start-Sleep -Milliseconds 500; $after = Get-WebPageState $Page }
    $result.log_head = @(Get-WebPageLogHead @($outLog, $errLog))
    # 下面几种不成，都先把刚起的那一串进程停掉再回（不留半截的服务）
    if (-not $up) { $result.text = "页面服务没起来：等了 $WaitSecs 秒，端口 $($Page.port) 还没有监听；输出在 $outLog；$(Stop-WebPageSpawned -Page $Page -Process $p)"; return [pscustomobject]$result }
    if (-not $after.ours) { $result.text = "端口 $($Page.port) 有进程在听了，但不是刚起的页面服务（进程号文件对不上）：$(Format-WebPageState $after)；$(Stop-WebPageSpawned -Page $Page -Process $p)"; return [pscustomobject]$result }
    if (@($after.addresses | Where-Object { $_ -ne '127.0.0.1' }).Count) {
        $result.text = "页面服务的监听地址不只是本机回环（$($after.addresses -join ', ')），不用；$(Stop-WebPageSpawned -Page $Page -Process $p)"
        return [pscustomobject]$result
    }
    $state = [ordered]@{
        schema = $script:WebPageServiceSchema; started = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss'); process_id = $after.process_id
        port = $Page.port; backend = $Page.backend; tree = $Page.tree; vite_cache = $Page.vite_cache; out_log = $outLog; err_log = $errLog
    }
    try { [IO.File]::WriteAllText($Page.state_file, (($state | ConvertTo-Json -Depth 4) + "`n"), [Text.UTF8Encoding]::new($false)) }
    catch {
        $result.text = "页面服务起来了，但登记写不下来：$($_.Exception.Message)；$(Stop-WebPageSpawned -Page $Page -Process $p)"
        return [pscustomobject]$result
    }
    $result.ok = $true; $result.process_id = $after.process_id
    $result.text = "页面服务起来了：端口 $($Page.port) 监听 $($after.addresses -join ', ')（进程 $($after.process_id)），接口转到 $($Page.backend)；输出在 $outLog"
    return [pscustomobject]$result
}

function Stop-WebPage {
    # 停页面服务：只停进程号文件里记的、命令行确是 serve.mjs 的那个进程。端口上听着的是别的进程就不动。回 { ok； stopped； text }。
    param([Parameter(Mandatory)]$Page, [int]$WaitSecs = 20)
    $before = Get-WebPageState $Page
    if (-not $before.process_id) {
        return [pscustomobject]@{ ok = $true; stopped = $false; text = "登记的页面服务不在；端口 $($Page.port)：$(if ($before.listening) { '有别的进程在听，不动' } else { '没有监听' })" }
    }
    Stop-Process -Id $before.process_id -Force -ErrorAction SilentlyContinue
    $released = if ($before.ours) { Wait-WebPageListening -Port $Page.port -Want $false -Seconds $WaitSecs } else { $true }
    # 杀进程不是立刻生效的，等它真的退出（最多 5 秒）再下结论
    $gone = $false
    for ($i = 0; $i -lt 20 -and -not $gone; $i++) {
        $gone = -not (Get-Process -Id $before.process_id -ErrorAction SilentlyContinue)
        if (-not $gone) { Start-Sleep -Milliseconds 250 }
    }
    if ($gone) { foreach ($stale in $Page.pid_file, $Page.state_file) { if (Test-Path -LiteralPath $stale) { Remove-Item -LiteralPath $stale -Force } } }
    return [pscustomobject]@{
        ok = [bool]($gone -and $released); stopped = [bool]$gone
        text = "停了进程 $($before.process_id)：$(if ($gone) { '已退出' } else { '还没退出' })；端口 $($Page.port)：$(if (-not $before.ours) { '本来就不是它在听' } elseif ($released) { '已放出' } else { '还在监听' })"
    }
}
