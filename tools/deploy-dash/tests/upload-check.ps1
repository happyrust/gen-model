# 网页分块上传（/v1/services/upload）与新版 svc_push HMAC-SHA256 签名检查：
#   1) 负向断言：不带签名头、错误签名调用 PUT /v1/services/upload 与 POST /v1/services/upgrade 必须 403；
#   2) 带 upgrade.key (svc_push) 签名分两块上传 2 MiB + 1 MiB、版本对比看得到暂存；
#   3) 带签名应用升级（真走停 -> 换 -> 起 -> 就绪）、校验目标 SHA-256、带签名 compare-path；
#   4) 单块 5 MiB 超上限回 413、带签名清掉暂存。
#
# mock 根先用 mock-root.ps1 -UpgradeKey 备好：没有升级密钥会因无 upgrade.key 无法签名或全部 403 upgrade_disabled。
param(
    [int]$Port = 18691,
    [string]$Root = (Join-Path $PSScriptRoot '..\target\test-run\mock'),
    [string]$Service = 'rs_server',
    [string]$UpgradeKeyFile = ''
)
$ErrorActionPreference = 'Stop'
$base = "http://127.0.0.1:$Port"
$tokFile = Join-Path $Root 'run\gui\agent.token'
if (-not $UpgradeKeyFile) { $UpgradeKeyFile = Join-Path $Root 'run\gui\upgrade.key' }

$ok = $true
function Check([string]$name, [bool]$cond, [string]$detail) {
    if (-not $cond) { $script:ok = $false }
    Write-Output ("{0} {1}  ({2})" -f $(if ($cond) { 'OK  ' } else { 'FAIL' }), $name, $detail)
}

if (-not (Test-Path -LiteralPath $tokFile)) {
    Write-Output "FAIL 缺少令牌文件：$tokFile"
    exit 1
}
if (-not (Test-Path -LiteralPath $UpgradeKeyFile)) {
    Write-Output "FAIL 缺少升级密钥文件：$UpgradeKeyFile（请先跑 mock-root.ps1 -UpgradeKey）"
    exit 1
}
$tok = (Get-Content -Raw -LiteralPath $tokFile).Trim()
$keyHex = (Get-Content -Raw -LiteralPath $UpgradeKeyFile).Trim().ToLowerInvariant()
if ($keyHex -notmatch '^[0-9a-f]{64}$') {
    Write-Output "FAIL 升级密钥格式不是 64 位十六进制：$UpgradeKeyFile"
    exit 1
}
$keyBytes = [byte[]]::new(32)
for ($i = 0; $i -lt 32; $i++) {
    $keyBytes[$i] = [Convert]::ToByte($keyHex.Substring($i * 2, 2), 16)
}
$shaAlgo = [Security.Cryptography.SHA256]::Create()
$keyId = ([BitConverter]::ToString($shaAlgo.ComputeHash($keyBytes), 0, 4) -replace '-', '').ToLowerInvariant()

function Sha256Hex([byte[]]$bytes) {
    if ($null -eq $bytes) { $bytes = [byte[]]@() }
    $s = [Security.Cryptography.SHA256]::Create()
    try { ([BitConverter]::ToString($s.ComputeHash($bytes)) -replace '-', '').ToLowerInvariant() } finally { $s.Dispose() }
}

function BaseHeaders([hashtable]$extra = @{}) {
    $h = @{ Authorization = "Bearer $tok"; 'X-Client' = 'deploy-dash-tests\upload-check' }
    foreach ($k in $extra.Keys) { $h[$k] = $extra[$k] }
    $h
}

function GetNonce {
    $r = Invoke-WebRequest -Method POST -Uri "$base/v1/upgrade/nonce" -Headers (BaseHeaders) -UseBasicParsing -SkipHttpErrorCheck
    if ($r.StatusCode -ne 200) { throw "领取 nonce 失败：HTTP $($r.StatusCode) $($r.Content)" }
    ($r.Content | ConvertFrom-Json).nonce
}

