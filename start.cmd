@echo off
rem ============================================================
rem  Yuheng YUHENG - one click launcher
rem  All messages are ASCII on purpose: keeps working under any
rem  Windows code page (936 / 65001 / en-US).
rem ============================================================
setlocal enabledelayedexpansion
title Yuheng YUHENG
set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"
set "EXE=%ROOT%\yuheng-daemon\target\release\yuheng.exe"
if not exist "%EXE%" if exist "%ROOT%\yuheng.exe" set "EXE=%ROOT%\yuheng.exe"
set "DRONE=%ROOT%\yuheng-daemon\target\release\yuheng-drone.exe"
if not exist "%DRONE%" if exist "%ROOT%\yuheng-drone.exe" set "DRONE=%ROOT%\yuheng-drone.exe"
set "PORT=7420"
rem Keep SQLite inside the project: if %LOCALAPPDATA%\yuheng is not writable
rem the kernel falls back and project/session ids change on every start.
rem Database policy: prefer ROOT\runs\yuheng.db; if that directory is not
rem writable, use %LOCALAPPDATA%\yuheng\yuheng.db, then %TEMP%\yuheng.
rem The selected path is echoed below and passed to the kernel explicitly.
set "YUHENG_DB="
set "DB_DIR=%ROOT%\runs"
set "DB_FALLBACK=0"
call :prepare_db_dir
if defined YUHENG_DB goto :db_selected
if not defined LOCALAPPDATA goto :try_temp_db
set "DB_DIR=%LOCALAPPDATA%\yuheng"
set "DB_FALLBACK=1"
call :prepare_db_dir
if defined YUHENG_DB goto :db_selected
:try_temp_db
if not defined TEMP goto :db_unavailable
set "DB_DIR=%TEMP%\yuheng"
set "DB_FALLBACK=1"
call :prepare_db_dir
if defined YUHENG_DB goto :db_selected
:db_unavailable
echo   [WARN] no writable project/user/temp database directory.
echo          The kernel may report storage errors; no database was moved.
:db_selected

echo.
echo  ==========================================
echo   Yuheng YUHENG   local engineering agent
echo   project: %ROOT%
if "%DB_FALLBACK%"=="1" if defined YUHENG_DB echo   [WARN] project database path unavailable; using: %YUHENG_DB%
echo  ==========================================
echo.

echo [1/5] kernel binary
if not exist "%EXE%" (
  echo   [FAIL] not found: %EXE%
  echo   Build once:
  echo     cd /d "%ROOT%\yuheng-daemon"
  echo     powershell -ExecutionPolicy Bypass -File build.ps1
  echo   The built exe is portable: copy it with ui\ to any machine.
  pause
  exit /b 1
)
echo   OK
if exist "%DRONE%" (
  echo   plugin: yuheng-drone.exe found
) else (
  echo   plugin: NOT found - gates/bench/chain will be unavailable;
  echo           build yuheng-daemon ^(it produces yuheng.exe + yuheng-drone.exe together^).
)

echo [2/5] web ui
if not exist "%ROOT%\ui\app\index.html" (
  echo   [FAIL] not found: %ROOT%\ui\app\index.html
  echo   The ui is a single html file; keep it next to yuheng.exe.
  pause
  exit /b 1
)
echo   OK

echo [3/5] runtime deps
set "PY="
if defined YUHENG_PYTHON (
  set "PY=%YUHENG_PYTHON%"
) else if exist "%ROOT%\.venv\Scripts\python.exe" (
  set "PY=%ROOT%\.venv\Scripts\python.exe"
) else (
  where python >nul 2>nul && set "PY=python"
  if not defined PY ( where py >nul 2>nul && set "PY=py -3" )
)
if defined PY (
  echo   python: found ^(!PY!^) - used only by chain/lineart/model/STEP scripts.
  echo           Browsing gates, 3D previews and reports does not need Python.
) else (
  echo   python: optional and NOT found - ui/gates/reports/3D preview still work.
  echo           Core stdlib: 3.10+; lineart/model3d: 3.11 verified baseline.
  echo           STEP: Python 3.11 compatibility baseline only.
  echo           OCP/STEP clean install and real export/reimport/PMI E2E not verified.
  echo           3.12+ not validated. Install 64-bit Python 3.11, then run:
  echo           powershell -ExecutionPolicy Bypass -File scripts\setup_py_env.ps1
)
where curl.exe >nul 2>nul
if errorlevel 1 (
  echo   curl:   NOT found - optional for manual API checks; not needed to start.
) else (
  echo   curl:   found - optional for manual API checks.
)

