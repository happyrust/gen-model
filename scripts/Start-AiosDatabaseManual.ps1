[CmdletBinding()]
param(
    [string]$Exe = 'D:\Rust\target\release\aios-database.exe',
    [string]$Config = 'db_options/DbOption-issue7-e2e',
    [int]$Port = 8022,
    [switch]$Console
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$out = Join-Path $repo ("output\manual-increment\{0}" -f (Get-Date -Format yyyyMMdd-HHmmss))
New-Item -ItemType Directory -Force $out | Out-Null

$listener = Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue |
    Select-Object -First 1
if ($listener) {
    throw "HTTP 端口 $Port 已由进程 $($listener.OwningProcess) 占用。"
}

$env:DB_OPTION_FILE = $Config
# 数据库由独立脚本启动，持久介质自动选择 ingest。
$env:AIOS_STORE_MODE = 'surrealkv'
Remove-Item Env:AIOS_DATA_FACE -ErrorAction SilentlyContinue
$env:RUST_MIN_STACK = '134217728'
$env:RUST_BACKTRACE = '1'

$stdout = Join-Path $out 'aios-database.stdout.log'
$stderr = Join-Path $out 'aios-database.stderr.log'
if ($Console) {
    $process = Start-Process -FilePath $Exe -WorkingDirectory $repo -NoNewWindow -PassThru
}
else {
    $process = Start-Process -FilePath $Exe -WorkingDirectory $repo -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput $stdout -RedirectStandardError $stderr
}

$ready = $false
foreach ($null in 1..120) {
    Start-Sleep -Seconds 1
    if ($process.HasExited) { break }
    try {
        $health = Invoke-RestMethod "http://127.0.0.1:$Port/api/v1/health" -TimeoutSec 2
        if ($health.status -eq 'ok') { $ready = $true; break }
    }
    catch {}
}

if (-not $ready) {
    Get-Content $stdout, $stderr -Tail 80 -ErrorAction SilentlyContinue
    throw "aios-database did not become healthy; logs: $out"
}

[ordered]@{
    pid = $process.Id
    output_dir = $out
    stdout = $stdout
    stderr = $stderr
    health = "http://127.0.0.1:$Port/api/v1/health"
} | ConvertTo-Json | Set-Content (Join-Path $repo 'output\manual-increment\current.json')

Write-Host "aios-database PID: $($process.Id)"
if ($Console) {
    Write-Host '日志正在当前控制台输出；Info 日志同时写入仓库根目录的 *_dblog.txt。'
}
else {
    Write-Host "stdout: $stdout"
    Write-Host "stderr: $stderr"
    Write-Host "follow: Get-Content '$stdout' -Wait"
}
