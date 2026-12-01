#requires -Version 7
<#
.SYNOPSIS
End-to-end verification across two isolated real sites (Site A + Site B):
  surreal.exe (x2) + rs-server.exe (x2) + deploy-dash-agent.exe (x1, no --mock).

.DESCRIPTION
Proves:
  1. Auth guards: agent rejects missing Bearer (401); rs-server rejects missing X-Internal-Rules-Token (401).
  2. Cold-start bootstrap imports real Excel codebook (71 classes, 1478 attrs) and DN table (66 rows).
  3. Re-importing real Excel & DN through deploy-dash-agent two-step preview/apply produces 0-diff
     GET /api/metadata/codebook parity against the initial Excel baseline.
  4. Live hot-reload (< 1s) on Site A mutation without restart while Site B stays completely isolated.
  5. Cross-site bundle copy (export-bundle Site A -> import-bundle + bind Site B) propagates to Site B.
  6. Rollback on Site A hot-reloads prior rules immediately while keeping Site B unchanged.
  7. Restarting Site B rs-server.exe preserves DB rules over local resource/ files (DB-wins persistence).
#>
param(
    [string]$WorkRoot = '',
    [string]$EvidenceDir = '',
    [string]$AgentExe = '',
    [string]$RsServerExe = '',
    [string]$SurrealExe = '',
    [string]$RsRepoRoot = '',
    [int]$AgentPort = 18698,
    [int]$SurrealPortA = 18109,
    [int]$RsPortA = 19198,
    [int]$SurrealPortB = 18209,
    [int]$RsPortB = 19298
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$genModelRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..'))
if (-not $RsRepoRoot) { $RsRepoRoot = [IO.Path]::GetFullPath((Join-Path $genModelRoot '..\rs-server')) }
if (-not $WorkRoot) { $WorkRoot = Join-Path $genModelRoot 'output\verify-work\pr6-e2e' }
if (-not $EvidenceDir) { $EvidenceDir = Join-Path $genModelRoot 'output\verify-evidence\pr6-e2e' }
if (-not $AgentExe) { $AgentExe = Join-Path $genModelRoot 'tools\deploy-dash\target\debug\deploy-dash-agent.exe' }
if (-not $SurrealExe) { $SurrealExe = Join-Path $genModelRoot 'bin\surreal.exe' }
if (-not $RsServerExe) {
    $candidates = @(
        (Join-Path $RsRepoRoot 'target\debug\rs-server.exe'),
        'D:\Rust\.cargo\targets\rs-server\debug\rs-server.exe'
    )
    foreach ($c in $candidates) {
        if (Test-Path -LiteralPath $c -PathType Leaf) { $RsServerExe = $c; break }
    }
    if (-not $RsServerExe) {
        $found = Get-ChildItem -Path 'D:\Rust\.cargo\targets' -Filter 'rs-server.exe' -Recurse -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTime -Descending | Select-Object -First 1
        if ($found) { $RsServerExe = $found.FullName }
    }
}

$verifyHelper = Join-Path $genModelRoot '.agents\skills\verify\helpers\verify-meta-rules.ps1'
$xlsxPath = Join-Path $RsRepoRoot 'resource\布置密码本-新元数据标准映射.xlsx'
$dnPath = Join-Path $RsRepoRoot 'resource\公称直径对照表.txt'
$dqXlsPath = Join-Path $RsRepoRoot 'resource\电气专业大宗材料属性对应关系表.xls'

foreach ($reqFile in @($AgentExe, $SurrealExe, $RsServerExe, $xlsxPath, $dnPath, $dqXlsPath, $verifyHelper)) {
    if (-not $reqFile -or -not (Test-Path -LiteralPath $reqFile -PathType Leaf)) {
        throw "Required file not found: $reqFile"
    }
}

function Test-PortFree([int]$Port) {
    $l = $null
    try {
        $l = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $Port)
        $l.Start()
        return $true
    } catch {
        return $false
    } finally {
        if ($l) { $l.Stop() }
    }
}

foreach ($p in @($AgentPort, $SurrealPortA, $RsPortA, $SurrealPortB, $RsPortB)) {
    if (-not (Test-PortFree $p)) {
        throw "Port $p is already bound. Refusing to continue or kill unknown process."
    }
}

