[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$UnpackTo,

    [switch]$Force,

    [switch]$Json
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$repoRoot = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '..\..\..\..'))
$fixtureDir = Join-Path $repoRoot 'tests\fixtures\e3d-blank-project'
$zipPath = Join-Path $fixtureDir 'PortableBlank.zip'
$sumsPath = Join-Path $fixtureDir 'SHA256SUMS'

if (-not (Test-Path -LiteralPath $zipPath)) {
    throw "Blank fixture archive missing: $zipPath"
}
if (-not (Test-Path -LiteralPath $sumsPath)) {
    throw "Blank fixture SHA256SUMS missing: $sumsPath"
}

$expectedHash = ''
foreach ($line in (Get-Content -LiteralPath $sumsPath -Encoding UTF8)) {
    if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?PortableBlank\.zip\s*$') {
        $expectedHash = $Matches[1].ToLowerInvariant()
        break
    }
}
if (-not $expectedHash) {
    throw "Could not parse PortableBlank.zip SHA256 from $sumsPath"
}

$actualHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
if ($actualHash -ne $expectedHash) {
    throw "SHA256 mismatch for ${zipPath}: expected $expectedHash, got $actualHash"
}

$destParent = [IO.Path]::GetFullPath($UnpackTo)
$projectDir = Join-Path $destParent 'PortableBlank'
if (Test-Path -LiteralPath $projectDir) {
    if (-not $Force) {
        throw "Target already exists (pass -Force to replace): $projectDir"
    }
    Remove-Item -LiteralPath $projectDir -Recurse -Force
}

New-Item -ItemType Directory -Force -Path $destParent | Out-Null
Add-Type -AssemblyName System.IO.Compression.FileSystem
[System.IO.Compression.ZipFile]::ExtractToDirectory($zipPath, $destParent)

$evarBat = Join-Path $projectDir 'evarsPortableBlank.bat'
$dbFile = Join-Path $projectDir 'aps000\aps0101_0001'
foreach ($required in @($evarBat, $dbFile)) {
    if (-not (Test-Path -LiteralPath $required)) {
        throw "Unpacked fixture incomplete, missing: $required"
    }
}

$targetSnippet = [ordered]@{
    mode = 'host'
    host_mode_confirmed = $true
    root = $destParent
    project_name = 'PortableBlank'
    project_code = 'APS'
    mdb = '/ALL'
    default_dbnum = 101
    site_origin = 'E 0 N 0 U 0'
    world_refno = '8293/0'
    dbs = [ordered]@{
        '101' = 'aps000\aps0101_0001'
    }
}

if ($Json) {
    [pscustomobject]@{
        status = 'ok'
        sha256 = $actualHash
        project_dir = $projectDir
        evars_bat = $evarBat
        db_file = $dbFile
        target = $targetSnippet
    } | ConvertTo-Json -Depth 6
}
else {
    Write-Output "Unpacked PortableBlank (sha256=$actualHash) to $projectDir"
    Write-Output "Verified $evarBat and $dbFile"
    Write-Output "Sample local-targets.json entry:"
    (@{ blank_host = $targetSnippet } | ConvertTo-Json -Depth 6) | Write-Output
}
