# 基准目录的 sha256 清单：生成 / 核对（GitHub #172 前半，不改任何业务代码）。
#
# 为什么要有它：`rvm-check --baseline-dir <目录>` 按 `<tag>_<w0>_<w1>.rvm` 找基准，找不到就把那个根记成
# `no-baseline`。整批里少几个文件时，汇总只是「这几个根没跑」——与「这些根本来就过」在 `summary.txt` 的
# 一行里长得不一样，但**一个都没少**和**少了三成**都只表现为 fail 数不同，没有一句说「基准目录不完整」。
# 更糟的是基准被换过：同名的 `ams7997_24381_101405.rvm` 换成另一轮导出的，比对照样跑，差异表却已经不是
# 同一个问题。清单把「这份基准是哪一份」钉成哈希，回归开跑前先核对。
#
# 用法：
#   powershell -File scripts\Update-BaselineManifest.ps1 -Write   -Dir D:\work\plant-code\baselines\_flat\ams-20261107
#   powershell -File scripts\Update-BaselineManifest.ps1 -Verify  -Dir D:\work\plant-code\baselines\_flat\ams-20261107
#   powershell -File scripts\Update-BaselineManifest.ps1 -Verify  -Dir <目录> -AllowExtra   # 允许目录里多出清单外的文件
#
# 退出码：0 = 核对通过（或写入成功）；1 = 核对失败（缺件 / 哈希不符 / 多出文件且未给 -AllowExtra）。
#
# 清单文件 `<Dir>\sha256-manifest.txt` 的格式与 `sha256sum` 兼容：`<64 位小写十六进制>  <相对文件名>`，
# 按文件名排序、只用 `\n` 分隔（跨平台可比）。它自己不进清单。
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [ValidateSet('Write', 'Verify')]
    [string]$Mode,

    [Parameter(Mandatory = $true)]
    [string]$Dir,

    # 核对时允许目录里有清单之外的文件（例如刚导出的新基准还没登记）。
    # 不给时「多出文件」也算失败——回归要的是「这批基准就是登记的那一批」。
    [switch]$AllowExtra
)

$ErrorActionPreference = 'Stop'
$manifestName = 'sha256-manifest.txt'

function Get-ManifestPath([string]$root) { Join-Path $root $manifestName }