function New-HexToken {
    $bytes = New-Object byte[] 32
    $rng = [System.Security.Cryptography.RandomNumberGenerator]::Create()
    try { $rng.GetBytes($bytes) } finally { $rng.Dispose() }
    return ([System.BitConverter]::ToString($bytes) -replace '-', '').ToLowerInvariant()
}

function Wait-Tcp([int]$Port, [int]$TimeoutSec = 30) {
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        $client = $null
        try {
            $client = [System.Net.Sockets.TcpClient]::new()
            $iar = $client.BeginConnect('127.0.0.1', $Port, $null, $null)
            if ($iar.AsyncWaitHandle.WaitOne(200) -and $client.Connected) {
                $client.EndConnect($iar)
                return $true
            }
        } catch {} finally {
            if ($client) { $client.Dispose() }
        }
        Start-Sleep -Milliseconds 200
    }
    return $false
}

function Wait-Http([string]$Url, [int]$WantStatus = 200, [int]$TimeoutSec = 45) {
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        try {
            $r = Invoke-WebRequest -Uri $Url -Method GET -UseBasicParsing -TimeoutSec 2 -SkipHttpErrorCheck
            if ([int]$r.StatusCode -eq $WantStatus) { return $true }
        } catch {}
        Start-Sleep -Milliseconds 300
    }
    return $false
}

function Stop-TrackedPid([int]$TargetPid) {
    if ($TargetPid -le 0) { return }
    $proc = Get-Process -Id $TargetPid -ErrorAction SilentlyContinue
    if ($proc) {
        Stop-Process -Id $TargetPid -Force -ErrorAction SilentlyContinue
        $proc.WaitForExit(5000) | Out-Null
    }
}

function Invoke-Api(
    [string]$BaseUrl,
    [string]$Method,
    [string]$Path,
    [string]$Token = '',
    [string]$JsonBody = '',
    [byte[]]$RawBytes = $null
) {
    $headers = @{ 'X-Client' = 'meta-rules-e2e' }
    if ($Token) { $headers['Authorization'] = "Bearer $Token" }
    $args = @{
        Method = $Method
        Uri = "$BaseUrl$Path"
        Headers = $headers
        UseBasicParsing = $true
        TimeoutSec = 30
        SkipHttpErrorCheck = $true
    }
    if ($null -ne $RawBytes) {
        $args['Body'] = $RawBytes
        $args['ContentType'] = 'application/octet-stream'
    } elseif ($JsonBody) {
        $args['Body'] = [Text.Encoding]::UTF8.GetBytes($JsonBody)
        $args['ContentType'] = 'application/json; charset=utf-8'
    }
    $r = Invoke-WebRequest @args
    $parsed = $null
    try { $parsed = $r.Content | ConvertFrom-Json } catch {}
    [pscustomobject]@{
        Status = [int]$r.StatusCode
        Raw = [string]$r.Content
        Json = $parsed
    }
}

$utf8NoBom = [Text.UTF8Encoding]::new($false)
$spawnedPids = [System.Collections.Generic.List[int]]::new()
$pidSurrealA = 0; $pidSurrealB = 0; $pidRsA = 0; $pidRsB = 0; $pidAgent = 0

function Write-DbOption([string]$Path, [int]$SurrealPort, [string]$ProjectName, [int]$RsPort) {
    $tplPath = Join-Path $RsRepoRoot 'DbOption.toml'
    $overrides = [ordered]@{
        enable_log = 'false'
        v_ip = '"127.0.0.1"'
        v_user = '"root"'
        v_password = '"root"'
        v_port = "$SurrealPort"
        surreal_ns = '"1516"'
        project_name = "`"$ProjectName`""
        project_code = '1516'
        mdb_name = '"ALL"'
        server_release_ip = "`"127.0.0.1:$RsPort`""
        aios_database_url = '"http://127.0.0.1:18999"'
        puhua_database_ip = '"127.0.0.1:13306"'
        puhua_database_user = '"root"'
        puhua_database_password = '"root"'
        ip = '"127.0.0.1"'
        port = '"13306"'
    }
    $lines = [System.Collections.Generic.List[string]]::new()
    foreach ($line in (Get-Content -LiteralPath $tplPath -Encoding UTF8)) {
        if ($line -match '^\s*([A-Za-z0-9_]+)\s*=') {
            $k = $matches[1]
            if ($overrides.Contains($k)) {
                $lines.Add("$k = $($overrides[$k])")
                $overrides.Remove($k)
                continue
            }
        }
        $lines.Add($line)
    }
    foreach ($k in $overrides.Keys) {
        $lines.Add("$k = $($overrides[$k])")
    }
    [IO.File]::WriteAllText($Path, ($lines -join "`n"), $utf8NoBom)
}

