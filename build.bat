@echo off
setlocal
title Building SwiftGet
cd /d "%~dp0"

set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
where cargo >nul 2>nul
if errorlevel 1 (
  echo.
  echo  Rust ^(cargo^) is not installed yet.
  echo  Install it from https://rustup.rs/ or run:
  echo.
  echo    winget install Rustlang.Rustup
  echo.
  pause
  exit /b 1
)

echo Building SwiftGet...
cargo build --release
if errorlevel 1 (
  echo.
  echo  Build failed - copy the error text above and send it to me.
  pause
  exit /b 1
)

if not exist dist mkdir dist
copy /y target\release\SwiftGet.exe dist\SwiftGet.exe >nul

echo.
echo  Done!  Your app is:  %~dp0dist\SwiftGet.exe
echo  You can copy SwiftGet.exe anywhere and run it.
echo.
start "" "%~dp0dist"
pause
