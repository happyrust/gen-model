# Start AVEVA Administration (adm.exe -batch -tty) with -Macro as its entry macro, and wait for it.
#
# The output lines and exit codes are the ones launch_detached.ps1 produces ("detached pid=<n>",
# "detached pid=<n> exit=<code>", 124 on timeout), because the callers read those.
# The environment is inherited from the caller, so this must be invoked from the batch file
# that has already set the product and project variables.

param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [Parameter(Mandatory = $true)][string]$Arguments,
    [Parameter(Mandatory = $true)][string]$WorkingDirectory,
    [Parameter(Mandatory = $true)][string]$Macro,
    [Parameter(Mandatory = $true)][string]$OutputDirectory,
    [ValidateRange(0, 86400)]
    [int]$TimeoutSeconds = 0,
    [string]$PidFile
)

$ErrorActionPreference = 'Stop'

if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) {
    throw "Executable does not exist: $Exe"
}
if (-not (Test-Path -LiteralPath $WorkingDirectory -PathType Container)) {
    throw "Working directory does not exist: $WorkingDirectory"
}
if (-not (Test-Path -LiteralPath $Macro -PathType Leaf)) {
    throw "Macro does not exist: $Macro"
}
[IO.Directory]::CreateDirectory($OutputDirectory) | Out-Null
$stdoutPath = Join-Path $OutputDirectory 'stdout.log'
$stderrPath = Join-Path $OutputDirectory 'stderr.log'

# The driver's wrapper macro closes a session with QUIT (leave the module) before FINISH. In the
# administration module QUIT never returns: on 2026-12-03 the line after it had still not run
# 40 s later, so every session had to be killed. FINISH is what ends an administration session,
# so the session gets a copy of the macro in which a bare QUIT line reads FINISH.
# Latin-1 round trip: every other byte of the macro stays exactly as it was.
$latin1 = [Text.Encoding]::GetEncoding(28591)
$macroText = $latin1.GetString([IO.File]::ReadAllBytes($Macro))
$sessionMacro = Join-Path $OutputDirectory 'session.mac'
[IO.File]::WriteAllBytes($sessionMacro, $latin1.GetBytes([regex]::Replace($macroText, '(?m)^QUIT(\r?)$', 'FINISH$1')))
$env:AVEVA_DESIGN_ENTRYMACRO = '$M "{0}"' -f $sessionMacro.Replace('\', '/')

$process = Start-Process -FilePath $Exe -ArgumentList $Arguments -WorkingDirectory $WorkingDirectory `
    -RedirectStandardOutput $stdoutPath -RedirectStandardError $stderrPath -WindowStyle Hidden -PassThru
# Touch the handle now: without it ExitCode is not readable once the process has gone.
$null = $process.Handle

$cleanupVerified = $false
try {
    if ($PidFile) {
        $pidPath = [IO.Path]::GetFullPath($PidFile)
        $pidDir = [IO.Path]::GetDirectoryName($pidPath)
        if ($pidDir) { [IO.Directory]::CreateDirectory($pidDir) | Out-Null }
        [IO.File]::WriteAllText($pidPath, [string]$process.Id)
    }

    "detached pid=$($process.Id)"
    $waitMs = if ($TimeoutSeconds -eq 0) { -1 } else { $TimeoutSeconds * 1000 }
    if (-not $process.WaitForExit($waitMs)) {
        & taskkill.exe /PID $process.Id /T /F 2>&1 | Out-String | Write-Verbose
        $killExit = $LASTEXITCODE
        if (-not $process.WaitForExit(10000)) {
            throw "Process $($process.Id) cleanup failed (taskkill=$killExit)"
        }
        $cleanupVerified = $true
        [Console]::Error.WriteLine("Process $($process.Id) timed out after $TimeoutSeconds seconds")
        exit 124
    }
    $cleanupVerified = $true

    $exitCode = [BitConverter]::ToUInt32([BitConverter]::GetBytes([int]$process.ExitCode), 0)
    "detached pid=$($process.Id) exit=$exitCode"
    if ($exitCode -eq 0) { exit 0 }
    exit 1
}
catch {
    if (-not $cleanupVerified) {
        & taskkill.exe /PID $process.Id /T /F 2>&1 | Out-String | Write-Verbose
        $cleanupVerified = $process.WaitForExit(10000)
    }
    throw
}
finally {
    Get-CimInstance Win32_Process -Filter "ParentProcessId = $($process.Id)" -ErrorAction SilentlyContinue |
        ForEach-Object { & taskkill.exe /PID $_.ProcessId /T /F 2>&1 | Out-Null }
    if ($PidFile -and $cleanupVerified) { Remove-Item -LiteralPath $PidFile -Force -ErrorAction SilentlyContinue }
    $process.Dispose()
}
