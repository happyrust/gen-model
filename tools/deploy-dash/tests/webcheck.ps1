# 网页面板接口检查：页面、令牌、单服务启停（短轮询状态收敛）、CORS、老推程序接口 403、多站点（规范 042）、服务守护（规范 045）。
# 对着一个 mock 代理跑：deploy-dash-agent.exe --root <Root> --listen 127.0.0.1:<Port> --mock
# mock 根先用 mock-root.ps1 备好，不带 -UpgradeKey：「没开升级时推程序接口 403」那项要升级关着。
# 多站点那几条每跑一次新建一个站点（名字和工程代号带着时刻，端口用代理建议的），对着同一个代理能反复跑；
# 建出来的站点留在 mock 根的 sites\ 里，下次 mock-root.ps1 清掉。
param(
    [int]$Port = 18691,
    [string]$Root = (Join-Path $PSScriptRoot '..\target\test-run\mock'),
    [string]$Service = 'rs_server'
)
$ErrorActionPreference = 'Stop'
$base = "http://127.0.0.1:$Port"
$tokFile = Join-Path $Root 'run\gui\agent.token'
if (-not (Test-Path -LiteralPath $tokFile)) {
    Write-Output "FAIL 前置检查：找不到令牌文件 $tokFile（请先启动代理或运行 mock-root.ps1）"
    exit 1
}
$tok = (Get-Content -Raw -LiteralPath $tokFile).Trim()

function Call([string]$m, [string]$p, [string]$b = '', [hashtable]$extra = @{}, [switch]$NoToken) {
    $h = @{ 'X-Client' = 'deploy-dash-tests\webcheck' }
    if (-not $NoToken) { $h['Authorization'] = "Bearer $tok" }
    foreach ($k in $extra.Keys) { $h[$k] = $extra[$k] }
    $a = @{ Method = $m; Uri = "$base$p"; Headers = $h; UseBasicParsing = $true; TimeoutSec = 15; SkipHttpErrorCheck = $true }
    if ($b) { $a['Body'] = [Text.Encoding]::UTF8.GetBytes($b); $a['ContentType'] = 'application/json; charset=utf-8' }
    $r = Invoke-WebRequest @a
    $hdr = @{}
    foreach ($k in $r.Headers.Keys) { $hdr[$k] = ($r.Headers[$k] -join ', ') }
    [pscustomobject]@{ s = [int]$r.StatusCode; c = [string]$r.Content; h = $hdr }
}

# $prefix 是 /v1，或者带站点的 /v1/sites/<名字>（下面两个函数同）
function WaitJob([int]$id, [int]$secs = 25, [string]$prefix = '/v1') {
    $deadline = (Get-Date).AddSeconds($secs)
    $j = $null
    do {
        $j = (Call GET "$prefix/jobs/$id").c | ConvertFrom-Json
        if ($j.state -notin @('queued', 'running')) { return $j }
        Start-Sleep -Milliseconds 200
    } while ((Get-Date) -lt $deadline)
    return $j
}

function GetSvcStateMap([string]$prefix = '/v1') {
    $s = (Call GET "$prefix/status?summary=1").c | ConvertFrom-Json
    $m = [ordered]@{}
    foreach ($x in $s.services) { $m[[string]$x.name] = [string]$x.state }
    $m
}

function FormatStates($m) {
    ($m.GetEnumerator() | ForEach-Object { '{0}={1}' -f $_.Key, $_.Value }) -join ' '
}

function SvcStates {
    FormatStates (GetSvcStateMap)
}

function WaitState([string]$svc, [string]$want, [int]$secs = 10, [string]$prefix = '/v1') {
    $deadline = (Get-Date).AddSeconds($secs)
    $st = $null
    do {
        $st = GetSvcStateMap $prefix
        if ($st[$svc] -eq $want) { return [pscustomobject]@{ ok = $true; states = $st } }
        Start-Sleep -Milliseconds 200
    } while ((Get-Date) -lt $deadline)
    [pscustomobject]@{ ok = $false; states = $st }
}

$ok = $true
function Check([string]$what, [bool]$cond, [string]$detail = '') {
    $mark = if ($cond) { 'OK  ' } else { $script:ok = $false; 'FAIL' }
    Write-Output ("{0} {1}{2}" -f $mark, $what, $(if ($detail) { "  ($detail)" } else { '' }))
}