# 推包签名的「用途」：svc_push:<METHOD> <路径>[?k=v&k=v]；参数按键排序，值按 RFC 3986 编码。
# 代理从它实际收到的请求按同一规则重拼，所以签名换不了路由，也换不了 service / rel_path / offset 这些参数。
function PushUse([string]$method, [string]$path, [System.Collections.IDictionary]$query = @{}) {
    $use = 'svc_push:' + $method.ToUpperInvariant() + ' ' + $path.TrimEnd('/')
    $keys = @($query.Keys | ForEach-Object { [string]$_ })
    [Array]::Sort($keys, [StringComparer]::Ordinal)
    $i = 0
    foreach ($k in $keys) {
        $use += $(if ($i -eq 0) { '?' } else { '&' }) + [uri]::EscapeDataString($k) + '=' + [uri]::EscapeDataString([string]$query[$k])
        $i++
    }
    $use
}
function UploadQuery([string]$svc, [long]$off, [long]$total, [int]$reset, [int]$fin) {
    [ordered]@{ service = $svc; rel_path = 'rs-server.exe'; offset = "$off"; total = "$total"; reset = "$reset"; finalize = "$fin" }
}

function SignedHeaders([byte[]]$bodyBytes, [string]$use, [string]$overrideKeyId = '', [string]$overrideSig = '') {
    $nonce = GetNonce
    $bodySha = Sha256Hex $bodyBytes
    $text = "aios-upgrade-v1`n$use`n$nonce`n$bodySha"
    $hmac = [Security.Cryptography.HMACSHA256]::new($keyBytes)
    try {
        $sigBytes = $hmac.ComputeHash([Text.Encoding]::UTF8.GetBytes($text))
        $sig = ([BitConverter]::ToString($sigBytes) -replace '-', '').ToLowerInvariant()
    } finally {
        $hmac.Dispose()
    }
    $kid = if ($overrideKeyId) { $overrideKeyId } else { $keyId }
    $finalSig = if ($overrideSig) { $overrideSig } else { $sig }
    BaseHeaders @{
        'X-Upgrade-Key-Id'    = $kid
        'X-Upgrade-Nonce'     = $nonce
        'X-Upgrade-Signature' = $finalSig
    }
}

$rng = [Security.Cryptography.RandomNumberGenerator]::Create()
function Bytes([int]$n) { $b = [byte[]]::new($n); $rng.GetBytes($b); , $b }

function PutChunk([long]$off, [long]$total, [int]$reset, [int]$fin, [byte[]]$body, [hashtable]$headers, [string]$svc = $Service) {
    $qs = "service=$svc&rel_path=rs-server.exe&offset=$off&total=$total&reset=$reset&finalize=$fin"
    $r = Invoke-WebRequest -Method PUT -Uri "$base/v1/services/upload?$qs" -Headers $headers -Body $body -ContentType 'application/octet-stream' -UseBasicParsing -SkipHttpErrorCheck
    $j = try { $r.Content | ConvertFrom-Json } catch { $null }
    [pscustomobject]@{ s = [int]$r.StatusCode; err = $j.error; msg = $j.message }
}

# ── 1. 负向测试：不带签名头 / 错误签名必须被拒绝 403 ──
$probeBody = Bytes 64
$rNoSigUpload = PutChunk 0 64 1 0 $probeBody (BaseHeaders)
Check '负向：不带签名头调用 PUT /v1/services/upload 回 403' ($rNoSigUpload.s -eq 403) "HTTP $($rNoSigUpload.s) $($rNoSigUpload.err)"

$badSigHeaders = SignedHeaders $probeBody (PushUse 'PUT' '/v1/services/upload' (UploadQuery $Service 0 64 1 0)) '' ('0' * 64)
$rBadSigUpload = PutChunk 0 64 1 0 $probeBody $badSigHeaders
Check '负向：错误签名调用 PUT /v1/services/upload 回 403' ($rBadSigUpload.s -eq 403) "HTTP $($rBadSigUpload.s) $($rBadSigUpload.err)"

$upPayloadStr = '{"service":"' + $Service + '","force":false,"auto_start":true}'
$upPayloadBytes = [Text.Encoding]::UTF8.GetBytes($upPayloadStr)

$rNoSigUp = Invoke-WebRequest -Method POST -Uri "$base/v1/services/upgrade" -Headers (BaseHeaders) -Body $upPayloadBytes -ContentType 'application/json' -UseBasicParsing -SkipHttpErrorCheck
$jNoSigUp = try { $rNoSigUp.Content | ConvertFrom-Json } catch { $null }
Check '负向：不带签名头调用 POST /v1/services/upgrade 回 403' ($rNoSigUp.StatusCode -eq 403) "HTTP $($rNoSigUp.StatusCode) $($jNoSigUp.error)"

