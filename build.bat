@echo off
rem Builds the Rust server and client in release mode.
rem Usage: build.bat

setlocal EnableExtensions
cd /d "%~dp0"

call :ensure_cargo
if errorlevel 1 exit /b 1

call :build_crate "server" "mcp-search-server.exe"
if errorlevel 1 exit /b 1

call :build_crate "client\generic" "mcp-search-client.exe"
if errorlevel 1 exit /b 1

echo [build] All builds succeeded.
exit /b 0

:ensure_cargo
where /q cargo
if errorlevel 1 (
    echo [build] ERROR: cargo not found on PATH. Install Rust from https://rustup.rs/ 1>&2
    exit /b 1
)
exit /b 0

:build_crate
echo [build] cargo build --release in %~1
pushd "%~1"
if errorlevel 1 (
    echo [build] ERROR: directory %~1 not found 1>&2
    exit /b 1
)
cargo build --release
set "BUILD_RC=%errorlevel%"
popd
if not "%BUILD_RC%"=="0" (
    echo [build] ERROR: cargo build failed in %~1 ^(exit code %BUILD_RC%^) 1>&2
    exit /b %BUILD_RC%
)
echo [build] Built %~1\target\release\%~2
exit /b 0