$page = Call GET '/' -NoToken
$title = ([regex]'<title>([^<]*)</title>').Match($page.c).Groups[1].Value
Check '网页面板打开（GET / 不要令牌）' ($page.s -eq 200 -and $page.c.Length -gt 10000) "HTTP $($page.s), $($page.c.Length) 字符, title=$title"

$ping = Call GET '/v1/ping' -NoToken
Check 'ping 不要令牌' ($ping.s -eq 200) "HTTP $($ping.s)"

$info = Call GET '/v1/info'
$infoJ = try { $info.c | ConvertFrom-Json } catch { $null }
Check '前置检查：mock 代理可达且带令牌正常' ($info.s -eq 200 -and $null -ne $infoJ -and [bool]$infoJ.mock) "HTTP $($info.s), mock=$($infoJ.mock), backend=$($infoJ.backend)"

$inv = Call GET '/v1/upgrade/inventory'
$invJ = try { $inv.c | ConvertFrom-Json } catch { $null }
Check '前置检查：没有升级密钥（key_id 为空）' ($inv.s -eq 200 -and $null -ne $invJ -and -not [string]$invJ.key_id) "HTTP $($inv.s), key_id=$($invJ.key_id)（若不为空请先执行不带 -UpgradeKey 的 mock-root.ps1）"
Check '前置检查：enabled 与 managed 一致（免密钥是缺省）' ($null -ne $invJ -and [bool]$invJ.enabled -eq [bool]$invJ.managed) "enabled=$($invJ.enabled), managed=$($invJ.managed)"

$st = Call GET '/v1/status?summary=1'
$stMap = GetSvcStateMap
Check '前置检查：列状态且目标服务存在' ($st.s -eq 200 -and $stMap.Contains($Service)) "HTTP $($st.s): $(FormatStates $stMap)"

# 若目标服务前置已在运行，说明并将之转为可测起点（先停再起、再停）；若本来停着就直接启动验证
$initialState = $stMap[$Service]
Write-Output ("INFO 前置状态：{0}={1}" -f $Service, $initialState)
if ($initialState -eq 'ok') {
    $rPre = Call POST '/v1/jobs' ('{"kind":"stop","args":{"service":"' + $Service + '"},"confirm":true,"note":"前置停服务"}')
    if ($rPre.s -eq 202) {
        $preId = ($rPre.c | ConvertFrom-Json).job_id
        $null = WaitJob $preId
        $null = WaitState $Service 'stopped' 10
    }
}

$r = Call POST '/v1/jobs' ('{"kind":"start","args":{"service":"' + $Service + '"},"note":"测试"}')
$id = if ($r.s -eq 202) { ($r.c | ConvertFrom-Json).job_id } else { 0 }
Check "单服务启动 $Service 收下" ($r.s -eq 202) "HTTP $($r.s) $(if ($r.s -ne 202) { $r.c })"
if ($id) {
    $j = WaitJob $id
    $w = WaitState $Service 'ok' 10
    Check "单服务启动完成且状态收敛为 ok" ($j.state -eq 'done' -and $j.exit_code -eq 0 -and $w.ok) "任务 $id $($j.label)：$($j.state) exit=$($j.exit_code)；$(FormatStates $w.states)"
}

$r = Call POST '/v1/jobs' ('{"kind":"stop","args":{"service":"' + $Service + '"},"confirm":true,"note":"测试"}')
$id = if ($r.s -eq 202) { ($r.c | ConvertFrom-Json).job_id } else { 0 }
Check "单服务停止 $Service 收下" ($r.s -eq 202) "HTTP $($r.s) $(if ($r.s -ne 202) { $r.c })"
if ($id) {
    $j = WaitJob $id
    $w = WaitState $Service 'stopped' 10
    Check "单服务停止完成且状态收敛为 stopped" ($j.state -eq 'done' -and $j.exit_code -eq 0 -and $w.ok) "任务 $id $($j.label)：$($j.state) exit=$($j.exit_code)；$(FormatStates $w.states)"
}

