param([Parameter(Mandatory=$true)][string]$Root,[ValidateRange(0,65535)][int]$Port=0)
$ErrorActionPreference = "Stop"
$resolved = (Resolve-Path -LiteralPath $Root).ProviderPath
if (!(Test-Path -LiteralPath (Join-Path $resolved "history.ducklake") -PathType Leaf)) {throw "Missing catalog"}
foreach ($line in (Get-Content -LiteralPath "$PSScriptRoot\SHA256SUMS.txt")) {
    if ($line -notmatch '^([0-9a-f]{64})  ([a-zA-Z0-9_.\-/]+)$' -or $line.Contains('..')) { throw "Invalid checksum file" }
    $expected=$Matches[1]
    $file=Join-Path $PSScriptRoot $Matches[2]
    if ((Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash -ne $expected) {throw "Checksum mismatch: $file"}
}
$previous=$env:AIOS_DUCKDB_DIR
$web=$env:PLANT_UI_WEB_ROOT
try {
    $env:AIOS_DUCKDB_DIR="$PSScriptRoot\bin\duckdb"
    $env:PLANT_UI_WEB_ROOT=$null
    & "$PSScriptRoot\bin\aios-database.exe" history-serve --root $resolved --port $Port
    if ($LASTEXITCODE) {throw "History service exited: $LASTEXITCODE"}
} finally {
    $env:AIOS_DUCKDB_DIR=$previous
    $env:PLANT_UI_WEB_ROOT=$web
}
