[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Sql,
    [string]$Endpoint = $env:AIOS_SURREAL_SQL_ENDPOINT,
    [string]$Namespace = $env:SURREAL_NS,
    [string]$Database = $env:SURREAL_DB,
    [string]$User = $env:SURREAL_USER,
    [string]$Password = $env:SURREAL_PASS
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'Surreal4.ps1')
Assert-Surreal4Credentials $User $Password
if (-not $Endpoint) {
    $Endpoint = [UriBuilder]::new('http', [Net.IPAddress]::Loopback.ToString(), 8009, 'sql').Uri
}
if (-not $Namespace -or -not $Database) { throw '请指定 SURREAL_NS 和 SURREAL_DB。' }
if ($Endpoint -notmatch '^https?://.+/sql/?$') { throw '请指定完整的 HTTP 或 HTTPS /sql 地址。' }
$versionUri = $Endpoint -replace '/sql/?$', '/version'
$version = Invoke-WebRequest -Uri $versionUri -UseBasicParsing -TimeoutSec 5 -MaximumRedirection 0
Assert-Surreal4Version $version.Content
$auth = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes("${User}:${Password}"))
$headers = @{
    Accept = 'application/json'
    Authorization = "Basic $auth"
    'Surreal-NS' = $Namespace
    'Surreal-DB' = $Database
}
$raw = Invoke-WebRequest -Method Post -Uri $Endpoint -Headers $headers -MaximumRedirection 0 `
    -ContentType 'application/surrealql' -UseBasicParsing -Body ([Text.Encoding]::UTF8.GetBytes($Sql))
$raw.Content
