@echo off
rem stack-dashboard.cmd - double-click to start the Web Deployment Control Panel. ASCII only on purpose.
setlocal
set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"
set "PS_EXE=%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe"
"%PS_EXE%" -NoProfile -ExecutionPolicy Bypass -File "%~dp0stack-dashboard.ps1" -Root "%ROOT%" -LocalDefault
set "DASH_RC=%ERRORLEVEL%"
echo.
if not "%DASH_RC%"=="0" (
    echo [deploy-dash] Failed to start Web Dashboard. Exit code %DASH_RC%.
    pause
    exit /b %DASH_RC%
)
echo [deploy-dash] Control panel opened in browser. You can close this window anytime ^(agent keeps running^).
pause
exit /b 0