echo [4/5] start kernel on port %PORT%
if defined YUHENG_POWERSHELL (
  set "PS_EXE=%YUHENG_POWERSHELL%"
) else (
  set "PS_EXE=%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe"
)
if not exist "%PS_EXE%" (
  where powershell.exe >nul 2>nul
  if errorlevel 1 goto :no_powershell
  set "PS_EXE=powershell.exe"
)
"%PS_EXE%" -NoProfile -NonInteractive -Command "if (Get-Command Invoke-WebRequest -ErrorAction SilentlyContinue) { exit 0 } else { exit 3 }" >nul 2>nul
if errorlevel 1 goto :no_powershell

netstat -ano | findstr /c:"LISTENING" | findstr ":%PORT% " >nul
if not errorlevel 1 (
  echo   port %PORT% already listening, checking /health for yuheng-daemon...
  call :probe_health
  if not errorlevel 1 (
    echo   yes, it is yuheng-daemon. opening ui.
    start "" "http://127.0.0.1:%PORT%/"
    exit /b 0
  )
  echo   [FAIL] port %PORT% is occupied, but /health did not identify yuheng-daemon.
  echo          netstat only proves that the port is in use, not which program owns it.
  echo   find it:  netstat -ano ^| findstr :%PORT%
  echo   or use:   "%EXE%" serve --port 7421
  pause
  exit /b 1
)
start "yuheng-daemon" /min "%EXE%" serve --port %PORT% --root "%ROOT%"

set /a WAIT=0
:waitloop
ping -n 2 127.0.0.1 >nul
call :probe_health
if not errorlevel 1 goto :ready
set /a WAIT+=1
if %WAIT% lss 15 goto :waitloop
echo   [FAIL] kernel did not pass /health after 15 attempts.
echo   If the minimized "yuheng-daemon" window is still open, the process may be
echo   alive but unhealthy: inspect that window for the real startup error.
echo   If the window closed, the kernel exited early; run this in a console:
echo     "%EXE%" serve --port %PORT% --root "%ROOT%"
echo   Panic logs, if any:
echo     %%LOCALAPPDATA%%\yuheng\logs\panic.log
echo     %ROOT%\runs\panic.log
pause
exit /b 1

:ready
echo   OK

echo [5/5] open ui
start "" "http://127.0.0.1:%PORT%/"
echo.
echo  ==========================================
echo   ready: http://127.0.0.1:%PORT%/
echo   data stays on this machine:
echo     %ROOT%\deliverables   %ROOT%\runs
echo   sqlite: %YUHENG_DB%
echo   model config: %%LOCALAPPDATA%%\yuheng\agent.json
echo   stop: close the minimized "yuheng-daemon" window
echo  ==========================================
echo.
if exist "%ROOT%\local-llm.cmd" (
  echo local-llm.cmd found, starting local model...
  call "%ROOT%\local-llm.cmd"
) else (
  echo local model: open Settings in the ui, click "scan local models"
  echo              then "enable" - it starts llama.cpp and fills base_url.
)
echo.
ping -n 7 127.0.0.1 >nul
exit /b 0

:prepare_db_dir
rem Requires DB_DIR. Create a unique probe directory, then write inside it.
rem mkdir fails if the name already exists; no pre-existing file is deleted.
set "DB_PROBE=%DB_DIR%\.start-write-test-%RANDOM%-%RANDOM%"
mkdir "%DB_DIR%" >nul 2>nul
mkdir "%DB_PROBE%" >nul 2>nul
if errorlevel 1 exit /b 1
>"%DB_PROBE%\write-test.txt" echo probe 2>nul
if not exist "%DB_PROBE%\write-test.txt" (
  rmdir "%DB_PROBE%" >nul 2>nul
  exit /b 1
)
del /f /q "%DB_PROBE%\write-test.txt" >nul 2>nul
rmdir "%DB_PROBE%" >nul 2>nul
if exist "%DB_PROBE%" exit /b 1
set "YUHENG_DB=%DB_DIR%\yuheng.db"
exit /b 0

:probe_health
rem Success only for a Yuheng health response; HTTP 200 alone is not enough.
"%PS_EXE%" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$ErrorActionPreference='Stop'; try { $r=Invoke-WebRequest -UseBasicParsing -Uri ('http://127.0.0.1:%PORT%/health') -TimeoutSec 2; if ($r.StatusCode -ne 200) { exit 1 }; $h=$r.Content | ConvertFrom-Json; if ($h.ok -eq $true -and $h.name -eq 'yuheng-daemon') { exit 0 } else { exit 2 } } catch { exit 1 }" >nul 2>nul
exit /b %errorlevel%

:no_powershell
echo   [FAIL] Windows PowerShell with Invoke-WebRequest is unavailable.
echo          start.cmd needs it for /health checks; curl is not a substitute
echo          and netstat alone cannot prove that port %PORT% is Yuheng.
echo          Install/enable Windows PowerShell, or run the kernel directly:
echo            "%EXE%" serve --port %PORT% --root "%ROOT%"
pause
exit /b 1
