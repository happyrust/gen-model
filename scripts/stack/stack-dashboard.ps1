param(
    [Parameter(Mandatory = $true)][string]$Root,
    [switch]$RestartAgent,
    [switch]$NoAuth,
    [switch]$LocalDefault,
    [switch]$NoOpen
)
$ErrorActionPreference = 'Stop'
$rootPath = [System.IO.Path]::GetFullPath($Root).TrimEnd('\')
$normRoot = $rootPath.ToLowerInvariant()

$exe = ''
foreach ($rel in @('deploy-dash-agent.exe', 'agent\deploy-dash-agent.exe', 'tools\deploy-dash-agent.exe', 'bin\deploy-dash-agent.exe')) {
    $cand = Join-Path $rootPath $rel
    if (Test-Path -LiteralPath $cand -PathType Leaf) {
        $exe = $cand
        break
    }
}
if (-not $exe) {
    $realToml = Join-Path $rootPath 'deploy-dash.real.toml'
    if (-not (Test-Path -LiteralPath $realToml -PathType Leaf)) {
        throw "deploy-dash-agent.exe not found under $rootPath"
    }
    throw "deploy-dash-agent.exe not found under $rootPath"
}

function Format-HostPort([string]$h, [int]$p) {
    $clean = $h.Trim().TrimStart('[').TrimEnd(']')
    if ($clean.Contains(':')) { return "[{0}]:{1}" -f $clean, $p }
    return "{0}:{1}" -f $clean, $p
}

function Get-ProbeBindAddress([string]$h) {
    $c = $h.Trim().TrimStart('[').TrimEnd(']')
    if ($c -eq '0.0.0.0') { return [System.Net.IPAddress]::Any }
    if ($c -eq '::') { return [System.Net.IPAddress]::IPv6Any }
    if ($c -eq '::1') { return [System.Net.IPAddress]::IPv6Loopback }
    $parsed = $null
    if ([System.Net.IPAddress]::TryParse($c, [ref]$parsed)) { return $parsed }
    return [System.Net.IPAddress]::Loopback
}

function Test-VirtualLanAdapter([string]$Name, [string]$Description, [bool]$IsVirtual, [bool]$IsHardware) {
    if ($IsVirtual -or (-not $IsHardware)) { return $true }
    $text = "$Name $Description"
    return ($text -match '(?i)vEthernet|Hyper-V|WSL|Docker|VMware|VirtualBox|Loopback|Tunnel|\bTUN\b|\bTAP\b|WireGuard|Tailscale|ZeroTier|Clash|sing-tun|Mihomo|Wintun|Radmin|Hamachi|VPN')
}

function Select-PreferredLanIp($Candidates) {
    $valid = New-Object System.Collections.ArrayList
    foreach ($c in @($Candidates)) {
        if ($null -eq $c) { continue }
        $ip = [string]$c.Ip
        if (-not $ip -or $ip -eq '0.0.0.0' -or $ip -like '127.*' -or $ip -like '169.254.*') { continue }
        $isVert = Test-VirtualLanAdapter ([string]$c.Name) ([string]$c.Description) ([bool]$c.IsVirtual) ([bool]$c.IsHardware)
        if ($isVert) { continue }
        $isPrivateLan = ($ip -match '^192\.168\.' -or $ip -match '^10\.' -or $ip -match '^172\.(1[6-9]|2[0-9]|3[01])\.')
        $hasDefault = [bool]$c.HasDefaultRoute
        $tier = if ($hasDefault) { 0 } elseif ($isPrivateLan) { 1 } else { 2 }
        [void]$valid.Add([PSCustomObject]@{
            Ip           = $ip
            Tier         = $tier
            IsPrivateLan = $isPrivateLan
            Metric       = [int]$c.Metric
        })
    }
    if ($valid.Count -eq 0) { return $null }
    $picked = @($valid | Sort-Object `
        @{ Expression = { $_.Tier } }, `
        @{ Expression = { $_.Metric } }, `
        @{ Expression = { if ($_.IsPrivateLan) { 0 } else { 1 } } }, `
        @{ Expression = { $_.Ip } }) | Select-Object -First 1
    return $picked.Ip
}

function Get-LocalLanIp {
    try {
        if (Get-Command Get-NetAdapter -ErrorAction SilentlyContinue) {
            $adapters = @{}
            foreach ($ad in @(Get-NetAdapter -ErrorAction SilentlyContinue | Where-Object { $_.Status -eq 'Up' })) {
                $adapters[[int]$ad.ifIndex] = $ad
            }
            $defaultRoutes = @{}
            foreach ($rt in @(Get-NetRoute -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue)) {
                $idx = [int]$rt.InterfaceIndex
                $rm = if ($null -ne $rt.RouteMetric) { [int]$rt.RouteMetric } else { 0 }
                $im = if ($null -ne $rt.InterfaceMetric) { [int]$rt.InterfaceMetric } else { 0 }
                $totalMetric = $rm + $im
                if (-not $defaultRoutes.ContainsKey($idx) -or $totalMetric -lt $defaultRoutes[$idx]) {
                    $defaultRoutes[$idx] = $totalMetric
                }
            }
            $candidates = New-Object System.Collections.ArrayList
            foreach ($addr in @(Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue)) {
                $idx = [int]$addr.InterfaceIndex
                if (-not $adapters.ContainsKey($idx)) { continue }
                $ad = $adapters[$idx]
                $hasDefault = $defaultRoutes.ContainsKey($idx)
                $metric = if ($hasDefault) { [int]$defaultRoutes[$idx] } else { [int]::MaxValue }
                [void]$candidates.Add([PSCustomObject]@{
                    Ip              = [string]$addr.IPAddress
                    Name            = [string]$ad.Name
                    Description     = [string]$ad.InterfaceDescription
                    IsVirtual       = [bool]$ad.Virtual
                    IsHardware      = [bool]$ad.HardwareInterface
                    HasDefaultRoute = $hasDefault
                    Metric          = $metric
                })
            }
            $picked = Select-PreferredLanIp $candidates
            if ($picked) { return $picked }
        }
        foreach ($probe in @('192.168.1.1', '10.0.0.1', '192.0.2.1')) {
            $udp = New-Object System.Net.Sockets.UdpClient
            try {
                $udp.Connect($probe, 80)
                $ep = [System.Net.IPEndPoint]$udp.Client.LocalEndPoint
                $ip = $ep.Address.ToString()
                if ($ip -and $ip -ne '0.0.0.0' -and $ip -notlike '127.*' -and $ip -notlike '169.254.*') { return $ip }
            } catch { } finally { $udp.Dispose() }
        }
        foreach ($address in [System.Net.Dns]::GetHostAddresses([Environment]::MachineName)) {
            if ($address.AddressFamily -ne [System.Net.Sockets.AddressFamily]::InterNetwork) { continue }
            $text = $address.ToString()
            if ($text -like '127.*' -or $text -like '169.254.*' -or $text -eq '0.0.0.0') { continue }
            return $text
        }
    } catch { }
    return '127.0.0.1'
}
$cfgPath = Join-Path $rootPath 'run\gui\agent.toml'
$bindHost = '0.0.0.0'
if ($LocalDefault) { $bindHost = [System.Net.IPAddress]::Loopback.IPAddressToString }
$port = 8600
if (Test-Path -LiteralPath $cfgPath -PathType Leaf) {
    $txt = [System.IO.File]::ReadAllText($cfgPath, [System.Text.Encoding]::UTF8)
    if ($txt -match '(?m)^\s*listen\s*=\s*"([^"]+)"') {
        $lp = $Matches[1].Trim()
        if ($lp -match '^(?:\[([^\]]+)\]|([^:]+)):(\d+)$') {
            $bindHost = if ($Matches[1]) { $Matches[1] } else { $Matches[2] }
            $port = [int]$Matches[3]
        }
    }
}
$cleanBind = $bindHost.Trim().TrimStart('[').TrimEnd(']')
$connHost = if ($cleanBind -eq '0.0.0.0') {
    '127.0.0.1'
} elseif ($cleanBind -eq '::') {
    '::1'
} else {
    $cleanBind
}
$openHost = if ($cleanBind -eq '0.0.0.0' -or $cleanBind -eq '::') {
    Get-LocalLanIp
} else {
    $cleanBind
}

$tokPath = Join-Path $rootPath 'run\gui\agent.token'
function Read-AgentToken {
    if (Test-Path -LiteralPath $tokPath -PathType Leaf) {
        return ([System.IO.File]::ReadAllText($tokPath, [System.Text.Encoding]::UTF8)).Trim()
    }
    return ''
}

function Get-LocalHttp([string]$url, [string]$bearer = '') {
    $req = [System.Net.HttpWebRequest]::Create($url)
    $req.Method = 'GET'
    $req.Proxy = $null
    $req.Timeout = 1500
    if ($bearer) {
        $req.Headers['Authorization'] = "Bearer $bearer"
    }
    $resp = $req.GetResponse()
    try {
        $sr = New-Object System.IO.StreamReader($resp.GetResponseStream(), [System.Text.Encoding]::UTF8)
        try { return $sr.ReadToEnd() } finally { $sr.Dispose() }
    } finally { $resp.Close() }
}

function Stop-AgentForThisRoot {
    Write-Host '[pre] Stopping existing deploy-dash-agent for this root...'
    $exeNorm = ([System.IO.Path]::GetFullPath($exe)).ToLowerInvariant()
    foreach ($p in @(Get-Process -Name 'deploy-dash-agent' -ErrorAction SilentlyContinue)) {
        try {
            $pPath = if ($p.Path) { ([System.IO.Path]::GetFullPath($p.Path)).ToLowerInvariant() } else { '' }
            if ($pPath -eq $exeNorm -or $pPath.StartsWith($normRoot + '\')) {
                Write-Host ("  Stopping {0} (PID {1})..." -f $p.ProcessName, $p.Id)
                Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
            }
        } catch {}
    }
    for ($w = 0; $w -lt 15; $w++) {
        try {
            $l = New-Object System.Net.Sockets.TcpListener((Get-ProbeBindAddress $cleanBind), $port)
            $l.Start(); $l.Stop()
            break
        } catch {
            Start-Sleep -Milliseconds 200
        }
    }
}

if ($RestartAgent) {
    Stop-AgentForThisRoot
}

function Get-ListeningPortSet {
    $set = New-Object 'System.Collections.Generic.HashSet[int]'
    foreach ($ep in [System.Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners()) {
        [void]$set.Add([int]$ep.Port)
    }
    return $set
}

$listening = Get-ListeningPortSet
$existingTok = Read-AgentToken

function Test-ThisRootAgentRunning {
    $exeNorm = ([System.IO.Path]::GetFullPath($exe)).ToLowerInvariant()
    foreach ($p in @(Get-Process -Name 'deploy-dash-agent' -ErrorAction SilentlyContinue)) {
        try {
            $pPath = if ($p.Path) { ([System.IO.Path]::GetFullPath($p.Path)).ToLowerInvariant() } else { '' }
            if ($pPath -eq $exeNorm -or $pPath.StartsWith($normRoot + '\')) { return $true }
        } catch {}
    }
    return $false
}

function Test-AgentPort([int]$p) {
    if (-not $listening.Contains($p)) {
        try {
            $bindIp = Get-ProbeBindAddress $cleanBind
            $l = New-Object System.Net.Sockets.TcpListener($bindIp, $p)
            $l.Start(); $l.Stop()
            return 'free'
        } catch {
            return 'busy'
        }
    }
    $hp = Format-HostPort $connHost $p
    try {
        $pingRaw = Get-LocalHttp ("http://{0}/v1/ping" -f $hp)
        $ping = $pingRaw | ConvertFrom-Json
        if ($ping.agent -ne 'deploy-dash-agent') { return 'other' }
    } catch {
        return 'other'
    }
    try {
        $body = Get-LocalHttp ("http://{0}/v1/info" -f $hp) $existingTok
        $j = $body | ConvertFrom-Json
        $rNorm = ([string]$j.root).TrimEnd('\').ToLowerInvariant()
        $sameRoot = ($rNorm -eq $normRoot) -or ([string]::IsNullOrEmpty($rNorm) -and -not [string]::IsNullOrEmpty($existingTok) -and (Test-ThisRootAgentRunning))
        if ($sameRoot) {
            $runningListen = ([string]$j.listen).Trim()
            if (($cleanBind -eq '0.0.0.0' -or $cleanBind -eq '::') -and $runningListen -match '^(?:127\.0\.0\.1|\[::1\]|localhost):') {
                return 'rebind'
            }
            return 'same'
        }
        return 'other'
    } catch {
        return 'other'
    }
}

$state = Test-AgentPort $port
if ($state -eq 'rebind') {
    Write-Host ("[pre] Existing agent on port {0} is bound to loopback; restarting on {1}..." -f $port, (Format-HostPort $cleanBind $port))
    Stop-AgentForThisRoot
    $listening = Get-ListeningPortSet
    $state = Test-AgentPort $port
}
if ($state -ne 'same') {
    if ($state -ne 'free') {
        $picked = 0
        for ($cand = 8600; $cand -le 8650; $cand++) {
            $st = Test-AgentPort $cand
            if ($st -eq 'same') { $port = $cand; $state = 'same'; $picked = $cand; break }
            if ($st -eq 'rebind') {
                $port = $cand
                Write-Host ("[pre] Existing agent on port {0} is bound to loopback; restarting on {1}..." -f $port, (Format-HostPort $cleanBind $port))
                Stop-AgentForThisRoot
                $listening = Get-ListeningPortSet
                $picked = $cand
                break
            }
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
        $listenArg = Format-HostPort $cleanBind $port
        $argList = @('--root', ('"{0}"' -f $rootPath), '--listen', $listenArg)
        if ($NoAuth) { $argList += '--no-auth' }
        Start-Process -FilePath $exe -WorkingDirectory $rootPath `
            -ArgumentList $argList `
            -WindowStyle Hidden -RedirectStandardOutput $outLog -RedirectStandardError $errLog | Out-Null

        $hp = Format-HostPort $connHost $port
        $ready = $false
        for ($i = 0; $i -lt 75; $i++) {
            try {
                $null = Get-LocalHttp ("http://{0}/v1/ping" -f $hp)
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

$hpFinal = Format-HostPort $openHost $port
$url = "http://{0}/" -f $hpFinal
$tok = Read-AgentToken
$lanIps = @()
if ($cleanBind -eq '0.0.0.0') {
    try {
        $lanIps = @(
            [System.Net.NetworkInformation.NetworkInterface]::GetAllNetworkInterfaces() |
            Where-Object { $_.OperationalStatus -eq 'Up' -and $_.NetworkInterfaceType -ne 'Loopback' } |
            ForEach-Object { $_.GetIPProperties().UnicastAddresses } |
            Where-Object { $_.Address.AddressFamily -eq [System.Net.Sockets.AddressFamily]::InterNetwork } |
            ForEach-Object { $_.Address.IPAddressToString } |
            Where-Object { $_ -notlike '127.*' -and $_ -notlike '169.254.*' } |
            Select-Object -Unique
        )
    } catch { $lanIps = @() }
}
Write-Host '============================================================'
Write-Host '  AIOS Deploy Control Panel (Web Dashboard)'
Write-Host ("  Root:  {0}" -f $rootPath)
Write-Host ("  Listen: {0}" -f (Format-HostPort $cleanBind $port))
Write-Host ("  URL:   {0}" -f $url)
foreach ($ip in $lanIps) {
    Write-Host ("  LAN:   http://{0}:{1}/" -f $ip, $port)
}
if ($tok) {
    Write-Host '  Auth:  run\gui\agent.token (auto-injected into local browser)'
} elseif (-not $NoAuth) {
    # 令牌模式却读不到令牌：写操作会被 401 拒掉，而面板对 401 只说一句提示，
    # 现场容易看成「点了没反应」。这里当面说清怎么补（2026-11-18）。
    Write-Host '  Auth:  MISSING run\gui\agent.token — 写操作（生成模型 / 重新初始化房间模型 / 启停服务）会被拒。'
    Write-Host '         重启代理会重新生成：关掉这个窗口，再双击一次「开始」。'
} else {
    Write-Host '  Auth:  免令牌模式（只读查看；写操作仍需令牌）'
}
Write-Host '  CLI:   stack.cmd up / down / status'
Write-Host '============================================================'
$launchUrl = if ($tok) { "{0}#token={1}" -f $url, [uri]::EscapeDataString($tok) } else { $url }
if (-not $NoOpen) {
    Start-Process $launchUrl | Out-Null
}
