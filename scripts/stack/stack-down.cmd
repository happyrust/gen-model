@echo off
rem stack-down.cmd - double-click to stop all local panel-configured sites (default + sites\*). ASCII only on purpose.
rem Drop a single stack.toml onto this file to stop only that site.
rem Exit code 6 means at least one site backend is busy or did not answer; this file then asks whether to force stop.
rem stack.cmd gets NUL as its input so that it can never swallow the answer typed for the question below.
setlocal
set "STACK_CFG=%~dp0stack.toml"
set "STACK_ALL=-AllSites"
if not "%~1"=="" (
    set "STACK_CFG=%~f1"
    set "STACK_ALL="
)
call "%~dp0stack.cmd" down %STACK_ALL% -Config "%STACK_CFG%" <NUL
set "STACK_RC=%ERRORLEVEL%"
echo.
if "%STACK_RC%"=="6" goto busy
echo [stack] down finished. Exit code %STACK_RC%.
goto done
:busy
echo [stack] One or more backends are busy or did not answer. The Chinese messages above say which site and why. Exit code 6.
echo [stack] Force-stopping interrupts what a busy backend is doing; that work is redone the next time it starts.
set "STACK_ANSWER="
set /p "STACK_ANSWER=[stack] Force-stop remaining running sites anyway? Type Y and press Enter. Anything else leaves them running: "
if /i not "%STACK_ANSWER%"=="Y" goto done
call "%~dp0stack.cmd" down %STACK_ALL% -Config "%STACK_CFG%" -Force <NUL
set "STACK_RC=%ERRORLEVEL%"
echo.
echo [stack] down -Force finished. Exit code %STACK_RC%.
:done
pause
exit /b %STACK_RC%
