@echo off
setlocal
cd /d "%~dp0"

set "EXE_RELEASE=%~dp0apps\dupfinder-gui\src-tauri\target\release\dupfinder-gui.exe"
set "EXE_PORTABLE=%~dp0DupFinder.exe"

if exist "%EXE_PORTABLE%" (
    start "" "%EXE_PORTABLE%"
) else if exist "%EXE_RELEASE%" (
    start "" "%EXE_RELEASE%"
) else (
    cd /d "%~dp0apps\dupfinder-gui"
    pnpm tauri dev
)