# 目录下所有 `.rvm`，按相对路径（正斜杠、升序）——与 sha256sum 的清单顺序一致。
function Get-BaselineFiles([string]$root) {
    Get-ChildItem -LiteralPath $root -Recurse -File -Filter '*.rvm' |
        ForEach-Object {
            $relative = $_.FullName.Substring($root.Length).TrimStart('\', '/')
            [pscustomobject]@{
                Relative = $relative.Replace('\', '/')
                FullName = $_.FullName
                Length   = $_.Length
            }
        } |
        Sort-Object -Property Relative
}

function Get-Sha256([string]$path) {
    (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# 报错一律走这里。为什么不用 `throw` / `Write-Error`：
#   · `throw` 在 Windows PowerShell 5.1 下经 `&` 调用会变成未捕获异常，退出码不是 1、文本也不进调用方的重定向；
#   · `Write-Error` 在本脚本 `$ErrorActionPreference = 'Stop'` 下会抛终止性错误，5.1 与 7 的处置还不一样。
# 直接写原生 stderr 再 `return 1`：两个版本行为逐字相同，调用方（回归脚本、CI）只看退出码与 stderr 文本。
function Stop-WithError([string]$message) {
    [Console]::Error.WriteLine($message)
    return 1
}

function Write-Manifest([string]$root) {
    $files = Get-BaselineFiles $root
    if ($files.Count -eq 0) {
        return (Stop-WithError "$root 下没有 .rvm 文件：不写空清单（空清单会让核对把「一个基准都没有」当成通过）")
    }
    $lines = $files | ForEach-Object { "$(Get-Sha256 $_.FullName)  $($_.Relative)" }
    $path = Get-ManifestPath $root
    # 只用 \n：这份文件要能跨平台逐字节比对，而 Windows 的 Set-Content 默认写 \r\n。
    [System.IO.File]::WriteAllText($path, (($lines -join "`n") + "`n"), [System.Text.UTF8Encoding]::new($false))
    Write-Host "已写入 $path（$($files.Count) 个基准）"
    return 0
}

# 读清单：成功返回 @{ Ok = $true; Entries = ... }，失败返回 @{ Ok = $false; Code = 1 }（原因已打印）。
function Read-Manifest([string]$path) {
    if (-not (Test-Path -LiteralPath $path)) {
        [void](Stop-WithError "清单不存在：$path（先跑 -Write）")
        return @{ Ok = $false }
    }
    $entries = @{}
    foreach ($line in [System.IO.File]::ReadAllLines($path)) {
        if ([string]::IsNullOrWhiteSpace($line)) { continue }
        # sha256sum 的两空格分隔；容忍 `*` 二进制标记与多余空白。
        $match = [regex]::Match($line, '^([0-9a-fA-F]{64})\s+\*?(.+)$')
        if (-not $match.Success) {
            [void](Stop-WithError "清单行认不出来：$line")
            return @{ Ok = $false }
        }
        $entries[$match.Groups[2].Value.Trim()] = $match.Groups[1].Value.ToLowerInvariant()
    }
    if ($entries.Count -eq 0) {
        [void](Stop-WithError "清单里一条都没有：$path")
        return @{ Ok = $false }
    }
    return @{ Ok = $true; Entries = $entries }
}

function Test-Manifest([string]$root, [bool]$allowExtra) {
    $path = Get-ManifestPath $root
    $manifest = Read-Manifest $path
    if (-not $manifest.Ok) { return 1 }
    $expected = $manifest.Entries
    $actual = @{}
    foreach ($file in (Get-BaselineFiles $root)) { $actual[$file.Relative] = $file }

    $missing = @($expected.Keys | Where-Object { -not $actual.ContainsKey($_) } | Sort-Object)
    $extra = @($actual.Keys | Where-Object { -not $expected.ContainsKey($_) } | Sort-Object)
    $changed = @()
    foreach ($name in ($expected.Keys | Sort-Object)) {
        if (-not $actual.ContainsKey($name)) { continue }
        $got = Get-Sha256 $actual[$name].FullName
        if ($got -ne $expected[$name]) {
            $changed += "$name（清单 $($expected[$name].Substring(0, 12))…，盘上 $($got.Substring(0, 12))…）"
        }
    }

    $failed = $false
    if ($missing.Count -gt 0) {
        $failed = $true
        Write-Host "缺件 $($missing.Count) 个（清单里有、盘上没有）：" -ForegroundColor Red
        $missing | ForEach-Object { Write-Host "  $_" }
    }
    if ($changed.Count -gt 0) {
        $failed = $true
        Write-Host "哈希不符 $($changed.Count) 个（基准被换过或被改过）：" -ForegroundColor Red
        $changed | ForEach-Object { Write-Host "  $_" }
    }
    if ($extra.Count -gt 0) {
        $message = "清单外多出 $($extra.Count) 个文件："
        if ($allowExtra) {
            Write-Host $message -ForegroundColor Yellow
            $extra | ForEach-Object { Write-Host "  $_" }
        } else {
            $failed = $true
            Write-Host "$message（回归要的是登记的那一批；确属新增基准请重跑 -Write）" -ForegroundColor Red
            $extra | ForEach-Object { Write-Host "  $_" }
        }
    }

    if ($failed) {
        Write-Host "核对失败：$root" -ForegroundColor Red
        return 1
    }
    Write-Host "核对通过：$root（$($expected.Count) 个基准逐份对上）" -ForegroundColor Green
    return 0
}

if (-not (Test-Path -LiteralPath $Dir -PathType Container)) {
    exit (Stop-WithError "不是目录：$Dir")
}
$root = (Resolve-Path -LiteralPath $Dir).Path.TrimEnd('\', '/')

switch ($Mode) {
    'Write' { exit (Write-Manifest $root) }
    'Verify' { exit (Test-Manifest $root ([bool]$AllowExtra)) }
}