$r = Call POST '/v1/jobs' '{"kind":"doctor"}' -NoToken
Check '没带令牌的写操作 401' ($r.s -eq 401) "HTTP $($r.s)"

$origin = @{ Origin = 'http://127.0.0.1:18699' }
$r = Call GET '/v1/status?summary=1' '' $origin
Check '跨源带令牌：给 CORS 头' ($r.s -eq 200 -and $r.h['Access-Control-Allow-Origin'] -eq '*') "Allow-Origin=$($r.h['Access-Control-Allow-Origin'])"

$r = Call OPTIONS '/v1/jobs' '' (@{ Origin = 'http://127.0.0.1:18699'; 'Access-Control-Request-Method' = 'POST'; 'Access-Control-Request-Headers' = 'authorization,content-type' }) -NoToken
Check '预检 204 带放行头' ($r.s -eq 204 -and $r.h['Access-Control-Allow-Headers'] -match 'Authorization') "HTTP $($r.s), Allow-Headers=$($r.h['Access-Control-Allow-Headers'])"

$r = Call GET '/v1/status?summary=1'
Check '不带 Origin 不给 CORS 头' (-not $r.h.ContainsKey('Access-Control-Allow-Origin'))

$r = Call POST '/v1/services/upgrade' '{}'
$e = try { ($r.c | ConvertFrom-Json).error } catch { '' }
Check '免密钥时老的推程序接口不再被 upgrade_disabled 挡' ($e -ne 'upgrade_disabled') "HTTP $($r.s) $e（免密钥是缺省；要恢复必须签名，在服务器 agent.toml 写 [upgrade] require_key = true）"

$r = Call GET '/v1/services/versions'
Check '版本对比（只读）照常' ($r.s -eq 200) "HTTP $($r.s)"

# ───────── 多站点（规范 042）─────────
# 列出站点；新建；重名和撞端口被拒；带站点的状态和配置；新站点单独启停；不带站点的路径照旧；默认站点的文件一个没变。
$rootFull = [IO.Path]::GetFullPath($Root)
# 新站点的工程文件夹：只是写进配置的一个路径，模拟的不去读它
$e3dRoot = (Join-Path (Split-Path -Parent $rootFull) 'e3d-sample') -replace '\\', '/'

function ErrCode($r) {
    try { [string]($r.c | ConvertFrom-Json).error } catch { '' }
}

function PortsText($p) {
    '{0}/{1}/{2}/{3}' -f $p.database, $p.backend, $p.rs_server, $p.frontend
}

