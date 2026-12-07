@echo off
setlocal EnableExtensions DisableDelayedExpansion
rem Run one macro in a fresh AVEVA Administration session (the ADMIN module), no UI.
rem
rem   run_admin_entrymacro.bat <forward-slash-macro-path>
rem
rem Same contract as run_ams_c_entrymacro.bat (the DESIGN launcher), so the same driver
rem can use either one: the macro runs as the session's entry macro, the output has
rem "E3D project root: <dir>" and "detached pid=<n>" / "detached pid=<n> exit=<code>",
rem and L3_E3D_PID_FILE / L3_E3D_TIMEOUT_SECONDS are honoured.
rem
rem Required environment:
rem   L3_E3D_INSTALL_DIR   install of AVEVA Administration (the directory holding adm.exe)
rem   L3_E3D_PROJECTS_DIR  parent directory of the selected project
rem Optional environment:
rem   L3_E3D_PROJECT       project code (default: AMS)
rem   L3_E3D_PROJECT_NAME  project directory/evars stem (default: AvevaMarineSample)
rem   L3_E3D_LOGIN         USER/PASSWORD (default: SYSTEM/XXXXXX)
rem   L3_E3D_PROJECT_EVAR  project evars batch (default: evars<name>.bat under the project)
rem   L3_E3D_TIMEOUT_SECONDS / L3_E3D_PID_FILE
rem
rem Why a separate launcher: the administration module is a separate product. The adm.exe
rem inside an E3D 3.1 install is a copy of mon.exe: it stays in Monitor, where the
rem administration commands (REVERT ...) are syntax errors, and Monitor cannot switch to
rem ADMIN there ("(39,35) Cannot invoke Unset module when using Monitor"). The real adm.exe
rem logs in with -proj/-user/-pass, takes no MDB, and needs AVEVA_PRODUCT=ADMIN.

if "%~1"=="" (
    echo usage: run_admin_entrymacro.bat "D:/path/to/macro.mac"
    exit /b 1
)
for %%I in ("%~1") do set "E3D_MACRO=%%~fI"
if exist "%E3D_MACRO%" goto macro_ok
echo E3D macro does not exist: %E3D_MACRO% 1>&2
exit /b 2
:macro_ok

if not defined L3_E3D_INSTALL_DIR (
    echo L3_E3D_INSTALL_DIR is not set: it must point at the AVEVA Administration install 1>&2
    exit /b 4
)
if not defined L3_E3D_PROJECTS_DIR (
    echo L3_E3D_PROJECTS_DIR is not set: refusing to guess which project to administer 1>&2
    exit /b 3
)
if not defined L3_E3D_PROJECT set "L3_E3D_PROJECT=AMS"
if not defined L3_E3D_PROJECT_NAME set "L3_E3D_PROJECT_NAME=AvevaMarineSample"
if not defined L3_E3D_LOGIN set "L3_E3D_LOGIN=SYSTEM/XXXXXX"
if not defined L3_E3D_TIMEOUT_SECONDS set "L3_E3D_TIMEOUT_SECONDS=1200"

set "ADM=%L3_E3D_INSTALL_DIR%"
:normalize_adm
if "%ADM:~-1%"=="\" (
  set "ADM=%ADM:~0,-1%"
  goto normalize_adm
)
if exist "%ADM%\adm.exe" goto adm_ok
echo AVEVA Administration adm.exe does not exist: %ADM%\adm.exe 1>&2
exit /b 4
:adm_ok

set "projects_dir=%L3_E3D_PROJECTS_DIR%"
:normalize_projects_dir
if "%projects_dir:~-1%"=="\" (
  set "projects_dir=%projects_dir:~0,-1%"
  goto normalize_projects_dir
)
set "projects_dir=%projects_dir%\"
if not defined L3_E3D_PROJECT_EVAR set "L3_E3D_PROJECT_EVAR=%projects_dir%%L3_E3D_PROJECT_NAME%\evars%L3_E3D_PROJECT_NAME%.bat"
for %%I in ("%L3_E3D_PROJECT_EVAR%") do set "L3_E3D_PROJECT_EVAR=%%~fI"
if exist "%L3_E3D_PROJECT_EVAR%" goto project_evar_ok
echo E3D project evars do not exist: %L3_E3D_PROJECT_EVAR% 1>&2
exit /b 3
:project_evar_ok
set "E3D_PROJECT_DIR=%projects_dir%%L3_E3D_PROJECT_NAME%"
set "CODE000=%L3_E3D_PROJECT%000"
echo E3D project root: %E3D_PROJECT_DIR%
echo E3D project evars: %L3_E3D_PROJECT_EVAR%

