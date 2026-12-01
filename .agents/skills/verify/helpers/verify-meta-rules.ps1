#requires -Version 7
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('launch', 'doctor', 'webcheck', 'diff-json', 'teardown')]
    [string]$Action,

    [ValidateSet('mock', 'real')]
    [string]$Mode = 'mock',

    [string]$RunId = 'smoke',
    [int]$AgentPort = 18695,
    [int]$SurrealPort = 18009,
    [int]$RsPort = 19098,
    [string]$WorkRoot = '',
    [string]$EvidenceDir = '',
    [string]$StateFile = '',
    [string]$AgentExe = '',
    [string]$RsServerExe = '',
    [string]$SurrealExe = '',
    [string]$Baseline = '',
    [string]$Candidate = ''
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..\..'))
$dashDir = Join-Path $repoRoot 'tools\deploy-dash'
if (-not $WorkRoot) { $WorkRoot = Join-Path $repoRoot "output\verify-work\$RunId" }
if (-not $EvidenceDir) { $EvidenceDir = Join-Path $repoRoot "output\verify-evidence\$RunId" }
if (-not $StateFile) { $StateFile = Join-Path $WorkRoot 'state.json' }
if (-not $AgentExe) { $AgentExe = Join-Path $dashDir 'target\debug\deploy-dash-agent.exe' }
if (-not $SurrealExe) { $SurrealExe = Join-Path $repoRoot 'bin\surreal.exe' }

function Test-PortFree([int]$Port) {
    $listener = $null
    try {
        $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, $Port)
        $listener.Start()
        return $true
    } catch {
        return $false
    } finally {
        if ($listener) { $listener.Stop() }
    }
}

function Wait-Http200([string]$Url, [int]$TimeoutSec = 20) {
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        try {
            $resp = Invoke-WebRequest -Uri $Url -Method GET -UseBasicParsing -TimeoutSec 2 -SkipHttpErrorCheck
            if ([int]$resp.StatusCode -eq 200) { return $true }
        } catch {
        }
        Start-Sleep -Milliseconds 250
    }
    return $false
}

function Read-State([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) {
        throw "StateFile not found: $Path"
    }
    Get-Content -Raw -LiteralPath $Path | ConvertFrom-Json
}

function Compare-JsonCanonical($Left, $Right, [string]$Path, [System.Collections.Generic.List[string]]$Diffs) {
    if ($null -eq $Left -and $null -eq $Right) { return }
    if ($null -eq $Left -or $null -eq $Right) {
        $Diffs.Add("$Path : null mismatch (left=$($null -eq $Left), right=$($null -eq $Right))")
        return
    }
    $leftIsMap = $Left -is [System.Collections.IDictionary] -or $Left -is [PSCustomObject]
    $rightIsMap = $Right -is [System.Collections.IDictionary] -or $Right -is [PSCustomObject]
    if ($leftIsMap -and $rightIsMap) {
        $lKeys = @($Left.PSObject.Properties.Name | Sort-Object)
        $rKeys = @($Right.PSObject.Properties.Name | Sort-Object)
        $allKeys = @($lKeys + $rKeys | Select-Object -Unique | Sort-Object)
        foreach ($k in $allKeys) {
            $hasL = $lKeys -contains $k
            $hasR = $rKeys -contains $k
            if (-not $hasL -or -not $hasR) {
                $Diffs.Add("$Path.$k : key presence mismatch (left=$hasL, right=$hasR)")
                continue
            }
            Compare-JsonCanonical $Left.$k $Right.$k "$Path.$k" $Diffs
        }
        return
    }
    $leftIsList = ($Left -is [System.Collections.IList]) -and -not ($Left -is [string])
    $rightIsList = ($Right -is [System.Collections.IList]) -and -not ($Right -is [string])
    if ($leftIsList -and $rightIsList) {
        if ($Left.Count -ne $Right.Count) {
            $Diffs.Add("$Path : array len mismatch ($($Left.Count) vs $($Right.Count))")
            return
        }
        for ($i = 0; $i -lt $Left.Count; $i++) {
            Compare-JsonCanonical $Left[$i] $Right[$i] "$Path[$i]" $Diffs
        }
        return
    }
    if ("$Left" -ne "$Right") {
        $Diffs.Add("$Path : '$Left' != '$Right'")
    }
}

