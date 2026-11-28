@echo off
rem Runs the Rust MCP client (client\generic\target\release\mcp-search-client.exe).
rem Builds the binary only when it is missing. After changing client\generic\src,
rem run build.bat to rebuild; this script does not notice a stale binary.
rem All arguments are forwarded unchanged (%*).
rem
rem Quoting: cmd.exe treats ampersand, caret, pipe, less-than and greater-than
rem signs as operators, even inside arguments that were not quoted. Quote any
rem argument that contains one of them, for example:
rem   client.bat --server http://127.0.0.1:8152/mcp action research web_search --param "QUERY=a & b"
rem
rem Examples:
rem   client.bat --server http://127.0.0.1:8152/mcp open
rem   client.bat --server http://127.0.0.1:8152/mcp snippets
rem   client.bat --server http://127.0.0.1:8152/mcp repl
rem
rem Interact payloads: a JSON array is run as steps ([] runs zero steps). Plain
rem JavaScript is sent as one evaluate step. Quote the payload and keep its
rem special characters inside the quotes, for example:
rem   client.bat interact "document.title"
rem The session log under client\generic\sessions\ records full arguments and results.

setlocal EnableExtensions DisableDelayedExpansion

set "CLIENT_DIR=%~dp0client\generic"
set "BIN=%CLIENT_DIR%\target\release\mcp-search-client.exe"

if exist "%BIN%" goto :run
call :build_client
if errorlevel 1 exit /b 1

:run
"%BIN%" %*
exit /b %errorlevel%

:build_client
where /q cargo
if errorlevel 1 (
    echo [client] ERROR: cargo not found on PATH. Install Rust from https://rustup.rs/ 1>&2
    exit /b 1
)
echo [client] Release binary not found, running cargo build --release in client\generic\ 1>&2
pushd "%CLIENT_DIR%"
if errorlevel 1 (
    echo [client] ERROR: directory %CLIENT_DIR% not found 1>&2
    exit /b 1
)
cargo build --release
set "BUILD_RC=%errorlevel%"
popd
if not "%BUILD_RC%"=="0" (
    echo [client] ERROR: build failed ^(exit code %BUILD_RC%^) 1>&2
    exit /b %BUILD_RC%
)
exit /b 0