# 默认站点自己的文件：安装根里每个文件的哈希。不算 sites\（别的站点的）和 run\、logs\（代理一直在写的运行记录和日志）
function DefaultSiteFiles {
    $files = Get-ChildItem -LiteralPath $rootFull -Force | Where-Object { $_.Name -notin @('sites', 'run', 'logs') } | ForEach-Object {
        if ($_.PSIsContainer) { Get-ChildItem -LiteralPath $_.FullName -Recurse -File -Force } else { $_ }
    }
    @($files | Sort-Object FullName | ForEach-Object { '{0}={1}' -f $_.FullName.Substring($rootFull.Length + 1), (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash })
}

# sites\ 里现有的东西（每个站点一个文件夹，加一份登记表）
function SitesDirEntries {
    @(Get-ChildItem -LiteralPath (Join-Path $rootFull 'sites') -Force -ErrorAction SilentlyContinue | ForEach-Object { $_.Name } | Sort-Object)
}

function NewSiteBody([string]$name, [string]$code, $p, [string]$e3dVersion) {
    [ordered]@{
        project  = [ordered]@{ e3d_root = $e3dRoot; name = $name; dir = ''; code = $code; mdb = 'ALL'; e3d_version = $e3dVersion }
        services = [ordered]@{ database = [int]$p.database; backend = [int]$p.backend; rs_server = [int]$p.rs_server; frontend = [int]$p.frontend }
        note     = '接口检查'
    } | ConvertTo-Json -Depth 4 -Compress
}

$filesBefore = DefaultSiteFiles
$listJ = try { (Call GET '/v1/sites').c | ConvertFrom-Json } catch { $null }
$first = @($listJ.sites)[0]
Check '多站点：代理报 sites.v1，站点清单第一条是默认站点' (@($infoJ.caps) -contains 'sites.v1' -and $null -ne $first -and [bool]$first.is_default) "清单里 $(@($listJ.sites).Count) 个站点"

$nd = Call GET '/v1/sites/new-defaults'
$ndJ = try { $nd.c | ConvertFrom-Json } catch { $null }
$canCreate = $nd.s -eq 200 -and $null -ne $ndJ -and [bool]$ndJ.can_create
Check '多站点：这个根能新建站点，带一组建议端口' ($canCreate -and [int]$ndJ.ports.database -gt 0) "HTTP $($nd.s), can_create=$($ndJ.can_create), 建议端口 $(PortsText $ndJ.ports)$(if (-not $canCreate) { "；$($ndJ.message)（先用现在的 mock-root.ps1 把根重新备一遍）" })"

$stamp = Get-Date -Format 'ddHHmmss'
$siteName = "检查站-$stamp"
$sitePath = '/v1/sites/' + [uri]::EscapeDataString($siteName)
$e3dVersion = if ($ndJ.e3d_version) { [string]$ndJ.e3d_version } else { '2.1' }
$ports = $ndJ.ports
$r = Call POST '/v1/sites' (NewSiteBody $siteName "7$stamp" $ports $e3dVersion)
$acc = if ($r.s -eq 202) { $r.c | ConvertFrom-Json } else { $null }
Check "多站点：新建站点「$siteName」收下" ($r.s -eq 202 -and $acc.site -eq $siteName) "HTTP $($r.s) $(if ($r.s -ne 202) { $r.c })"
if ($acc) {
    $j = WaitJob $acc.job_id 40
    $listJ = (Call GET '/v1/sites').c | ConvertFrom-Json
    $mine = @($listJ.sites | Where-Object { $_.name -eq $siteName })
    Check '多站点：新建完成，清单里多了它（已配置，不是默认站点）' ($j.state -eq 'done' -and $j.exit_code -eq 0 -and $mine.Count -eq 1 -and $mine[0].state -eq 'configured' -and -not [bool]$mine[0].is_default) "任务 $($acc.job_id) $($j.label)：$($j.state) exit=$($j.exit_code)；清单里 $(@($listJ.sites).Count) 个站点"

    $siteDir = Join-Path $rootFull (Join-Path 'sites' $acc.dir)
    $have = @('stack.toml', 'stack.ps1', 'stack.default.toml', 'release.json' | Where-Object { Test-Path -LiteralPath (Join-Path $siteDir $_) })
    Check '多站点：新站点的文件夹里有它自己的配置和一份程序' ($have.Count -eq 4) "sites\$($acc.dir)：$($have -join '、')"

    # 重名、撞端口都在动笔之前拒绝。重名的那份另用一个工程代号和另一组空闲端口；撞端口的那份另用一个名字和工程代号
    $entriesWere = SitesDirEntries
    $nd2 = (Call GET '/v1/sites/new-defaults').c | ConvertFrom-Json
    $r = Call POST '/v1/sites' (NewSiteBody $siteName "8$stamp" $nd2.ports $e3dVersion)
    Check '多站点：重名的新建被拒（409 site_exists）' ($r.s -eq 409 -and (ErrCode $r) -eq 'site_exists') "HTTP $($r.s) $(ErrCode $r)"
    $r = Call POST '/v1/sites' (NewSiteBody "$siteName-二" "8$stamp" $ports $e3dVersion)
    Check '多站点：撞端口的新建被拒（409 site_port_conflict）' ($r.s -eq 409 -and (ErrCode $r) -eq 'site_port_conflict') "HTTP $($r.s) $(ErrCode $r)，要的端口 $(PortsText $ports)"
    $after = (Call GET '/v1/sites').c | ConvertFrom-Json
    $entriesNow = SitesDirEntries
    Check '多站点：被拒绝的没有建出站点（清单和 sites\ 里都没多东西）' (@($after.sites).Count -eq @($listJ.sites).Count -and $entriesWere.Count -gt 0 -and ($entriesNow -join '|') -eq ($entriesWere -join '|')) "清单里 $(@($after.sites).Count) 个站点，sites\ 里 $($entriesNow.Count) 项"

    $r = Call GET ('/v1/sites/' + [uri]::EscapeDataString('没有这个站点') + '/status?summary=1')
    Check '多站点：没有的站点 404 site_not_found' ($r.s -eq 404 -and (ErrCode $r) -eq 'site_not_found') "HTTP $($r.s) $(ErrCode $r)"

    # 带站点的路径：状态和配置是新站点自己的
    $w = WaitState $Service 'stopped' 10 $sitePath
    $running = @($w.states.Values | Where-Object { $_ -ne 'stopped' })
    Check '多站点：带站点的状态是新站点的，建好时服务都停着' ($w.ok -and $w.states.Count -eq 4 -and $running.Count -eq 0) (FormatStates $w.states)
    $cfg = Call GET "$sitePath/config"
    $cfgJ = try { $cfg.c | ConvertFrom-Json } catch { $null }
    $cfgPorts = (@($cfgJ.services) | ForEach-Object { [string]$_.port }) -join '/'
    Check '多站点：带站点的配置是新站点的（工程名是站点名、已锁；端口是建的时候要的）' ($cfg.s -eq 200 -and $cfgJ.project.name -eq $siteName -and [bool]$cfgJ.project_name_locked -and $cfgPorts -eq (PortsText $ports)) "HTTP $($cfg.s)，工程名 $($cfgJ.project.name)，project_name_locked=$($cfgJ.project_name_locked)，端口 $cfgPorts"

    # 新站点单独启停：任务在它自己的任务表里，默认站点的服务状态不跟着变
    $defaultWas = SvcStates
    $r = Call POST "$sitePath/jobs" ('{"kind":"start","args":{"service":"' + $Service + '"},"note":"测试"}')
    $id = if ($r.s -eq 202) { ($r.c | ConvertFrom-Json).job_id } else { 0 }
    $j = if ($id) { WaitJob $id 25 $sitePath } else { $null }
    $w = WaitState $Service 'ok' 10 $sitePath
    $defaultNow = SvcStates
    Check "多站点：新站点单独启动 $Service，默认站点的服务状态没动" ($r.s -eq 202 -and $j.state -eq 'done' -and $j.exit_code -eq 0 -and $w.ok -and $defaultNow -eq $defaultWas) "HTTP $($r.s)，任务 $id：$($j.state) exit=$($j.exit_code)；新站点 $(FormatStates $w.states)；默认站点 $defaultNow"

    $r = Call POST "$sitePath/jobs" ('{"kind":"stop","args":{"service":"' + $Service + '"},"confirm":true,"note":"测试"}')
    $id = if ($r.s -eq 202) { ($r.c | ConvertFrom-Json).job_id } else { 0 }
    $j = if ($id) { WaitJob $id 25 $sitePath } else { $null }
    $w = WaitState $Service 'stopped' 10 $sitePath
    $defaultNow = SvcStates
    Check "多站点：新站点单独停止 $Service，默认站点的服务状态没动" ($r.s -eq 202 -and $j.state -eq 'done' -and $j.exit_code -eq 0 -and $w.ok -and $defaultNow -eq $defaultWas) "HTTP $($r.s)，任务 $id：$($j.state) exit=$($j.exit_code)；新站点 $(FormatStates $w.states)；默认站点 $defaultNow"

    # 不带站点的路径还是默认站点：配置里的端口是清单第一条的，不是新站点的
    $st0 = Call GET '/v1/status?summary=1'
    $cfg0 = Call GET '/v1/config'
    $cfg0J = try { $cfg0.c | ConvertFrom-Json } catch { $null }
    $ports0 = (@($cfg0J.services) | ForEach-Object { [string]$_.port }) -join '/'
    $firstNow = @(((Call GET '/v1/sites').c | ConvertFrom-Json).sites)[0]
    Check '多站点：不带站点的路径还是默认站点' ($st0.s -eq 200 -and $cfg0.s -eq 200 -and [bool]$firstNow.is_default -and $ports0 -eq (PortsText $firstNow.ports) -and $ports0 -ne (PortsText $ports)) "/v1/config 的端口 $ports0；清单里默认站点的端口 $(PortsText $firstNow.ports)；新站点的端口 $(PortsText $ports)"
}

$filesAfter = DefaultSiteFiles
$changed = @(@($filesAfter | Where-Object { $filesBefore -notcontains $_ }) + @($filesBefore | Where-Object { $filesAfter -notcontains $_ }) | ForEach-Object { ($_ -split '=')[0] } | Select-Object -Unique)
Check '多站点：默认站点的文件一个没变（安装根里除了 sites\、run\、logs\）' ($filesBefore.Count -gt 0 -and $changed.Count -eq 0) "$($filesBefore.Count) 个文件$(if ($changed.Count) { '，有变化：' + ($changed -join '、') })"

# ───────── 服务守护（规范 045）─────────
# 能力、查看、快照里的一节；开关要令牌，关了再照原样开回去；恢复没暂停的服务什么都不改，服务名不认识 400；方法不对 405。
$wd = Call GET '/v1/watchdog'
$wdJ = try { $wd.c | ConvertFrom-Json } catch { $null }
$wdOn = [bool]$wdJ.enabled
Check '守护：代理报 watchdog.v1，GET /v1/watchdog 有四个服务' (@($infoJ.caps) -contains 'watchdog.v1' -and $wd.s -eq 200 -and @($wdJ.services).Count -eq 4) "HTTP $($wd.s)，enabled=$($wdJ.enabled)，最近 $(@($wdJ.recent).Count) 次自动重启"
$full = try { (Call GET '/v1/status').c | ConvertFrom-Json } catch { $null }
Check '守护：完整快照里有 watchdog 一节' ($null -ne $full.watchdog -and @($full.watchdog.services).Count -eq 4) "enabled=$($full.watchdog.enabled)"
$r = Call PUT '/v1/watchdog' '{"enabled":false}' -NoToken
Check '守护：没带令牌的开关 401' ($r.s -eq 401) "HTTP $($r.s)"
$r = Call PUT '/v1/watchdog' '{"enabled":false}'
$offJ = try { $r.c | ConvertFrom-Json } catch { $null }
$full = try { (Call GET '/v1/status').c | ConvertFrom-Json } catch { $null }
Check '守护：关掉开关，应答和快照都是关' ($r.s -eq 200 -and $null -ne $offJ -and -not [bool]$offJ.enabled -and $null -ne $full.watchdog -and -not [bool]$full.watchdog.enabled) "HTTP $($r.s)"
$r = Call PUT '/v1/watchdog' ('{"enabled":' + $wdOn.ToString().ToLower() + '}')
$backJ = try { $r.c | ConvertFrom-Json } catch { $null }
Check '守护：开关照原样开回去' ($r.s -eq 200 -and $null -ne $backJ -and [bool]$backJ.enabled -eq $wdOn) "HTTP $($r.s)，enabled=$($backJ.enabled)"
$r = Call POST '/v1/watchdog/resume' '{"service":"backend"}'
Check '守护：恢复一个没暂停的服务 200' ($r.s -eq 200) "HTTP $($r.s)"
$r = Call POST '/v1/watchdog/resume' '{"service":"nginx"}'
Check '守护：恢复不认识的服务 400' ($r.s -eq 400 -and (ErrCode $r) -eq 'bad_request') "HTTP $($r.s) $(ErrCode $r)"
$r = Call POST '/v1/watchdog' '{}'
Check '守护：方法不对 405，Allow 是 GET, PUT' ($r.s -eq 405 -and $r.h['Allow'] -eq 'GET, PUT') "HTTP $($r.s)，Allow=$($r.h['Allow'])"

# ───────── 元数据规则库（mock 读写、多站点隔离与鉴权）─────────
$mrUnauth = Call GET '/v1/meta-rules/state' -NoToken
Check '元数据规则：未带令牌返回 401' ($mrUnauth.s -eq 401) "HTTP $($mrUnauth.s)"

$mrState = Call GET '/v1/meta-rules/state'
$mrStateJ = try { $mrState.c | ConvertFrom-Json } catch { $null }
Check '元数据规则：状态接口返回 200 且含默认规则库' ($mrState.s -eq 200 -and $null -ne $mrStateJ.binding -and @($mrStateJ.ruleSets).Count -ge 1) "HTTP $($mrState.s)"

$mrCreated = Call POST '/v1/meta-rules/sets' '{"name":"webcheck-temp-set","description":"temp","cloneFrom":"default-excel-bootstrap"}'
$mrCreatedJ = try { $mrCreated.c | ConvertFrom-Json } catch { $null }
$mrSetId = if ($mrCreatedJ) { [string]$mrCreatedJ.id } else { '' }
Check '元数据规则：克隆新建规则库成功' ($mrCreated.s -eq 201 -and -not [string]::IsNullOrEmpty($mrSetId)) "HTTP $($mrCreated.s) id=$mrSetId"

if ($mrSetId) {
    $mrCls = Call PUT "/v1/meta-rules/sets/$mrSetId/classes/PUMP" '{"internalName":"泵","datacenterCode":"PE_PUMP","datacenterName":"泵","idePreSym":"equals","expectedRevision":1}'
    $mrDn = Call PUT "/v1/meta-rules/sets/$mrSetId/nominal-diameters" '{"dnIn":"6","dnMm":"150","preferReverse":true,"expectedRevision":2}'
    $mrDqPut = Call PUT "/v1/meta-rules/sets/$mrSetId/dq-materials/dq-wc-1" '{"catrName":"/WC-CATR","code":"C9001","name":"测试螺栓","unit":"套","count":"2","level":"QA2","expectedRevision":3}'
    $mrDqList = Call GET "/v1/meta-rules/sets/$mrSetId/dq-materials?q=C9001"
    $mrDqListJ = try { $mrDqList.c | ConvertFrom-Json } catch { $null }
    $mrDqDel = Call DELETE "/v1/meta-rules/sets/$mrSetId/dq-materials/dq-wc-1?expected_revision=4"
    $mrDqPrevHeaders = @{ 'X-Client' = 'deploy-dash-tests\webcheck'; 'Authorization' = "Bearer $tok" }
    $mrDqPrevResp = Invoke-WebRequest -Method PUT -Uri "$base/v1/meta-rules/sets/$mrSetId/import-dq-material?mode=preview" -Headers $mrDqPrevHeaders -Body ([byte[]](0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1)) -ContentType 'application/octet-stream' -UseBasicParsing -TimeoutSec 15 -SkipHttpErrorCheck
    $mrDqPrevJ = try { $mrDqPrevResp.Content | ConvertFrom-Json } catch { $null }
    $mrClasses = Call GET "/v1/meta-rules/sets/$mrSetId/classes?q=PUMP"
    $mrClassesJ = try { $mrClasses.c | ConvertFrom-Json } catch { $null }
    $mrDel = Call DELETE "/v1/meta-rules/sets/$mrSetId"
    Check '元数据规则：类目、公称直径与电气大宗材料增删改查及导入预览生效' ($mrCls.s -eq 200 -and $mrDn.s -eq 200 -and $mrDqPut.s -eq 200 -and $mrDqList.s -eq 200 -and @($mrDqListJ.items).Count -eq 1 -and $mrDqDel.s -eq 200 -and [int]$mrDqPrevResp.StatusCode -eq 200 -and [int]$mrDqPrevJ.report.dqMaterialCount -ge 1 -and $mrClasses.s -eq 200 -and @($mrClassesJ.items).Count -eq 1 -and $mrDel.s -eq 200) "cls=$($mrCls.s) dn=$($mrDn.s) dqPut=$($mrDqPut.s) dqDel=$($mrDqDel.s) dqPrev=$([int]$mrDqPrevResp.StatusCode) del=$($mrDel.s)"
}

if ($sitePath) {
    $mrSiteState = Call GET "$sitePath/meta-rules/state"
    $mrSiteJ = try { $mrSiteState.c | ConvertFrom-Json } catch { $null }
    $hasLeakedSet = @($mrSiteJ.ruleSets | Where-Object { $_.meta.name -eq 'webcheck-temp-set' }).Count -gt 0
    Check '元数据规则：带站点前缀状态隔离正常' ($mrSiteState.s -eq 200 -and $null -ne $mrSiteJ.binding -and -not $hasLeakedSet) "HTTP $($mrSiteState.s)"
}

if ($ok) {
    Write-Output '== 全部通过'
    exit 0
} else {
    Write-Output '== 有失败项'
    exit 1
}
