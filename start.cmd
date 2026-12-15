@echo off
rem ============================================================
rem  Tuzhu ATLAS-4 - one click launcher
rem  All messages are ASCII on purpose: keeps working under any
rem  Windows code page (936 / 65001 / en-US).
rem ============================================================
setlocal enabledelayedexpansion
title Tuzhu ATLAS-4
set "ROOT=%~dp0"
if "%ROOT:~-1%"=="\" set "ROOT=%ROOT:~0,-1%"
set "EXE=%ROOT%\tuzhu-daemon\target\release\tuzhu.exe"
set "DRONE=%ROOT%\tuzhu-daemon\target\release\tuzhu-drone.exe"
set "PORT=7420"
if not exist "%ROOT%\runs" mkdir "%ROOT%\runs" >nul 2>nul
rem SQLite 放在项目内：%LOCALAPPDATA%\tuzhu 不可写时内核会退回 fallback，
rem 导致项目/会话标识每次启动都变、会话列表恒为空。
set "TUZHU_DB=%ROOT%\runs\tuzhu.db"

echo.
echo  ==========================================
echo   Tuzhu ATLAS-4   local delivery kernel
echo   project: %ROOT%
echo  ==========================================
echo.

echo [1/5] kernel binary
if not exist "%EXE%" (
  echo   [FAIL] not found: %EXE%
  echo   Build once:
  echo     cd /d "%ROOT%\tuzhu-daemon"
  echo     powershell -ExecutionPolicy Bypass -File build.ps1
  echo   The built exe is portable: copy it with ui\ to any machine.
  pause
  exit /b 1
)
echo   OK
if exist "%DRONE%" (
  echo   plugin: tuzhu-drone.exe found
) else (
  echo   plugin: NOT found - gates/bench/chain will be unavailable;
  echo           build tuzhu-daemon (it produces tuzhu.exe + tuzhu-drone.exe together).
)

echo [2/5] web ui
if not exist "%ROOT%\ui\app\index.html" (
  echo   [FAIL] not found: %ROOT%\ui\app\index.html
  echo   The ui is a single html file; keep it next to tuzhu.exe.
  pause
  exit /b 1
)
echo   OK

echo [3/5] runtime deps
set "PY="
where python >nul 2>nul && set "PY=python"
if not defined PY ( where py >nul 2>nul && set "PY=py -3" )
if defined PY (
  echo   python: found ^(%PY%^) - chain audit, 3D rebuild, bench: available
) else (
  echo   python: NOT found - ui/reports/3D preview still work;
  echo           "run chain" and "rebuild model" will fail until Python 3.10+ is installed.
)
where curl.exe >nul 2>nul
if errorlevel 1 (
  echo   curl:   NOT found - cloud models will fail, local models are fine.
) else (
  echo   curl:   found
)

echo [4/5] start kernel on port %PORT%
netstat -ano | findstr /c:"LISTENING" | findstr ":%PORT% " >nul
if not errorlevel 1 (
  echo   port %PORT% already listening, checking if it is us...
  where curl.exe >nul 2>nul
  if not errorlevel 1 (
    curl -s -o nul "http://127.0.0.1:%PORT%/health"
    if not errorlevel 1 (
      echo   yes, it is tuzhu-daemon. opening ui.
      start "" "http://127.0.0.1:%PORT%/"
      exit /b 0
    )
  )
  echo   [FAIL] port %PORT% is used by another program.
  echo   find it:  netstat -ano ^| findstr :%PORT%
  echo   or use:   "%EXE%" serve --port 7421
  pause
  exit /b 1
)
start "tuzhu-daemon" /min "%EXE%" serve --port %PORT% --root "%ROOT%"

set /a WAIT=0
:waitloop
ping -n 2 127.0.0.1 >nul
curl -s -o nul "http://127.0.0.1:%PORT%/health"
if not errorlevel 1 goto :ready
set /a WAIT+=1
if %WAIT% lss 15 goto :waitloop
echo   [FAIL] kernel did not answer in 15s.
echo   Check the minimized "tuzhu-daemon" window for the real error.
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
echo   sqlite: %TUZHU_DB%
echo   model config: %%LOCALAPPDATA%%\tuzhu\agent.json
echo   stop: close the minimized "tuzhu-daemon" window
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
