# 网页面板接口检查：页面、令牌、单服务启停（短轮询状态收敛）、CORS、老推程序接口 403。
# 对着一个 mock 代理跑：deploy-dash-agent.exe --root <Root> --listen 127.0.0.1:<Port> --mock
# mock 根先用 mock-root.ps1 备好，不带 -UpgradeKey：「没开升级时推程序接口 403」那项要升级关着。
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

function WaitJob([int]$id, [int]$secs = 25) {
    $deadline = (Get-Date).AddSeconds($secs)
    $j = $null
    do {
        $j = (Call GET "/v1/jobs/$id").c | ConvertFrom-Json
        if ($j.state -notin @('queued', 'running')) { return $j }
        Start-Sleep -Milliseconds 200
    } while ((Get-Date) -lt $deadline)
    return $j
}

function GetSvcStateMap {
    $s = (Call GET '/v1/status?summary=1').c | ConvertFrom-Json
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

function WaitState([string]$svc, [string]$want, [int]$secs = 10) {
    $deadline = (Get-Date).AddSeconds($secs)
    $st = $null
    do {
        $st = GetSvcStateMap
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

if ($ok) {
    Write-Output '== 全部通过'
    exit 0
} else {
    Write-Output '== 有失败项'
    exit 1
}