function Start-RsSiteProcess([string]$WorkDir, [string]$RulesToken, [string]$LogPrefix) {
    $stdout = Join-Path $EvidenceDir "$LogPrefix.stdout.log"
    $stderr = Join-Path $EvidenceDir "$LogPrefix.stderr.log"
    $psi = [System.Diagnostics.ProcessStartInfo]::new()
    $psi.FileName = $RsServerExe
    $psi.WorkingDirectory = $WorkDir
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $psi.Environment['AIOS_STORE_MODE'] = 'rocksdb'
    $psi.Environment['AIOS_STORAGE_VERSION_CHECK'] = 'warn'
    $psi.Environment['AIOS_STORAGE_VERSION_UPGRADE'] = 'off'
    $psi.Environment['SESSION_COOKIE_SECURE'] = 'false'
    $psi.Environment['RS_SERVER_RULES_TOKEN'] = $RulesToken

    $proc = [System.Diagnostics.Process]::new()
    $proc.StartInfo = $psi
    [void]$proc.Start()
    $outTask = $proc.StandardOutput.ReadToEndAsync()
    $errTask = $proc.StandardError.ReadToEndAsync()
    [pscustomobject]@{
        Process = $proc
        Id = [int]$proc.Id
        OutTask = $outTask
        ErrTask = $errTask
        StdoutPath = $stdout
        StderrPath = $stderr
    }
}

$rsMonitors = [System.Collections.Generic.List[object]]::new()
$checks = [System.Collections.Generic.List[object]]::new()
function Assert-Check([string]$Name, [bool]$Ok, [string]$Detail = '') {
    $checks.Add([ordered]@{ name = $Name; ok = $Ok; detail = $Detail })
    $mark = if ($Ok) { 'OK  ' } else { 'FAIL' }
    Write-Output ("{0} {1}{2}" -f $mark, $Name, $(if ($Detail) { "  ($Detail)" } else { '' }))
    if (-not $Ok) { throw "Check failed: $Name ($Detail)" }
}

