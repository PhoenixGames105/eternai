@echo off
REM Launch the eternAI desktop app detached from this window.
REM The app starts, this window closes immediately.
REM If it is already running, focus the existing one instead of dying on a
REM port clash from a second embedded gateway.
tasklist /FI "IMAGENAME eq etern-desktop.exe" 2>NUL | find /I "etern-desktop.exe" >NUL
if "%ERRORLEVEL%"=="0" (
    echo eternAI is already running.
    exit /b 0
)
start "" "E:\eternAI\target\release\etern-desktop.exe"
