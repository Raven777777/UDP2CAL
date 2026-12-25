@echo off
setlocal
chcp 65001 >nul
cd /d "%~dp0"

set "PY=python"
where python >nul 2>nul
if errorlevel 1 set "PY=py"

%PY% -c "import sys; raise SystemExit(0 if sys.version_info >= (3, 8) else 1)" >nul 2>nul
if errorlevel 1 (
  echo Python 3.8+ is required.
  pause
  exit /b 1
)

%PY% -c "import aiortc, qrcode" >nul 2>nul
if errorlevel 1 (
  echo Installing dependencies...
  %PY% -m pip install -r requirements.txt
  if errorlevel 1 (
    echo Dependency install failed.
    pause
    exit /b 1
  )
)

%PY% app.py %*
set "RC=%ERRORLEVEL%"
if not "%RC%"=="0" echo app.py exited with code %RC%.
pause
exit /b %RC%
