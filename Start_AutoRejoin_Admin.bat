@echo off
cd /d "%~dp0"
set "BIN=%~dp0rainblox.exe"
if not exist "%BIN%" set "BIN=%~dp0target\release\rainblox.exe"
if not exist "%BIN%" set "BIN=%~dp0target\x86_64-pc-windows-gnullvm\release\rainblox.exe"
if not exist "%BIN%" (
    echo rainblox.exe not found. Run Start_AutoRejoin.bat or cargo build --release first.
    pause
    exit /b 1
)
net session >nul 2>&1
if %ERRORLEVEL%==0 (
    start "" "%BIN%" --autostart %*
    exit /b 0
)
powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath '%BIN%' -ArgumentList '--autostart' -WorkingDirectory '%~dp0' -Verb RunAs"