$upUse = PushUse 'POST' '/v1/services/upgrade'
$badUpHeaders = SignedHeaders $upPayloadBytes $upUse '' ('0' * 64)
$rBadSigUp = Invoke-WebRequest -Method POST -Uri "$base/v1/services/upgrade" -Headers $badUpHeaders -Body $upPayloadBytes -ContentType 'application/json' -UseBasicParsing -SkipHttpErrorCheck
$jBadSigUp = try { $rBadSigUp.Content | ConvertFrom-Json } catch { $null }
Check '负向：错误签名调用 POST /v1/services/upgrade 回 403' ($rBadSigUp.StatusCode -eq 403) "HTTP $($rBadSigUp.StatusCode) $($jBadSigUp.error)"

# 签名绑着方法、路径、查询串：合法签名换一个 service、换一条路由、或用不带路径的旧用途，都必须 403。
$otherSvc = if ($Service -eq 'backend') { 'database' } else { 'backend' }
$rSwapSvc = PutChunk 0 64 1 0 $probeBody (SignedHeaders $probeBody (PushUse 'PUT' '/v1/services/upload' (UploadQuery $Service 0 64 1 0))) $otherSvc
Check "负向：给 $Service 签的上传改投 $otherSvc 回 403" ($rSwapSvc.s -eq 403) "HTTP $($rSwapSvc.s) $($rSwapSvc.err)"
$rSwapFin = PutChunk 0 64 1 1 $probeBody (SignedHeaders $probeBody (PushUse 'PUT' '/v1/services/upload' (UploadQuery $Service 0 64 1 0)))
Check '负向：签的是 finalize=0，发出去改成 finalize=1 回 403' ($rSwapFin.s -eq 403) "HTTP $($rSwapFin.s) $($rSwapFin.err)"
$rCross = Invoke-WebRequest -Method POST -Uri "$base/v1/services/rollback" -Headers (SignedHeaders $upPayloadBytes $upUse) -Body $upPayloadBytes -ContentType 'application/json' -UseBasicParsing -SkipHttpErrorCheck
Check '负向：upgrade 的签名拿去调 rollback 回 403' ($rCross.StatusCode -eq 403) "HTTP $($rCross.StatusCode)"
$rBare = PutChunk 0 64 1 0 $probeBody (SignedHeaders $probeBody 'svc_push')
Check '负向：不带方法和路径的旧用途 svc_push 回 403' ($rBare.s -eq 403) "HTTP $($rBare.s) $($rBare.err)"

# ── 2. 正向分块上传（svc_push 签名） ──
$MiB = 1024 * 1024
$total = 3 * $MiB
$b1 = Bytes (2 * $MiB)
$b2 = Bytes (1 * $MiB)

$r1 = PutChunk 0 $total 1 0 $b1 (SignedHeaders $b1 (PushUse 'PUT' '/v1/services/upload' (UploadQuery $Service 0 $total 1 0)))
Check '第一块 2 MiB（带 svc_push 签名）收下' ($r1.s -eq 200) "HTTP $($r1.s) $($r1.err) $($r1.msg)"

$r2 = PutChunk (2 * $MiB) $total 0 1 $b2 (SignedHeaders $b2 (PushUse 'PUT' '/v1/services/upload' (UploadQuery $Service (2 * $MiB) $total 0 1)))
Check '第二块 1 MiB + 收尾 finalize（带 svc_push 签名）' ($r2.s -eq 200) "HTTP $($r2.s) $($r2.err) $($r2.msg)"

$v = Invoke-WebRequest -Uri "$base/v1/services/versions" -Headers (BaseHeaders) -UseBasicParsing -SkipHttpErrorCheck
$staged = $null
try {
    $vj = $v.Content | ConvertFrom-Json
    $e = @($vj.services | Where-Object { $_.service -eq $Service -or $_.name -eq $Service })[0]
    $staged = $e.staged
} catch { }
Check '版本对比里看得到暂存的内容' ($v.StatusCode -eq 200 -and $null -ne $staged) ("HTTP {0}；staged={1}" -f $v.StatusCode, $(if ($staged) { ($staged | ConvertTo-Json -Compress -Depth 3).Substring(0, [Math]::Min(160, ($staged | ConvertTo-Json -Compress -Depth 3).Length)) } else { '无' }))

# compare-path（带签名兼容服务端是否校验签名）
$cmpTarget = Join-Path $Root 'bin\rs-server.exe'
if (Test-Path -LiteralPath $cmpTarget) {
    $cmpBody = ([ordered]@{ service = $Service; path = $cmpTarget; stage = $false } | ConvertTo-Json -Compress)
    $cmpBytes = [Text.Encoding]::UTF8.GetBytes($cmpBody)
    $cmpResp = Invoke-WebRequest -Method POST -Uri "$base/v1/services/compare-path" -Headers (SignedHeaders $cmpBytes (PushUse 'POST' '/v1/services/compare-path')) -Body $cmpBytes -ContentType 'application/json' -UseBasicParsing -SkipHttpErrorCheck
    Check 'compare-path（带 svc_push 签名）正常返回' ($cmpResp.StatusCode -eq 200) "HTTP $($cmpResp.StatusCode)"
}

