@echo off
cd /d "%~dp0"
set "BIN=%~dp0rainblox.exe"
if not exist "%BIN%" set "BIN=%~dp0target\release\rainblox.exe"
if not exist "%BIN%" set "BIN=%~dp0target\x86_64-pc-windows-gnullvm\release\rainblox.exe"
if exist "%BIN%" (
    start "" "%BIN%" %*
    exit /b 0
)
echo rainblox.exe not found. Building release binary with cargo...
cargo build --release
if %ERRORLEVEL%==0 (
    if exist "%~dp0target\x86_64-pc-windows-gnullvm\release\rainblox.exe" (
        copy /Y "%~dp0target\x86_64-pc-windows-gnullvm\release\rainblox.exe" "%~dp0target\release\rainblox.exe" >nul
        start "" "%~dp0target\release\rainblox.exe" %*
    ) else if exist "%~dp0target\release\rainblox.exe" (
        start "" "%~dp0target\release\rainblox.exe" %*
    )
) else (
    pause
)
