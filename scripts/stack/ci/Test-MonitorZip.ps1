<#
从空目录启动交付 ZIP。测试工程、令牌、数据库与日志只留在独立的验收目录。
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Package,
    [Parameter(Mandatory)][string]$RsCommit,
    [Parameter(Mandatory)][string]$Work
)
$ErrorActionPreference = 'Stop'
$archive = (Resolve-Path -LiteralPath $Package).Path
$stackDir = Split-Path $PSScriptRoot
$repo = Split-Path (Split-Path $stackDir)
$workDir = [IO.Path]::GetFullPath($Work)
for ($dir = $workDir; $dir; $dir = [IO.Path]::GetDirectoryName($dir)) {
    if ((Test-Path -LiteralPath $dir) -and (Get-Item -LiteralPath $dir -Force).LinkType) {
        throw 'The verification directory must not cross a junction'
    }
}
if ((Test-Path -LiteralPath $workDir) -or $workDir -notmatch '^[D-Z]:\\') { throw 'Use a new non-system test directory' }
[void][IO.Directory]::CreateDirectory($workDir)
$env:TEMP = $env:TMP = $env:TMPDIR = $workDir
if ([IO.Path]::GetTempPath().TrimEnd('\') -ne $workDir) { throw 'Invalid temporary directory' }
$root = Join-Path $workDir 'package'
$projects = Join-Path $workDir 'projects'
python.exe -B (Join-Path $stackDir 'verify_monitor_delivery.py') $archive --rs-commit $RsCommit --complete --variant hd
if ($LASTEXITCODE) { throw 'ZIP verification failed' }
[IO.Compression.ZipFile]::ExtractToDirectory($archive, $root)
$manifest = Get-Content -LiteralPath "$root\release.json" -Raw -Encoding UTF8 | ConvertFrom-Json
$tool = Join-Path $repo 'scripts\e3d\increment_suite\tools\New-PortableBlankProject.ps1'
& pwsh -NoProfile -NonInteractive -File $tool -UnpackTo $projects -Json | Out-Null
if ($LASTEXITCODE) { throw 'PortableBlank verification failed' }

function Invoke-MonitorScript([string]$Name, [string[]]$Arguments, [int]$Timeout) {
    # Wait only for the launcher. Its long-lived children can inherit output handles.
    $shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $options = @('-NoProfile','-NonInteractive','-ExecutionPolicy','Bypass','-OutputFormat','Text','-File') + $Arguments
    $process = Start-Process -FilePath $shell -ArgumentList $options -WindowStyle Hidden -WorkingDirectory $root -PassThru -RedirectStandardOutput "$workDir\$Name.log" -RedirectStandardError "$workDir\$Name.err"
    try {
        if (!$process.WaitForExit($Timeout * 1000)) {
            $process.Kill($true)
            throw "$Name timed out after $Timeout seconds"
        }
        if ($process.ExitCode) { throw "$Name failed ($($process.ExitCode)), see $Name.log" }
    } finally { $process.Dispose() }
}

function Invoke-MonitorStack([string]$Command) {
    # A first start can spend up to ten minutes importing essential libraries.
    $timeout = if ($Command -eq 'up') { 1200 } else { 180 }
    Invoke-MonitorScript $Command @('.\stack.ps1', $Command, '-Config', '.\stack.toml') $timeout
}

function Read-MonitorEndpoint([int]$Port, [string]$Path, $Headers = @{}) {
    $uri = [UriBuilder]::new('http', [Net.IPAddress]::Loopback.ToString(), $Port, $Path).Uri
    return Invoke-WebRequest -UseBasicParsing -NoProxy -Uri $uri -Headers $Headers -TimeoutSec 20
}

function Assert-Monitor([bool]$Passed, [string]$What) {
    if (!$Passed) { throw "Monitor check failed: $What" }
    Write-Host "OK  $What"
}

$ports = @{}
$listeners = @()
try {
    foreach ($key in 'database','backend','rs_server','frontend','agent') {
        $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
        $listener.Start()
        $listeners += $listener
        $ports[$key] = $listener.LocalEndpoint.Port
    }
} finally { foreach ($listener in $listeners) { $listener.Stop() } }
$config = [IO.File]::ReadAllText("$root\stack.default.toml")
$config = $config -replace '(?m)^e3d_root\s*=.*$', ('e3d_root = "' + $projects.Replace('\','/') + '"')
$config = $config -replace '(?m)^name\s*=\s*"AvevaMarineSample".*$', 'name = "PortableBlank"'
$config = $config -replace '(?m)^loopback_only\s*=.*$', 'loopback_only = true'
foreach ($key in 'database','backend','rs_server','frontend') {
    $default = $manifest.default_ports.$key
    $config = $config -replace "(?m)^port\s*=\s*$default\b.*$", "port = $($ports[$key])"
}
[IO.File]::WriteAllText("$root\stack.toml", $config)
[void][IO.Directory]::CreateDirectory("$root\run\gui")
$listen = '{0}:{1}' -f [Net.IPAddress]::Loopback, $ports.agent
[IO.File]::WriteAllText("$root\run\gui\agent.toml", ('listen = "' + $listen + '"'))
$attempted = $false
Push-Location $root
try {
    foreach ($name in 'deploy-dash.exe','deploy-dash-agent.exe') {
        & (Join-Path $root $name) --self-test *> "$workDir\$name.log"
        Assert-Monitor ($LASTEXITCODE -eq 0) "$name self-test"
    }
    & "$root\bin\mosquitto\mosquitto.exe" -h *> "$workDir\broker.log"
    Assert-Monitor ($LASTEXITCODE -eq 0 -and [bool](Select-String -Path "$workDir\broker.log" -SimpleMatch 'mosquitto version')) 'Mosquitto runtime'
    Invoke-MonitorScript 'launcher' @('.\stack-dashboard.ps1', '-Root', '.', '-LocalDefault', '-NoOpen') 60
    $token = [IO.File]::ReadAllText("$root\run\gui\agent.token").Trim()
    $info = (Read-MonitorEndpoint $ports.agent '/v1/info' @{Authorization="Bearer $token"}).Content | ConvertFrom-Json
    Assert-Monitor ($token.Length -gt 0 -and !$info.mock -and $info.root.TrimEnd('\') -eq $root) 'authenticated agent root'
    Assert-Monitor ((Read-MonitorEndpoint $ports.agent '/').Content.Length -gt 1000) 'embedded dashboard'
    $attempted = $true
    Invoke-MonitorStack 'up'
    $db = (Read-MonitorEndpoint $ports.database '/version').Content
    Assert-Monitor ($db -match '2\.1\.4') 'SurrealDB'
    $health = (Read-MonitorEndpoint $ports.backend '/api/v1/health').Content | ConvertFrom-Json
    $backend = $manifest.components | Where-Object id -eq 'backend'
    Assert-Monitor ($health.sul_db.connected -eq $true -and $health.mode -ne 'setup' -and $health.build_id -eq $backend.build_id) 'model backend connected and correct build'
    Assert-Monitor ($health.essential_data.failed -eq 0 -and $health.essential_data.total -gt 0 -and
        $health.essential_data.reached -eq $health.essential_data.total) 'essential project data ready'
    $verifyPath = '/v1/increment-verifications/settings'
    $auth = @{Authorization="Bearer $token"}
    $settings = (Read-MonitorEndpoint $ports.agent $verifyPath $auth).Content | ConvertFrom-Json
    $policy = $settings.rvm_increment_verify
    Assert-Monitor ($settings.durable -and $settings.supported -and $settings.rvm_verify -and $settings.can_write -and
        !$policy.enabled -and $policy.scope_mode -eq 'monitored' -and $settings.data_face -eq 'ingest') 'RVM incremental defaults'
    foreach ($file in 'run_ams_c_entrymacro.bat','launch_detached.ps1') {
        $entry = $manifest.files | Where-Object path -eq "bin/scripts/e3d/$file"
        Assert-Monitor ($entry.bytes -gt 0 -and (Get-FileHash -LiteralPath "$root\bin\scripts\e3d\$file").Hash -eq $entry.sha256) 'RVM launcher hash'
    }
    # Isolated blank project only. Never run Design or send login data.
    $url = 'http://{0}:{1}{2}' -f [Net.IPAddress]::Loopback, $ports.agent, $verifyPath
    foreach ($enable in $true,$false) {
        $old = $policy.revision
        $policy.enabled = $enable
        $payload = [Text.Encoding]::UTF8.GetBytes(($policy | ConvertTo-Json -Compress))
        $reply = Invoke-RestMethod -Uri $url -Method Put -Headers $auth -Body $payload -ContentType 'application/json' -TimeoutSec 30
        $policy = $reply.rvm_increment_verify
        Assert-Monitor ($policy.enabled -eq $enable -and $policy.revision -eq ($old+1) -and $policy.scope_mode -eq 'monitored') 'RVM policy round trip'
    }
    $meta = (Read-MonitorEndpoint $ports.rs_server '/api/metadata/meta').Content | ConvertFrom-Json
    $server = $manifest.components | Where-Object id -eq 'rs-server'
    Assert-Monitor ($server.branch -eq 'develop' -and $server.project_variant -eq 'hd' -and $server.commit -eq $RsCommit) 'HD service identity'
    # The pinned develop MetaInfo omits projectVariant.
    Assert-Monitor (!$meta.PSObject.Properties['projectVariant'] -or $meta.projectVariant -eq 'hd') 'HD metadata variant'
    Assert-Monitor ($meta.project.name -eq 'PortableBlank') 'metadata project'
    Assert-Monitor ($meta.database.address.EndsWith(':' + $ports.database)) 'metadata database'
    Assert-Monitor ((Read-MonitorEndpoint $ports.rs_server '/assets/metadata/index.html').Content -match 'id="app"') 'metadata UI'
    Assert-Monitor ((Read-MonitorEndpoint $ports.frontend '/').Content -match 'id="app"') 'nginx frontend'
    $viaProxy = (Read-MonitorEndpoint $ports.frontend '/api/v1/health').Content | ConvertFrom-Json
    Assert-Monitor ($viaProxy.build_id -eq $backend.build_id) 'nginx to model backend'
    foreach ($key in 'backend','rs_server') {
        Assert-Monitor ((Read-MonitorEndpoint $ports[$key] '/pkg/rs-plant.js').Content.Length -gt 500) "$key Plant UI"
    }
    $running = @(Get-Process -Name deploy-dash-agent,nginx,aios-database,rs-server,surreal -ErrorAction SilentlyContinue)
    foreach ($id in 'database','backend','rs-server','nginx','deploy-agent') {
        $component = $manifest.components | Where-Object id -eq $id
        $expected = [IO.Path]::GetFullPath((Join-Path $root $component.path))
        Assert-Monitor ([bool]($running | Where-Object Path -eq $expected) -and
            (Get-FileHash -LiteralPath $expected -Algorithm SHA256).Hash -eq $component.sha256) "$id process path and hash"
    }
    $addresses = [Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners()
    $bound = @($addresses | Where-Object Port -eq $ports.database)
    Assert-Monitor ($bound.Count -gt 0 -and !($bound | Where-Object { ![Net.IPAddress]::IsLoopback($_.Address) })) 'database loopback only'
} finally {
    try {
        if ($attempted) { Invoke-MonitorStack 'down' }
    } finally {
        Pop-Location
        foreach ($proc in @(Get-Process -Name deploy-dash-agent,nginx,aios-database,rs-server,surreal -ErrorAction SilentlyContinue)) {
            if ($proc.Path -and $proc.Path.StartsWith($root + '\', [StringComparison]::OrdinalIgnoreCase)) {
                Stop-Process -InputObject $proc -Force -ErrorAction SilentlyContinue
            }
        }
    }
}
$until = [DateTime]::UtcNow.AddSeconds(10)
do {
    $left = @([Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties().GetActiveTcpListeners() | Where-Object { $_.Port -in $ports.Values })
    if ($left.Count -eq 0) { break }
    Start-Sleep -Milliseconds 200
} while ([DateTime]::UtcNow -lt $until)
Assert-Monitor ($left.Count -eq 0) 'ports released'
$dist = Split-Path $archive
$report = [ordered]@{
    package = [IO.Path]::GetFileName($archive)
    sha256 = (Get-FileHash $archive -Algorithm SHA256).Hash.ToLowerInvariant()
    backend = $backend.build_id
    rs_commit = $RsCommit
    fixture = 'PortableBlank'
    essential_libraries = $health.essential_data.reached
    checks = @('agent-auth','dashboard','rvm-launcher-hashes','rvm-switch-roundtrip','process-hashes','database-loopback','backend-connected','essential-data','metadata-hd','nginx-proxy','plant-ui','shutdown')
    checked_at = [DateTime]::UtcNow.ToString('o')
}
$report | ConvertTo-Json | Set-Content "$dist\smoke.json" -Encoding utf8
Get-ChildItem -LiteralPath $dist -File | Where-Object Name -ne 'SHA256SUMS.txt' | Sort-Object Name | ForEach-Object {
    '{0}  {1}' -f (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant(), $_.Name
} | Set-Content "$dist\SHA256SUMS.txt" -Encoding ascii
