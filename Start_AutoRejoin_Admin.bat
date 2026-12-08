@echo off
cd /d "%~dp0"
for /f "delims=" %%P in ('where pythonw 2^>nul') do (
    set "PY_EXE=%%P"
    goto :got_py
)
for /f "delims=" %%P in ('where python 2^>nul') do (
    set "PY_EXE=%%P"
    goto :got_py
)
set "PY_EXE=python"
:got_py
net session >nul 2>&1
if %errorlevel%==0 (
    start "" "%PY_EXE%" "%~dp0app.py" --autostart %*
    exit /b 0
)
powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath '%PY_EXE%' -ArgumentList '\"%~dp0app.py\" --autostart' -WorkingDirectory '%~dp0' -Verb RunAs"