switch ($Action) {
    'launch' {
        if (-not (Test-Path -LiteralPath $AgentExe)) {
            throw "deploy-dash-agent.exe not found at $AgentExe"
        }
        if (-not (Test-PortFree $AgentPort)) {
            throw "Port $AgentPort is already bound. Refusing to kill unknown process."
        }
        New-Item -ItemType Directory -Force -Path $WorkRoot | Out-Null
        New-Item -ItemType Directory -Force -Path $EvidenceDir | Out-Null

        $pids = [System.Collections.Generic.List[int]]::new()
        $mockRoot = Join-Path $WorkRoot 'mock'

        if ($Mode -eq 'mock') {
            $mockScript = Join-Path $dashDir 'tests\mock-root.ps1'
            & pwsh -NoProfile -File $mockScript -Root $mockRoot -ExeDir (Split-Path -Parent $AgentExe)
            if ($LASTEXITCODE -ne 0) { throw "mock-root.ps1 failed with $LASTEXITCODE" }

            $stdoutLog = Join-Path $WorkRoot 'agent.stdout.log'
            $stderrLog = Join-Path $WorkRoot 'agent.stderr.log'
            $proc = Start-Process -FilePath $AgentExe -ArgumentList @(
                '--root', $mockRoot,
                '--listen', "127.0.0.1:$AgentPort",
                '--mock'
            ) -WorkingDirectory $WorkRoot -RedirectStandardOutput $stdoutLog -RedirectStandardError $stderrLog -PassThru -WindowStyle Hidden
            $pids.Add([int]$proc.Id)

            if (-not (Wait-Http200 "http://127.0.0.1:$AgentPort/v1/ping" 15)) {
                Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
                throw "deploy-dash-agent failed to answer /v1/ping on port $AgentPort"
            }
        } else {
            if (-not (Test-PortFree $SurrealPort)) { throw "Port $SurrealPort is already bound." }
            if (-not (Test-PortFree $RsPort)) { throw "Port $RsPort is already bound." }
            if (-not $RsServerExe -or -not (Test-Path -LiteralPath $RsServerExe)) {
                throw "Real mode requires -RsServerExe pointing to rs-server.exe"
            }
            if (-not (Test-Path -LiteralPath $SurrealExe)) {
                throw "surreal.exe not found at $SurrealExe"
            }
            throw "Real mode single-command launch is implemented after PR-3/PR-4 wiring; use mock mode or explicit stack scripts."
        }

        $state = [ordered]@{
            run_id = $RunId
            mode = $Mode
            pids = @($pids)
            agent_port = $AgentPort
            surreal_port = $SurrealPort
            rs_port = $RsPort
            work_root = $WorkRoot
            mock_root = $mockRoot
            evidence_dir = $EvidenceDir
            started_at = (Get-Date).ToString('o')
        }
        $state | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $StateFile -Encoding UTF8
        Write-Output "LAUNCH_OK run_id=$RunId mode=$Mode agent_port=$AgentPort pids=$($pids -join ',') state=$StateFile"
    }

    'doctor' {
        $st = Read-State $StateFile
        New-Item -ItemType Directory -Force -Path $st.evidence_dir | Out-Null

        $alive = @()
        foreach ($p in $st.pids) {
            $proc = Get-Process -Id ([int]$p) -ErrorAction SilentlyContinue
            if (-not $proc) { throw "Tracked PID $p is not running" }
            $alive += [int]$p
        }

        $base = "http://127.0.0.1:$($st.agent_port)"
        $ping = Invoke-WebRequest -Uri "$base/v1/ping" -Method GET -UseBasicParsing -TimeoutSec 5 -SkipHttpErrorCheck
        if ([int]$ping.StatusCode -ne 200) { throw "/v1/ping returned $($ping.StatusCode)" }

        $tokFile = Join-Path $st.mock_root 'run\gui\agent.token'
        if (-not (Test-Path -LiteralPath $tokFile)) { throw "Missing token file: $tokFile" }
        $tok = (Get-Content -Raw -LiteralPath $tokFile).Trim()
        $infoResp = Invoke-WebRequest -Uri "$base/v1/info" -Headers @{ Authorization = "Bearer $tok" } -Method GET -UseBasicParsing -TimeoutSec 5 -SkipHttpErrorCheck
        if ([int]$infoResp.StatusCode -ne 200) { throw "/v1/info returned $($infoResp.StatusCode)" }
        $infoJson = $infoResp.Content | ConvertFrom-Json

        $report = [ordered]@{
            status = 'OK'
            run_id = $st.run_id
            mode = $st.mode
            alive_pids = $alive
            agent_port = $st.agent_port
            backend = $infoJson.backend
            mock = $infoJson.mock
            checked_at = (Get-Date).ToString('o')
        }
        $doctorPath = Join-Path $st.evidence_dir 'doctor.json'
        $report | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $doctorPath -Encoding UTF8
        Write-Output "OK run_id=$($st.run_id) pids=$($alive -join ',') port=$($st.agent_port) backend=$($infoJson.backend) evidence=$doctorPath"
    }

    'webcheck' {
        $st = Read-State $StateFile
        New-Item -ItemType Directory -Force -Path $st.evidence_dir | Out-Null
        $webcheckScript = Join-Path $dashDir 'tests\webcheck.ps1'
        $logPath = Join-Path $st.evidence_dir 'webcheck.log'
        & pwsh -NoProfile -File $webcheckScript -Port ([int]$st.agent_port) -Root $st.mock_root | Tee-Object -FilePath $logPath
        $code = $LASTEXITCODE
        if ($code -ne 0) { throw "webcheck.ps1 exited with code $code (log: $logPath)" }
        Write-Output "WEBCHECK_OK log=$logPath"
    }

    'diff-json' {
        if (-not (Test-Path -LiteralPath $Baseline)) { throw "Baseline not found: $Baseline" }
        if (-not (Test-Path -LiteralPath $Candidate)) { throw "Candidate not found: $Candidate" }
        New-Item -ItemType Directory -Force -Path $EvidenceDir | Out-Null

        $left = Get-Content -Raw -LiteralPath $Baseline | ConvertFrom-Json
        $right = Get-Content -Raw -LiteralPath $Candidate | ConvertFrom-Json
        $diffs = [System.Collections.Generic.List[string]]::new()
        Compare-JsonCanonical $left $right '$' $diffs

        $diffReport = [ordered]@{
            baseline = $Baseline
            candidate = $Candidate
            diff_count = $diffs.Count
            diffs = @($diffs)
            checked_at = (Get-Date).ToString('o')
        }
        $outPath = Join-Path $EvidenceDir 'diff-report.json'
        $diffReport | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath $outPath -Encoding UTF8
        if ($diffs.Count -gt 0) {
            Write-Output "DIFF_FAIL count=$($diffs.Count) report=$outPath"
            exit 1
        }
        Write-Output "DIFF_OK count=0 report=$outPath"
    }

    'teardown' {
        $st = Read-State $StateFile
        foreach ($p in $st.pids) {
            $proc = Get-Process -Id ([int]$p) -ErrorAction SilentlyContinue
            if ($proc) {
                Stop-Process -Id ([int]$p) -Force -ErrorAction SilentlyContinue
                $proc.WaitForExit(5000) | Out-Null
            }
        }
        if (Test-Path -LiteralPath $st.work_root) {
            Remove-Item -LiteralPath $st.work_root -Recurse -Force
        }
        $surviving = @()
        if (Test-Path -LiteralPath $st.evidence_dir) {
            $surviving = @(Get-ChildItem -LiteralPath $st.evidence_dir -File -Recurse | Select-Object -ExpandProperty FullName)
        }
        Write-Output "TEARDOWN_OK work_removed=$($st.work_root) surviving_evidence=$($surviving.Count)"
        foreach ($f in $surviving) { Write-Output "EVIDENCE: $f" }
    }
}