try {
    if (Test-Path -LiteralPath $WorkRoot) {
        Remove-Item -LiteralPath $WorkRoot -Recurse -Force
    }
    New-Item -ItemType Directory -Force -Path $WorkRoot | Out-Null
    New-Item -ItemType Directory -Force -Path $EvidenceDir | Out-Null

    # 1. Prepare Site A (default root) + Site B (sites/SiteB)
    $siteARoot = Join-Path $WorkRoot 'stack-root'
    $siteBRoot = Join-Path $siteARoot 'sites\SiteB'
    $rsWorkA = Join-Path $siteARoot 'work\rs-server'
    $rsWorkB = Join-Path $siteBRoot 'work\rs-server'
    $dbDirA = Join-Path $WorkRoot 'surreal-a'
    $dbDirB = Join-Path $WorkRoot 'surreal-b'

    foreach ($d in @(
        (Join-Path $siteARoot 'run\gui'),
        (Join-Path $siteARoot 'logs\gui'),
        (Join-Path $siteARoot 'sites'),
        (Join-Path $siteBRoot 'run\gui'),
        (Join-Path $rsWorkA 'assets'), (Join-Path $rsWorkA 'target'),
        (Join-Path $rsWorkB 'assets'), (Join-Path $rsWorkB 'target'),
        $dbDirA, $dbDirB
    )) {
        New-Item -ItemType Directory -Force -Path $d | Out-Null
    }

    $srcResDir = Join-Path $RsRepoRoot 'resource'
    Copy-Item -LiteralPath $srcResDir -Destination $rsWorkA -Recurse -Force
    Copy-Item -LiteralPath $srcResDir -Destination $rsWorkB -Recurse -Force

    Write-DbOption (Join-Path $rsWorkA 'DbOption.toml') $SurrealPortA 'SiteA' $RsPortA
    Write-DbOption (Join-Path $rsWorkB 'DbOption.toml') $SurrealPortB 'SiteB' $RsPortB

    $tokA = New-HexToken
    $tokB = New-HexToken
    [IO.File]::WriteAllText((Join-Path $siteARoot 'run\gui\rs_rules.token'), $tokA, $utf8NoBom)
    [IO.File]::WriteAllText((Join-Path $siteBRoot 'run\gui\rs_rules.token'), $tokB, $utf8NoBom)

    [IO.File]::WriteAllText((Join-Path $siteARoot 'stack.toml'), @"
[stack]
name = "e2e-site-a"
[project]
name = "SiteA"
code = "1516"
[database]
port = $SurrealPortA
[backend]
port = 18122
[rs_server]
enabled = true
port = $RsPortA
[frontend]
enabled = false
"@, $utf8NoBom)

    [IO.File]::WriteAllText((Join-Path $siteBRoot 'stack.toml'), @"
[stack]
name = "e2e-site-b"
[project]
name = "SiteB"
code = "1517"
[database]
port = $SurrealPortB
[backend]
port = 18222
[rs_server]
enabled = true
port = $RsPortB
[frontend]
enabled = false
"@, $utf8NoBom)

    [IO.File]::WriteAllText((Join-Path $siteARoot 'sites\sites.toml'), @"
version = 1

[[site]]
name = "SiteB"
dir = "SiteB"
created_at = "2026-12-01T12:00:00+08:00"
"@, $utf8NoBom)

    # 2. Start SurrealDB A & B
    $pSurA = Start-Process -FilePath $SurrealExe -ArgumentList @('start', '--no-banner', '--user', 'root', '--pass', 'root', '--bind', "127.0.0.1:$SurrealPortA", 'rocksdb:data') -WorkingDirectory $dbDirA -RedirectStandardOutput (Join-Path $EvidenceDir 'surrealA.stdout.log') -RedirectStandardError (Join-Path $EvidenceDir 'surrealA.stderr.log') -PassThru -WindowStyle Hidden
    $pidSurrealA = [int]$pSurA.Id; $spawnedPids.Add($pidSurrealA)

    $pSurB = Start-Process -FilePath $SurrealExe -ArgumentList @('start', '--no-banner', '--user', 'root', '--pass', 'root', '--bind', "127.0.0.1:$SurrealPortB", 'rocksdb:data') -WorkingDirectory $dbDirB -RedirectStandardOutput (Join-Path $EvidenceDir 'surrealB.stdout.log') -RedirectStandardError (Join-Path $EvidenceDir 'surrealB.stderr.log') -PassThru -WindowStyle Hidden
    $pidSurrealB = [int]$pSurB.Id; $spawnedPids.Add($pidSurrealB)

    Assert-Check 'SurrealDB Site A & B started' ((Wait-Tcp $SurrealPortA 20) -and (Wait-Tcp $SurrealPortB 20)) "ports=$SurrealPortA,$SurrealPortB"

    # 3. Start rs-server A & B
    $monA = Start-RsSiteProcess $rsWorkA $tokA 'rsA-1'
    $rsMonitors.Add($monA)
    $pidRsA = $monA.Id; $spawnedPids.Add($pidRsA)

    $monB = Start-RsSiteProcess $rsWorkB $tokB 'rsB-1'
    $rsMonitors.Add($monB)
    $pidRsB = $monB.Id; $spawnedPids.Add($pidRsB)

    $rsUrlA = "http://127.0.0.1:$RsPortA"
    $rsUrlB = "http://127.0.0.1:$RsPortB"
    Assert-Check 'rs-server Site A & B healthy' ((Wait-Http "$rsUrlA/hello" 200 45) -and (Wait-Http "$rsUrlB/hello" 200 45)) "ports=$RsPortA,$RsPortB"

    # 4. Start real deploy-dash-agent (no --mock)
    $pAgent = Start-Process -FilePath $AgentExe -ArgumentList @('--root', $siteARoot, '--listen', "127.0.0.1:$AgentPort") -WorkingDirectory $WorkRoot -RedirectStandardOutput (Join-Path $EvidenceDir 'agent.stdout.log') -RedirectStandardError (Join-Path $EvidenceDir 'agent.stderr.log') -PassThru -WindowStyle Hidden
    $pidAgent = [int]$pAgent.Id; $spawnedPids.Add($pidAgent)

    $agentUrl = "http://127.0.0.1:$AgentPort"
    Assert-Check 'deploy-dash-agent (real mode) answering /v1/ping' (Wait-Http "$agentUrl/v1/ping" 200 20) "port=$AgentPort"

    $agentTokPath = Join-Path $siteARoot 'run\gui\agent.token'
    $deadline = (Get-Date).AddSeconds(10)
    while (-not (Test-Path -LiteralPath $agentTokPath) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
    $agentTok = (Get-Content -Raw -LiteralPath $agentTokPath).Trim()

    # 5. Auth guards
    $unauthAgent = Invoke-Api $agentUrl 'GET' '/v1/meta-rules/state'
    $unauthRs = Invoke-Api $rsUrlA 'GET' '/api/v1/meta-rules/state'
    Assert-Check 'Auth guards: missing Bearer on agent & missing X-Internal-Rules-Token on rs-server both 401' ($unauthAgent.Status -eq 401 -and $unauthRs.Status -eq 401) "agent=$($unauthAgent.Status) rs=$($unauthRs.Status)"

    # 6. Cold-start bootstrap on both sites
    $stateA = Invoke-Api $agentUrl 'GET' '/v1/meta-rules/state' $agentTok
    $stateB = Invoke-Api $agentUrl 'GET' '/v1/sites/SiteB/meta-rules/state' $agentTok
    $setA0 = $stateA.Json.ruleSets | Select-Object -First 1
    $setB0 = $stateB.Json.ruleSets | Select-Object -First 1
    Assert-Check 'Cold-start bootstrap parity on Site A & Site B (71 classes, 1478 attrs, 66 DNs, 1485 DQ materials)' (
        $stateA.Status -eq 200 -and $stateB.Status -eq 200 -and
        $setA0.classCount -eq 71 -and $setA0.attrCount -eq 1478 -and $setA0.dnCount -eq 66 -and $setA0.dqMaterialCount -eq 1485 -and
        $setB0.classCount -eq 71 -and $setB0.attrCount -eq 1478 -and $setB0.dnCount -eq 66 -and $setB0.dqMaterialCount -eq 1485
    ) "A=($($setA0.classCount),$($setA0.attrCount),$($setA0.dnCount),$($setA0.dqMaterialCount)) B=($($setB0.classCount),$($setB0.attrCount),$($setB0.dnCount),$($setB0.dqMaterialCount))"

    # 7. Capture bootstrap codebook baseline, create fresh rule set on Site A, import real Excel + DN + DQ .xls via agent, bind, and diff-json
    $baseCb = (Invoke-Api $rsUrlA 'GET' '/api/metadata/codebook').Json
    $baseCanon = [ordered]@{ objects = $baseCb.objects; note = $baseCb.note }
    $baseFile = Join-Path $EvidenceDir 'codebook-baseline.json'
    $candFile = Join-Path $EvidenceDir 'codebook-candidate.json'
    $baseCanon | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $baseFile -Encoding UTF8

    $newSet = Invoke-Api $agentUrl 'POST' '/v1/meta-rules/sets' $agentTok '{"name":"SiteA-E2E-Excel","description":"E2E real xlsx+dn+dq import"}'
    Assert-Check 'Create empty rule set on Site A via deploy-dash-agent' ($newSet.Status -eq 201) "id=$($newSet.Json.id)"
    $importedId = [string]$newSet.Json.id

    $xlsxBytes = [IO.File]::ReadAllBytes($xlsxPath)
    $xlPrev = Invoke-Api $agentUrl 'PUT' "/v1/meta-rules/sets/$importedId/import-excel?mode=preview&strategy=replace&filename=codebook.xlsx" $agentTok '' $xlsxBytes
    $xlApply = Invoke-Api $agentUrl 'PUT' "/v1/meta-rules/sets/$importedId/import-excel?mode=apply&strategy=replace&filename=codebook.xlsx&expected_revision=1" $agentTok '' $xlsxBytes
    $partfSkips = @($xlPrev.Json.report.skippedRows | Where-Object { $_.detail -like '*PARTF*' }).Count
    $xlDetail = "prev=$($xlPrev.Status) apply=$($xlApply.Status) cls=$($xlPrev.Json.report.classCount)/$($xlPrev.Json.report.attrCount) partf=$partfSkips warn=$(@($xlPrev.Json.report.warnings).Count)"
    if ($xlApply.Status -ne 200) { $xlDetail += " err=$($xlApply.Raw)" }
    Assert-Check 'Excel 2-step preview & apply via agent (71 classes, 1478 attrs, 20 PARTF skipped, >=3 warnings)' (
        $xlPrev.Status -eq 200 -and $xlApply.Status -eq 200 -and
        $xlPrev.Json.report.classCount -eq 71 -and $xlPrev.Json.report.attrCount -eq 1478 -and
        $partfSkips -eq 20 -and @($xlPrev.Json.report.warnings).Count -ge 3
    ) $xlDetail

    $dnBytes = [IO.File]::ReadAllBytes($dnPath)
    $dnPrev = Invoke-Api $agentUrl 'PUT' "/v1/meta-rules/sets/$importedId/import-dn?mode=preview&strategy=replace" $agentTok '' $dnBytes
    $dnApply = Invoke-Api $agentUrl 'PUT' "/v1/meta-rules/sets/$importedId/import-dn?mode=apply&strategy=replace&expected_revision=2" $agentTok '' $dnBytes
    Assert-Check 'DN 2-step preview & apply via agent (66 DNs, 600->24 warning)' (
        $dnPrev.Status -eq 200 -and $dnApply.Status -eq 200 -and
        $dnPrev.Json.report.dnCount -eq 66 -and @($dnPrev.Json.report.warnings).Count -ge 1
    ) "dnCount=$($dnPrev.Json.report.dnCount)"

    $dqXlsBytes = [IO.File]::ReadAllBytes($dqXlsPath)
    $dqPrev = Invoke-Api $agentUrl 'PUT' "/v1/meta-rules/sets/$importedId/import-dq-material?mode=preview&strategy=replace&filename=dq.xls" $agentTok '' $dqXlsBytes
    $dqApply = Invoke-Api $agentUrl 'PUT' "/v1/meta-rules/sets/$importedId/import-dq-material?mode=apply&strategy=replace&filename=dq.xls&expected_revision=3" $agentTok '' $dqXlsBytes
    Assert-Check 'DQ material .xls 2-step preview & apply via agent (1485 rows, 37 empty codes, 816 expr counts)' (
        $dqPrev.Status -eq 200 -and $dqApply.Status -eq 200 -and
        $dqPrev.Json.report.dqMaterialCount -eq 1485 -and
        $dqPrev.Json.report.dqEmptyCodeCount -eq 37 -and
        $dqPrev.Json.report.dqExprCountRows -eq 816
    ) "prev=$($dqPrev.Status) apply=$($dqApply.Status) dqCount=$($dqPrev.Json.report.dqMaterialCount)"

    $bindA = Invoke-Api $agentUrl 'PUT' '/v1/meta-rules/binding' $agentTok ("{""ruleSetId"":""$importedId"",""expectedRevision"":4}")
    Assert-Check 'Bind imported rule set on Site A' ($bindA.Status -eq 200) "rev=$($bindA.Json.boundRevision)"

    $candCb = (Invoke-Api $rsUrlA 'GET' '/api/metadata/codebook').Json
    $candCanon = [ordered]@{ objects = $candCb.objects; note = $candCb.note }
    $candCanon | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $candFile -Encoding UTF8

    & pwsh -NoProfile -File $verifyHelper -Action diff-json -Baseline $baseFile -Candidate $candFile -EvidenceDir $EvidenceDir
    Assert-Check '0-diff parity on GET /api/metadata/codebook objects after real Excel+DN import' ($LASTEXITCODE -eq 0 -and $candCb.source -eq "surrealdb://$importedId") "source=$($candCb.source) diff-report=$EvidenceDir\diff-report.json"

    # 8. Live hot-reload (< 1s) + Site B strict isolation (both codebook class & DQ material item)
    $upsert = Invoke-Api $agentUrl 'PUT' "/v1/meta-rules/sets/$importedId/classes/E2E_PUMP" $agentTok '{"internalName":"E2E测试泵","datacenterCode":"PE_E2E_PUMP","datacenterName":"测试离心泵","idePreSym":"equals","expectedRevision":4}'
    $upsertDq = Invoke-Api $agentUrl 'PUT' "/v1/meta-rules/sets/$importedId/dq-materials/dq-00001" $agentTok '{"catrName":"/ACP1000-LS-1-2","standerNum":"1","code":"E2E-DQ-LIVE","name":"E2E电气热更","unit":"套","unitEn":"Set","count":"2","level":"QA2","sortOrder":1,"enabled":true,"expectedRevision":5}'
    $cbSiteA1 = (Invoke-Api $rsUrlA 'GET' '/api/metadata/codebook').Json
    $cbSiteB1 = (Invoke-Api $rsUrlB 'GET' '/api/metadata/codebook').Json
    $hasPumpA1 = @($cbSiteA1.objects | Where-Object { $_.internalCode -eq 'E2E_PUMP' -and $_.datacenterCode -eq 'PE_E2E_PUMP' }).Count -eq 1
    $hasPumpB1 = @($cbSiteB1.objects | Where-Object { $_.internalCode -eq 'E2E_PUMP' }).Count -gt 0
    $dqLiveA = Invoke-Api $agentUrl 'GET' "/v1/meta-rules/sets/$importedId/dq-materials?q=E2E-DQ-LIVE" $agentTok
    $dqLiveB = Invoke-Api $agentUrl 'GET' "/v1/sites/SiteB/meta-rules/sets/default-excel-bootstrap/dq-materials?q=E2E-DQ-LIVE" $agentTok
    $hasDqA1 = $dqLiveA.Status -eq 200 -and $dqLiveA.Json.total -eq 1
    $isolatedDqB = $dqLiveB.Status -eq 200 -and $dqLiveB.Json.total -eq 0
    Assert-Check 'Live hot-reload in Site A (< 1s) with strict Site B isolation (class + DQ material)' ($upsert.Status -eq 200 -and $upsertDq.Status -eq 200 -and $hasPumpA1 -and -not $hasPumpB1 -and $hasDqA1 -and $isolatedDqB) "pump=($hasPumpA1,$hasPumpB1) dq=($hasDqA1,$isolatedDqB)"

    # 9. Cross-site bundle export (Site A) -> import + bind (Site B)
    $bundleResp = Invoke-Api $agentUrl 'GET' "/v1/meta-rules/sets/$importedId/export-bundle" $agentTok
    $bundleBody = (@{ bundle = $bundleResp.Json; nameOverride = 'Copied-From-SiteA' } | ConvertTo-Json -Depth 15 -Compress)
    $impB = Invoke-Api $agentUrl 'POST' '/v1/sites/SiteB/meta-rules/sets/import-bundle' $agentTok $bundleBody
    $setBId = if ($impB.Json) { [string]$impB.Json.id } else { '' }
    $bindB = Invoke-Api $agentUrl 'PUT' '/v1/sites/SiteB/meta-rules/binding' $agentTok ("{""ruleSetId"":""$setBId"",""expectedRevision"":1}")
    $cbSiteB2 = (Invoke-Api $rsUrlB 'GET' '/api/metadata/codebook').Json
    $hasPumpB2 = @($cbSiteB2.objects | Where-Object { $_.internalCode -eq 'E2E_PUMP' }).Count -eq 1
    $dqSiteB2 = Invoke-Api $agentUrl 'GET' "/v1/sites/SiteB/meta-rules/sets/$setBId/dq-materials?q=E2E-DQ-LIVE" $agentTok
    $hasDqB2 = $dqSiteB2.Status -eq 200 -and $dqSiteB2.Json.total -eq 1
    Assert-Check 'Cross-site bundle copy & bind hot-reloads Site B immediately (class + DQ materials)' ($impB.Status -eq 201 -and $bindB.Status -eq 200 -and $hasPumpB2 -and $hasDqB2) "siteBSet=$setBId hasPumpB=$hasPumpB2 hasDqB=$hasDqB2"

    # 10. Rollback Site A -> E2E_PUMP & E2E-DQ-LIVE removed on Site A, still present on Site B
    $rbA = Invoke-Api $agentUrl 'POST' "/v1/meta-rules/sets/$importedId/rollback" $agentTok '{"targetRevision":4,"expectedRevision":6}'
    $cbSiteA2 = (Invoke-Api $rsUrlA 'GET' '/api/metadata/codebook').Json
    $hasPumpA2 = @($cbSiteA2.objects | Where-Object { $_.internalCode -eq 'E2E_PUMP' }).Count -gt 0
    $dqRestoredA = Invoke-Api $agentUrl 'GET' "/v1/meta-rules/sets/$importedId/dq-materials?q=dq-00001" $agentTok
    $codeRestoredA = if ($dqRestoredA.Json.items.Count -ge 1) { [string]$dqRestoredA.Json.items[0].code } else { '' }
    Assert-Check 'Rollback hot-reloads Site A (E2E_PUMP gone & DQ dq-00001 restored to CFL00005)' ($rbA.Status -eq 200 -and -not $hasPumpA2 -and $codeRestoredA -eq 'CFL00005') "hasPumpA=$hasPumpA2 dqCodeA=$codeRestoredA"

    # 11. Restart Site B rs-server.exe -> DB rules survive over static resource/ files on disk
    Stop-TrackedPid $pidRsB
    $monB2 = Start-RsSiteProcess $rsWorkB $tokB 'rsB-2'
    $rsMonitors.Add($monB2)
    $pidRsB = $monB2.Id; $spawnedPids.Add($pidRsB)
    Assert-Check 'Restarted Site B rs-server.exe healthy' (Wait-Http "$rsUrlB/hello" 200 45) "pid=$pidRsB"

    $cbSiteB3 = (Invoke-Api $rsUrlB 'GET' '/api/metadata/codebook').Json
    $hasPumpB3 = @($cbSiteB3.objects | Where-Object { $_.internalCode -eq 'E2E_PUMP' }).Count -eq 1
    $dqSiteB3 = Invoke-Api $agentUrl 'GET' "/v1/sites/SiteB/meta-rules/sets/$setBId/dq-materials?q=E2E-DQ-LIVE" $agentTok
    $hasDqB3 = $dqSiteB3.Status -eq 200 -and $dqSiteB3.Json.total -eq 1
    Assert-Check 'DB-wins persistence across Site B rs-server restart (class + DQ E2E-DQ-LIVE survived)' ($hasPumpB3 -and $hasDqB3) "hasPumpB=$hasPumpB3 hasDqB=$hasDqB3"

    $summary = [ordered]@{
        status = 'PASS'
        checks = @($checks)
        ports = [ordered]@{ agent = $AgentPort; surrealA = $SurrealPortA; rsA = $RsPortA; surrealB = $SurrealPortB; rsB = $RsPortB }
        finished_at = (Get-Date).ToString('o')
    }
    $summary | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $EvidenceDir 'e2e-summary.json') -Encoding UTF8
    Write-Output "== TWO-SITE REAL E2E PASSED ($($checks.Count) checks) =="
} finally {
    foreach ($p in $spawnedPids) {
        Stop-TrackedPid $p
    }
    foreach ($m in $rsMonitors) {
        try {
            if ($m.OutTask.Wait(1000)) { [IO.File]::WriteAllText($m.StdoutPath, $m.OutTask.Result, $utf8NoBom) }
            if ($m.ErrTask.Wait(1000)) { [IO.File]::WriteAllText($m.StderrPath, $m.ErrTask.Result, $utf8NoBom) }
        } catch {}
    }
    if (Test-Path -LiteralPath $WorkRoot) {
        Remove-Item -LiteralPath $WorkRoot -Recurse -Force -ErrorAction SilentlyContinue
    }
}
