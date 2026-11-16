param(
    [Parameter(Mandatory = $true)][string]$Root
)
$ErrorActionPreference = 'Stop'
$rootPath = [System.IO.Path]::GetFullPath($Root).TrimEnd('\')
$normRoot = $rootPath.ToLowerInvariant()

$exe = Join-Path $rootPath 'deploy-dash-agent.exe'
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    $alt = Join-Path $rootPath 'agent\deploy-dash-agent.exe'
    if (Test-Path -LiteralPath $alt -PathType Leaf) { $exe = $alt }
}
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw "deploy-dash-agent.exe not found under $rootPath"
}

$cfgPath = Join-Path $rootPath 'run\gui\agent.toml'
$bindHost = '127.0.0.1'
$port = 8600
if (Test-Path -LiteralPath $cfgPath -PathType Leaf) {
    $txt = [System.IO.File]::ReadAllText($cfgPath, [System.Text.Encoding]::UTF8)
    if ($txt -match '(?m)^\s*listen\s*=\s*"([^"]+)"') {
        $lp = $Matches[1].Trim()
        if ($lp -match '^([^:]+):(\d+)$') {
            $bindHost = $Matches[1]
            $port = [int]$Matches[2]
        }
    }
}
$connHost = if ($bindHost -eq '0.0.0.0' -or $bindHost -eq '::') { '127.0.0.1' } else { $bindHost }

function Get-LocalHttp([string]$url) {
    $req = [System.Net.HttpWebRequest]::Create($url)
    $req.Method = 'GET'
    $req.Proxy = $null
    $req.Timeout = 1500
    $resp = $req.GetResponse()
    try {
        $sr = New-Object System.IO.StreamReader($resp.GetResponseStream(), [System.Text.Encoding]::UTF8)
        try { return $sr.ReadToEnd() } finally { $sr.Dispose() }
    } finally { $resp.Close() }
}

$listening = New-Object 'System.Collections.Generic.HashSet[int]'
foreach ($ep in [System.Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners()) {
    [void]$listening.Add([int]$ep.Port)
}

function Test-AgentPort([int]$p) {
    if (-not $listening.Contains($p)) {
        try {
            $l = New-Object System.Net.Sockets.TcpListener([System.Net.IPAddress]::Loopback, $p)
            $l.Start(); $l.Stop()
            return 'free'
        } catch {
            return 'busy'
        }
    }
    try {
        $body = Get-LocalHttp ("http://{0}:{1}/v1/info" -f $connHost, $p)
        $j = $body | ConvertFrom-Json
        $rNorm = ([string]$j.root).TrimEnd('\').ToLowerInvariant()
        if ($rNorm -eq $normRoot) { return 'same' }
        return 'other'
    } catch {
        return 'other'
    }
}

$state = Test-AgentPort $port
if ($state -ne 'same') {
    if ($state -ne 'free') {
        $picked = 0
        for ($cand = 8600; $cand -le 8650; $cand++) {
            $st = Test-AgentPort $cand
            if ($st -eq 'same') { $port = $cand; $state = 'same'; $picked = $cand; break }
            if ($st -eq 'free' -and $picked -eq 0) { $picked = $cand; break }
        }
        if ($state -ne 'same') {
            if ($picked -eq 0) { throw 'No free TCP port in 8600..8650 for deploy-dash-agent' }
            $port = $picked
        }
    }
    if ($state -ne 'same') {
        $logDir = Join-Path $rootPath 'logs\gui'
        [void][System.IO.Directory]::CreateDirectory($logDir)
        $outLog = Join-Path $logDir 'agent-launcher.out.log'
        $errLog = Join-Path $logDir 'agent-launcher.err.log'
        $listenArg = "{0}:{1}" -f $bindHost, $port
        Start-Process -FilePath $exe -WorkingDirectory $rootPath `
            -ArgumentList @('--root', $rootPath, '--listen', $listenArg, '--no-auth') `
            -WindowStyle Hidden -RedirectStandardOutput $outLog -RedirectStandardError $errLog | Out-Null

        $ready = $false
        for ($i = 0; $i -lt 75; $i++) {
            try {
                $null = Get-LocalHttp ("http://{0}:{1}/v1/ping" -f $connHost, $port)
                $ready = $true
                break
            } catch { }
            Start-Sleep -Milliseconds 200
        }
        if (-not $ready) {
            $errTxt = if (Test-Path -LiteralPath $errLog) { Get-Content -LiteralPath $errLog -Raw -ErrorAction SilentlyContinue } else { '' }
            throw ("deploy-dash-agent failed to start on port {0}. {1}" -f $port, $errTxt)
        }
    }
}

$url = "http://{0}:{1}/" -f $connHost, $port
$tokPath = Join-Path $rootPath 'run\gui\agent.token'
$tok = if (Test-Path -LiteralPath $tokPath) { ([System.IO.File]::ReadAllText($tokPath, [System.Text.Encoding]::UTF8)).Trim() } else { '' }
Write-Host '============================================================'
Write-Host '  AIOS Deploy Control Panel (Web Dashboard)'
Write-Host ("  Root:  {0}" -f $rootPath)
Write-Host ("  URL:   {0}" -f $url)
if ($tok) { Write-Host ("  Token: {0}" -f $tok) }
Write-Host '  CLI:   stack.cmd up / down / status'
Write-Host '============================================================'
Start-Process $url | Out-Null