# ── 3. 应用升级（需要 fake-stack.ps1） ──
$stackPs1 = Join-Path $Root 'stack.ps1'
if ((Test-Path -LiteralPath $stackPs1) -and (Select-String -LiteralPath $stackPs1 -SimpleMatch 'deploy-dash-fake-stack' -Quiet)) {
    $a = Invoke-WebRequest -Method POST -Uri "$base/v1/services/upgrade" -Headers (SignedHeaders $upPayloadBytes $upUse) -Body $upPayloadBytes -ContentType 'application/json' -UseBasicParsing -SkipHttpErrorCheck
    $aj = try { $a.Content | ConvertFrom-Json } catch { $null }
    $logs = @($aj.logs)
    function At([string]$pat) { for ($i = 0; $i -lt $logs.Count; $i++) { if ($logs[$i] -match $pat) { return $i } }; -1 }
    Check '应用升级（带 svc_push 签名）' ($a.StatusCode -eq 200) "HTTP $($a.StatusCode) $($aj.error) $($aj.message)"
    $iStop = At "^\[fake-stack\] stop $Service$"; $iSwap = At '\] 3/4 '; $iStart = At "^\[fake-stack\] start $Service$"; $iReady = At "^\[fake-stack\] ready $Service$"
    Check '依次走了停 → 换 → 起 → 就绪' ($iStop -ge 0 -and $iStop -lt $iSwap -and $iSwap -lt $iStart -and $iStart -lt $iReady) "日志第 $iStop / $iSwap / $iStart / $iReady 行（共 $($logs.Count) 行，-1 是没找到）"
    $skipped = @($logs | Where-Object { $_ -match '跳过停服务|保持停止状态' })
    Check '没走「跳过停、起」那条路' ($skipped.Count -eq 0) $(if ($skipped.Count) { $skipped -join ' | ' } else { '无' })
    $targetRel = @{ database = 'bin\surreal.exe'; backend = 'bin\aios-database.exe'; rs_server = 'bin\rs-server.exe' }[$Service]
    if ($targetRel) {
        $sha = [Security.Cryptography.SHA256]::Create()
        try {
            [void]$sha.TransformBlock($b1, 0, $b1.Length, $null, 0)
            [void]$sha.TransformFinalBlock($b2, 0, $b2.Length)
            $want = ([BitConverter]::ToString($sha.Hash) -replace '-', '').ToLowerInvariant()
        } finally { $sha.Dispose() }
        $target = Join-Path $Root $targetRel
        $got = if (Test-Path -LiteralPath $target) { (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant() } else { '没有文件' }
        Check '目标文件换成了上传的内容' ($got -eq $want) "$targetRel sha256 $($got.Substring(0, [Math]::Min(12, $got.Length)))，应为 $($want.Substring(0, 12))"
    }
} else {
    Check '应用升级（mock 根要先跑 mock-root.ps1 装假 stack.ps1）' $false "$stackPs1 不是测试用的假脚本，没调应用接口"
}

# ── 4. 超上限 413 与清理暂存（带 svc_push 签名） ──
$bigBody = Bytes (5 * $MiB)
$r3 = PutChunk 0 (5 * $MiB) 1 0 $bigBody (SignedHeaders $bigBody (PushUse 'PUT' '/v1/services/upload' (UploadQuery $Service 0 (5 * $MiB) 1 0)))
Check '一块 5 MiB 超上限 413' ($r3.s -eq 413) "HTTP $($r3.s) $($r3.err)"

$clrBodyBytes = [Text.Encoding]::UTF8.GetBytes('{"service":"' + $Service + '"}')
$c = Invoke-WebRequest -Method POST -Uri "$base/v1/services/stage-clear" -Headers (SignedHeaders $clrBodyBytes (PushUse 'POST' '/v1/services/stage-clear')) -Body $clrBodyBytes -ContentType 'application/json' -UseBasicParsing -SkipHttpErrorCheck
Check '清掉暂存（带 svc_push 签名）' ($c.StatusCode -eq 200) "HTTP $($c.StatusCode)"

if ($ok) {
    Write-Output '== 全部通过'
    exit 0
} else {
    Write-Output '== 有失败项'
    exit 1
}