rem Per-session user / work / log directories, next to the PID file when there is one.
rem The driver hands the PID file over as a \\?\ path, and FOR takes that "?" for a wildcard
rem (no file matches, the body never runs), so the prefix comes off first.
set "E3D_SESSION_DIR=%TEMP%\e3d-admin-%RANDOM%%RANDOM%"
set "E3D_PID_PATH="
if defined L3_E3D_PID_FILE set "E3D_PID_PATH=%L3_E3D_PID_FILE:"=%"
if not defined E3D_PID_PATH goto skip_pid_dir
if "%E3D_PID_PATH:~0,4%"=="\\?\" set "E3D_PID_PATH=%E3D_PID_PATH:~4%"
for %%I in ("%E3D_PID_PATH%") do set "E3D_SESSION_DIR=%%~dpIadmin-session"
:skip_pid_dir
echo E3D admin session dir: %E3D_SESSION_DIR%
if not exist "%E3D_SESSION_DIR%\user" mkdir "%E3D_SESSION_DIR%\user"
if not exist "%E3D_SESSION_DIR%\work" mkdir "%E3D_SESSION_DIR%\work"

cd /d "%ADM%"
set "AVEVA_DESIGN_INSTALLED_DIR=%ADM%\"
set AVEVA_PRODUCT=ADMIN
rem Project variables: the projects directory's custom_evars.bat first (the databases of
rem other projects that this project's MDBs include), then the selected project's own.
if exist "%projects_dir%custom_evars.bat" call "%projects_dir%custom_evars.bat"
call "%L3_E3D_PROJECT_EVAR%"
if errorlevel 1 exit /b %ERRORLEVEL%
call set "CODE_DIR=%%%CODE000%%%"
if not defined CODE_DIR (
  echo E3D project evars did not define %CODE000%: %L3_E3D_PROJECT_EVAR% 1>&2
  exit /b 6
)
if not exist "%CODE_DIR%\" (
  echo E3D project evars resolved %CODE000% to a missing path: %CODE_DIR% 1>&2
  exit /b 6
)
rem Bind the runtime and PML to the selected install after the project evars, so a
rem project script cannot silently mix in another install's DLL/PML tree.
set "AVEVA_DESIGN_INSTALLED_DIR=%ADM%\"
set "AVEVA_DESIGN_EXE=%ADM%\"
set "PDMSEXE=%ADM%\"
set "pmllib=%ADM%\PMLLIB\"
set "PMLUI=%ADM%\PMLUI\"
set "AVEVA_DESIGN_DFLTS=%ADM%\PMLUI\DFLTS\"
set "pdmsdflts=%ADM%\PMLUI\DFLTS\"
set "AVEVA_DESIGN_PLOTS=%ADM%\PMLUI\plots\"
set "AVEVA_DESIGN_REP_DIR=%ADM%\PMLUI\reports\"
set "AVEVA_DESIGN_HELP_DIR=%ADM%\Documentation\"
set "AVEVA_DESIGN_USER=%E3D_SESSION_DIR%\user\"
set "AVEVA_DESIGN_WORK=%E3D_SESSION_DIR%\work\"
set "pdmsuser=%E3D_SESSION_DIR%\user\"
set "pdmswk=%E3D_SESSION_DIR%\work\"
set "AVEVA_DESIGN_LOG=%E3D_SESSION_DIR%\aveva.log"
set AVEVA_LANGUAGE=English
set AVEVA_SHORTPATHS=false
set "PATH=%ADM%;%PATH%"
set "E3D_ADMIN_ARGS="
for /f "tokens=1,* delims=/" %%A in ("%L3_E3D_LOGIN%") do if not "%%~B"=="" set "E3D_ADMIN_ARGS=-proj=%L3_E3D_PROJECT% -user=%%A -pass=%%B -batch -tty"
if not defined E3D_ADMIN_ARGS (
  echo L3_E3D_LOGIN must have USER/PASSWORD form 1>&2
  exit /b 1
)
set PDMS_SHOWCONSOLE=
set PDMS_HIDECONSOLE=1
set "E3D_LAUNCHER=%~dp0launch_admin_batch.ps1"

echo === E3D ADMIN project=%L3_E3D_PROJECT% install=%ADM% macro=%E3D_MACRO% ===
if not defined E3D_PID_PATH goto launch_without_pid_file
powershell -NoProfile -ExecutionPolicy Bypass -File "%E3D_LAUNCHER%" -Exe "%ADM%\adm.exe" -WorkingDirectory "%ADM%" -Arguments "%E3D_ADMIN_ARGS%" -Macro "%E3D_MACRO%" -OutputDirectory "%E3D_SESSION_DIR%" -TimeoutSeconds %L3_E3D_TIMEOUT_SECONDS% -PidFile "%E3D_PID_PATH%"
goto launch_finished
:launch_without_pid_file
powershell -NoProfile -ExecutionPolicy Bypass -File "%E3D_LAUNCHER%" -Exe "%ADM%\adm.exe" -WorkingDirectory "%ADM%" -Arguments "%E3D_ADMIN_ARGS%" -Macro "%E3D_MACRO%" -OutputDirectory "%E3D_SESSION_DIR%" -TimeoutSeconds %L3_E3D_TIMEOUT_SECONDS%
:launch_finished
set "E3D_EXIT=%ERRORLEVEL%"
echo === E3D ADMIN EXIT CODE: %E3D_EXIT% ===
exit /b %E3D_EXIT%
